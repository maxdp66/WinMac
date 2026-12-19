#!/bin/sh
# Live host test for opt-in multi-MTLResidencySet partitioning
# (WINMAC_METAL_RESIDENCY_PARTITION=1, tools/metal/bridge/residency-sets.h).
set -eu

REPO="$(cd "$(dirname "$0")/../../.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/winmac-res-part.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

cat > "$TMP/test.m" <<'OBJC'
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#include <assert.h>
#include <os/lock.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

typedef uint64_t u64;
#define WINMAC_HAVE_MTL4 1

static id<MTLDevice> device;
static id<MTLResidencySet> residency;
static _Atomic u64 keep_ns, keep_n, keep_worst;
static _Atomic u64 rs_ns[4], rs_n[4];
static unsigned long drained_adds, drained_removes;
static u64 drained_bytes;

static u64 now_ns(void) { return 0; }
static int ct_on(void) { return 0; }
static int res_queue_on(void) { return 0; }
static int commit_lines_on(void) { return 0; }
static int keep_ms(void) { return 0; }
static int detach_on(void) { return 0; }
static u64 commit_begin(void) { return 0; }
static void commit_took(u64 b, const char *w) { (void)b; (void)w; }
static void pace_residency(id<MTLResidencySet> s) { [s commit]; }

#include "residency-sets.h"

int main(void) {
    @autoreleasepool {
        device = MTLCreateSystemDefaultDevice();
        assert(device != nil);
        assert(res_partition_on() == 1);
        assert(res_bucket_count() == 3);
        assert(residency_init_sets() == 1);

        // Create 1 heap (static), 1 buffer (wraps), 1 transient scratch buffer.
        MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
        hd.size = 1024 * 1024;
        hd.storageMode = MTLStorageModePrivate;
        hd.hazardTrackingMode = MTLHazardTrackingModeUntracked;
        id<MTLHeap> heap = [device newHeapWithDescriptor:hd];
        id<MTLBuffer> wrap = [device newBufferWithLength:65536 options:MTLResourceStorageModeShared];
        id<MTLBuffer> scratch = [device newBufferWithLength:4096 options:MTLResourceStorageModeShared];
        assert(heap && wrap && scratch);

        make_resident(heap);
        make_resident(wrap);
        make_resident_transient(scratch);
        residency_commit_dirty("init");

        assert(res_buckets[RES_BUCKET_STATIC].set.allocationCount == 1);
        assert(res_buckets[RES_BUCKET_WRAPS].set.allocationCount == 1);
        assert(res_buckets[RES_BUCKET_TRANSIENT].set.allocationCount == 1);
        u64 c0 = atomic_load(&res_buckets[RES_BUCKET_STATIC].commits);
        u64 c1 = atomic_load(&res_buckets[RES_BUCKET_WRAPS].commits);
        u64 c2 = atomic_load(&res_buckets[RES_BUCKET_TRANSIENT].commits);

        // Dirtying ONLY transient must commit ONLY bucket 2, never touching static or wraps!
        id<MTLBuffer> scratch2 = [device newBufferWithLength:4096 options:MTLResourceStorageModeShared];
        make_resident_transient(scratch2);
        residency_commit_dirty("transient_only");
        assert(atomic_load(&res_buckets[RES_BUCKET_STATIC].commits) == c0);
        assert(atomic_load(&res_buckets[RES_BUCKET_WRAPS].commits) == c1);
        assert(atomic_load(&res_buckets[RES_BUCKET_TRANSIENT].commits) == c2 + 1);
        assert(res_buckets[RES_BUCKET_TRANSIENT].set.allocationCount == 2);

        // Generic unresident() must route each allocation back to its exact bucket.
        unresident(heap);
        unresident(wrap);
        unresident(scratch);
        unresident(scratch2);
        residency_commit_dirty("cleanup");

        u64 tot_bytes = 0, tot_count = 0;
        residency_totals(&tot_bytes, &tot_count);
        assert(tot_count == 0);
        printf("residency-partition: PASS (3 buckets isolated, transient-only commit verified, clean teardown)\n");
        return 0;
    }
}
OBJC

/usr/bin/clang -arch arm64 -mmacosx-version-min=26.0 -O2 -fobjc-arc -Wall -Wno-unused-function \
    -iquote "$REPO/tools/metal/bridge" -x objective-c "$TMP/test.m" \
    -framework Foundation -framework Metal -o "$TMP/test"
MTL_DEBUG_LAYER=1 WINMAC_METAL_RESIDENCY_PARTITION=1 "$TMP/test"
