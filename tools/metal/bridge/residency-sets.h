#pragma once
#include "residency-defer.h"
// Opt-in multi-MTLResidencySet partitioning (WINMAC_METAL_RESIDENCY_PARTITION=1).
// When off (default), uses a single residency set (res_buckets[0], aliased by `residency`)
// with behavior identical to the legacy single-set path.
// When on, partitions allocations across 3 independent sets with independent locks:
//   0: static    (MTLHeap pools and permanent internal rings; rarely commits after warm-up)
//   1: wraps     (wrapped PE buffers and standalone buffers/textures/acceleration structures)
//   2: transient (short-lived per-CB scratch/overflow buffers; commits in microseconds)

#define RES_BUCKET_STATIC 0
#define RES_BUCKET_WRAPS 1
#define RES_BUCKET_TRANSIENT 2
#define RES_BUCKET_MAX 3

struct res_bucket {
    id<MTLResidencySet> set;
    os_unfair_lock lock;
    _Atomic int dirty;
    os_unfair_lock pend_lock;
    NSMutableSet *pend_add;
    NSMutableArray *pend_remove;
    _Atomic u64 commits;
};

static struct res_bucket res_buckets[RES_BUCKET_MAX];
static NSHashTable *res_transient_table;

static int res_partition_on(void)
{
    static int v = -1;
    if (v < 0) {
        const char *e = getenv("WINMAC_METAL_RESIDENCY_PARTITION");
        v = (e && strcmp(e, "1") == 0) ? 1 : 0;
    }
    return v;
}

static inline int res_bucket_count(void)
{
    return res_partition_on() ? RES_BUCKET_MAX : 1;
}

static inline int res_bucket_for(id<MTLAllocation> a)
{
    if (!res_partition_on()) return RES_BUCKET_STATIC;
    if ([a conformsToProtocol:@protocol(MTLHeap)]) return RES_BUCKET_STATIC;
    return RES_BUCKET_WRAPS;
}

static void res_bucket_drain_locked(struct res_bucket *b)
{
    if (!res_queue_on()) return;
    NSMutableSet *adds;
    NSMutableArray *removes;
    os_unfair_lock_lock(&b->pend_lock);
    adds = b->pend_add;
    removes = b->pend_remove;
    b->pend_add = nil;
    b->pend_remove = nil;
    os_unfair_lock_unlock(&b->pend_lock);
    residency_batch_remove(b->set, removes);
    residency_batch_add(b->set, adds);
    if (adds.count || removes.count) atomic_store_explicit(&b->dirty, 1, memory_order_release);
    if (commit_lines_on()) {
        drained_adds += adds.count;
        drained_removes += removes.count;
        for (id<MTLAllocation> a in adds) drained_bytes += a.allocatedSize;
    }
}

static void keep_resident_set(id<MTLResidencySet> set)
{
    if (!set) return;
    u64 t = now_ns();
    [set requestResidency];
    u64 d = now_ns() - t;
    atomic_fetch_add(&keep_ns, d);
    atomic_fetch_add(&keep_n, 1);
    u64 w = atomic_load(&keep_worst);
    while (d > w && !atomic_compare_exchange_weak(&keep_worst, &w, d)) {}
    if (commit_lines_on() && d >= 20000000ull)
        fprintf(stderr, "winmac_metal: residency request %.0f ms\n", d / 1e6);
}

static void keep_resident_all(void)
{
    int n = res_bucket_count();
    for (int i = 0; i < n; i++) {
        struct res_bucket *b = &res_buckets[i];
        if (!b->set) continue;
        os_unfair_lock_lock(&b->lock);
        keep_resident_set(b->set);
        os_unfair_lock_unlock(&b->lock);
    }
}

// keep: ask a committed set to be resident (WINMAC_METAL_RESIDENCY_KEEP / DETACH); resident() asks for every set itself.
static void residency_commit_dirty_keep(const char *where, int keep)
{
    int n = res_bucket_count();
    int use_q = res_queue_on();
    for (int i = 0; i < n; i++) {
        struct res_bucket *b = &res_buckets[i];
        if (!b->set) continue;
        // Fast unlocked skip when partitioning is enabled and bucket is clean.
        if (n > 1 && !atomic_load_explicit(&b->dirty, memory_order_acquire)) {
            if (!use_q) continue;
            os_unfair_lock_lock(&b->pend_lock);
            int has_pend = (b->pend_add.count > 0 || b->pend_remove.count > 0);
            os_unfair_lock_unlock(&b->pend_lock);
            if (!has_pend) continue;
        }
        os_unfair_lock_lock(&b->lock);
        res_bucket_drain_locked(b);
        if (atomic_load_explicit(&b->dirty, memory_order_relaxed)) {
            u64 rc0 = (where && ct_on()) ? now_ns() : 0;
            u64 began = where ? commit_begin() : 0;
            pace_residency(b->set);
            if (keep && (keep_ms() || detach_on())) keep_resident_set(b->set);
            atomic_store_explicit(&b->dirty, 0, memory_order_release);
            atomic_fetch_add_explicit(&b->commits, 1, memory_order_relaxed);
            if (rc0) {
                int idx = (where[0] == 'b') ? 3 : 2;
                atomic_fetch_add(&rs_ns[idx], now_ns() - rc0);
                atomic_fetch_add(&rs_n[idx], 1);
            }
            if (where) commit_took(began, where);
        }
        os_unfair_lock_unlock(&b->lock);
    }
}

static void residency_commit_dirty(const char *where)
{
    residency_commit_dirty_keep(where, 1);
}

static void residency_totals(u64 *out_bytes, u64 *out_count)
{
    u64 bytes = 0, count = 0;
    int n = res_bucket_count();
    for (int i = 0; i < n; i++) {
        struct res_bucket *b = &res_buckets[i];
        if (!b->set) continue;
        os_unfair_lock_lock(&b->lock);
        bytes += b->set.allocatedSize;
        count += b->set.allocationCount;
        os_unfair_lock_unlock(&b->lock);
    }
    if (out_bytes) *out_bytes = bytes;
    if (out_count) *out_count = count;
}

static dispatch_semaphore_t res_sem;
static _Atomic int res_pending, res_ready;
static void *res_worker(void *arg)
{
    (void)arg;
    pthread_setname_np("winmac-residency");
    for (;;) {
        dispatch_semaphore_wait(res_sem, DISPATCH_TIME_FOREVER);
        usleep(2000);
        atomic_store(&res_pending, 0);
        @autoreleasepool {
            residency_commit_dirty("background");
        }
    }
    return NULL;
}

static void res_kick(void)
{
    static int async = -1;
    if (async < 0) { const char *e = getenv("WINMAC_METAL_ASYNC_RESIDENCY"); async = e && strcmp(e, "0") != 0; }
    if (!async) return;
    if (atomic_exchange(&res_pending, 1)) return;
    static _Atomic int started;
    if (!atomic_exchange(&started, 1)) {
        res_sem = dispatch_semaphore_create(0);
        atomic_store(&res_ready, 1);
        pthread_t th;
        pthread_create(&th, NULL, res_worker, NULL);
        pthread_detach(th);
    }
    while (!atomic_load(&res_ready)) sched_yield();
    dispatch_semaphore_signal(res_sem);
}

static void make_resident_in(id<MTLAllocation> allocation, int bucket)
{
    if (!allocation) return;
    struct res_bucket *b = &res_buckets[bucket];
    u64 t0 = ct_on() ? now_ns() : 0;
    if (res_queue_on()) {
        os_unfair_lock_lock(&b->pend_lock);
        u64 t1 = t0 ? now_ns() : 0;
        if (!b->pend_add) b->pend_add = [NSMutableSet new];
        [b->pend_add addObject:allocation];
        os_unfair_lock_unlock(&b->pend_lock);
        if (t0) {
            atomic_fetch_add(&rs_ns[0], t1 - t0); atomic_fetch_add(&rs_n[0], 1);
            atomic_fetch_add(&rs_ns[1], now_ns() - t1); atomic_fetch_add(&rs_n[1], 1);
        }
        res_kick();
        return;
    }
    os_unfair_lock_lock(&b->lock);
    u64 t1 = t0 ? now_ns() : 0;
    [b->set addAllocation:allocation];
    atomic_store_explicit(&b->dirty, 1, memory_order_release);
    os_unfair_lock_unlock(&b->lock);
    if (t0) {
        atomic_fetch_add(&rs_ns[0], t1 - t0); atomic_fetch_add(&rs_n[0], 1);
        atomic_fetch_add(&rs_ns[1], now_ns() - t1); atomic_fetch_add(&rs_n[1], 1);
    }
    res_kick();
}

static void unresident_from(id<MTLAllocation> allocation, int bucket)
{
    if (!allocation) return;
    struct res_bucket *b = &res_buckets[bucket];
    if (res_queue_on()) {
        os_unfair_lock_lock(&b->pend_lock);
        if ([b->pend_add containsObject:allocation]) {
            [b->pend_add removeObject:allocation];
        } else {
            if (!b->pend_remove) b->pend_remove = [NSMutableArray new];
            [b->pend_remove addObject:allocation];
        }
        os_unfair_lock_unlock(&b->pend_lock);
        return;
    }
    os_unfair_lock_lock(&b->lock);
    [b->set removeAllocation:allocation];
    atomic_store_explicit(&b->dirty, 1, memory_order_release);
    os_unfair_lock_unlock(&b->lock);
}

static void make_resident(id<MTLAllocation> allocation)
{
    make_resident_in(allocation, res_bucket_for(allocation));
}

static void make_resident_transient(id<MTLAllocation> allocation)
{
    if (!allocation) return;
    if (!res_partition_on()) {
        make_resident_in(allocation, RES_BUCKET_STATIC);
        return;
    }
    os_unfair_lock_lock(&res_buckets[RES_BUCKET_TRANSIENT].pend_lock);
    if (!res_transient_table) {
        res_transient_table = [[NSHashTable alloc] initWithOptions:NSPointerFunctionsOpaqueMemory | NSPointerFunctionsObjectPointerPersonality capacity:64];
    }
    [res_transient_table addObject:allocation];
    os_unfair_lock_unlock(&res_buckets[RES_BUCKET_TRANSIENT].pend_lock);
    make_resident_in(allocation, RES_BUCKET_TRANSIENT);
}

static void unresident(id<MTLAllocation> allocation)
{
    if (!allocation) return;
    if (res_partition_on()) {
        int is_trans = 0;
        os_unfair_lock_lock(&res_buckets[RES_BUCKET_TRANSIENT].pend_lock);
        if (res_transient_table && [res_transient_table containsObject:allocation]) {
            [res_transient_table removeObject:allocation];
            is_trans = 1;
        }
        os_unfair_lock_unlock(&res_buckets[RES_BUCKET_TRANSIENT].pend_lock);
        if (is_trans) {
            unresident_from(allocation, RES_BUCKET_TRANSIENT);
            return;
        }
    }
    unresident_from(allocation, res_bucket_for(allocation));
}

static int residency_init_sets(void)
{
    static const char *const labels[RES_BUCKET_MAX] = { "winmac", "winmac-wraps", "winmac-transient" };
    static const NSUInteger caps[RES_BUCKET_MAX] = { 4096, 4096, 128 };
    int n = res_bucket_count();
    for (int i = 0; i < n; i++) {
        res_buckets[i].lock = OS_UNFAIR_LOCK_INIT;
        res_buckets[i].pend_lock = OS_UNFAIR_LOCK_INIT;
        MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new];
        rd.label = [NSString stringWithUTF8String:(n > 1 && i == 0) ? "winmac-static" : labels[i]];
        rd.initialCapacity = (n > 1 && i == 0) ? 512 : caps[i];
        NSError *e = nil;
        res_buckets[i].set = [device newResidencySetWithDescriptor:rd error:&e];
        if (!res_buckets[i].set) return 0;
        [res_buckets[i].set requestResidency];
    }
    residency = res_buckets[0].set;
    if (n > 1) {
        fprintf(stderr, "winmac_metal: partitioned residency sets active (WINMAC_METAL_RESIDENCY_PARTITION=1: static, wraps, transient)\n");
    }
    return 1;
}

static void residency_attach_m3_queue(id<MTLCommandQueue> q)
{
    if (!q || detach_on()) return;
    int n = res_bucket_count();
    for (int i = 0; i < n; i++) {
        if (res_buckets[i].set) [q addResidencySet:res_buckets[i].set];
    }
}

#if WINMAC_HAVE_MTL4
static void residency_attach_m4_queue(id<MTL4CommandQueue> q) API_AVAILABLE(macos(26.0))
{
    if (!q || detach_on()) return;
    int n = res_bucket_count();
    id<MTLResidencySet> list[RES_BUCKET_MAX];
    NSUInteger c = 0;
    for (int i = 0; i < n; i++) {
        if (res_buckets[i].set) list[c++] = res_buckets[i].set;
    }
    if (c) [q addResidencySets:list count:c];
}

static void residency_use_on_m4_cb(id<MTL4CommandBuffer> cb) API_AVAILABLE(macos(26.0))
{
    if (!cb || !detach_on()) return;
    int n = res_bucket_count();
    id<MTLResidencySet> list[RES_BUCKET_MAX];
    NSUInteger c = 0;
    for (int i = 0; i < n; i++) {
        if (res_buckets[i].set) list[c++] = res_buckets[i].set;
    }
    if (c) [cb useResidencySets:list count:c];
}
#endif
