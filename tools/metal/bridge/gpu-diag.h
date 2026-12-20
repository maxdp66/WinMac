// Measuring helpers of the Metal bridge (included by tools/macos/metal-bridge.sh): program names for pipeline handles
// and per-frame counts. Needs now_ns and the system headers the bridge includes ahead of it.
#pragma once
// WINMAC_METAL_GPU_TIMES or WINMAC_PROGRAM_NAMES: the program name a pipeline handle came from (the word before
// "_Wrapped" in its DXIL container, the name `WINMAC_PROGRAM_NAMES=1` logs with the title's own hashes), kept so that
// the GPU times can say "CS_Foo_1234abcd" and not only a handle. Nothing is read or kept while both are off.
static struct { u64 handle; char name[72]; } gtn_tab[2048];
static os_unfair_lock gtn_lock = OS_UNFAIR_LOCK_INIT;
static int gtn_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *t = getenv("WINMAC_METAL_GPU_TIMES"), *p = getenv("WINMAC_PROGRAM_NAMES");
        on = (t && atoi(t) > 0) || (p && p[0] && strcmp(p, "0"));
    }
    return on;
}
static void gtn_dxil_name(const void *dxil, u64 len, char *out, size_t cap)
{
    out[0] = 0;
    if (!dxil || len < 9) return;
    const char *b = dxil, *m = memmem(b, len, "_Wrapped", 8);
    if (!m) return;
    const char *s = m;
    while (s > b && ((s[-1] >= '0' && s[-1] <= '9') || (s[-1] >= 'A' && s[-1] <= 'Z') || (s[-1] >= 'a' && s[-1] <= 'z') || s[-1] == '_')) s--;
    size_t n = (size_t)(m - s);
    if (n >= cap) { s += n - (cap - 1); n = cap - 1; }
    memcpy(out, s, n);
    out[n] = 0;
}
static void gtn_set(u64 handle, const char *name)
{
    if (!handle) return;
    os_unfair_lock_lock(&gtn_lock);
    unsigned at = (unsigned)((handle >> 4) * 0x9E3779B1u) & 2047;
    for (unsigned j = 0; j < 2048; j++, at = (at + 1) & 2047)
        if (!gtn_tab[at].handle || gtn_tab[at].handle == handle) {
            gtn_tab[at].handle = handle;
            snprintf(gtn_tab[at].name, sizeof gtn_tab[at].name, "%s", name);
            break;
        }
    os_unfair_lock_unlock(&gtn_lock);
}
static void gtn_get(u64 handle, char *out, size_t cap)
{
    out[0] = 0;
    if (!handle) return;
    os_unfair_lock_lock(&gtn_lock);
    unsigned at = (unsigned)((handle >> 4) * 0x9E3779B1u) & 2047;
    for (unsigned j = 0; j < 2048 && gtn_tab[at].handle; j++, at = (at + 1) & 2047)
        if (gtn_tab[at].handle == handle) { snprintf(out, cap, "%s", gtn_tab[at].name); break; }
    os_unfair_lock_unlock(&gtn_lock);
}
// Frame counts: draws, dispatches, encoders and barriers the title's command streams hold, summed per 5 s and printed
// with the frames presented (one line, "winmac_metal: frame counts"). On when WINMAC_METAL_HITCH_MS or
// WINMAC_METAL_GPU_TIMES is set, or with WINMAC_METAL_FRAME_COUNTS=1 (=0 turns it off): each submission counts in plain
// locals and adds them once at its end, and a present adds one. Nothing else is read or written while it is off.
enum { FC_DRAW, FC_DISPATCH, FC_INDIRECT, FC_ENC_COMPUTE, FC_ENC_RENDER, FC_ENC_BLIT, FC_BARRIER, FC_SUBMIT, FC_N };
static _Atomic u64 fc_total[FC_N], fc_frames, fc_window_ns;
static int fc_on(void)
{
    static int on = -1;
    if (on < 0) {
        const char *c = getenv("WINMAC_METAL_FRAME_COUNTS"), *h = getenv("WINMAC_METAL_HITCH_MS"), *g = getenv("WINMAC_METAL_GPU_TIMES");
        on = c && c[0] ? strcmp(c, "0") != 0 : ((h && atoi(h) > 0) || (g && atoi(g) > 0));
    }
    return on;
}
static void fc_present(void)
{
    if (!fc_on()) return;
    atomic_fetch_add_explicit(&fc_frames, 1, memory_order_relaxed);
    u64 now = now_ns(), last = atomic_load_explicit(&fc_window_ns, memory_order_relaxed);
    if (!last) { atomic_compare_exchange_strong(&fc_window_ns, &last, now); return; }
    if (now - last < 5000000000ull || !atomic_compare_exchange_strong(&fc_window_ns, &last, now)) return;
    u64 v[FC_N], frames = atomic_exchange(&fc_frames, 0);
    for (int i = 0; i < FC_N; i++) v[i] = atomic_exchange(&fc_total[i], 0);
    double f = frames ? (double)frames : 1.0;
    fprintf(stderr, "winmac_metal: frame counts (%llu frames, per frame): draws %.0f dispatches %.0f (indirect %.0f) encoders compute %.0f render %.0f blit %.0f barriers %.0f submits %.1f\n",
            frames, v[FC_DRAW] / f, v[FC_DISPATCH] / f, v[FC_INDIRECT] / f, v[FC_ENC_COMPUTE] / f, v[FC_ENC_RENDER] / f, v[FC_ENC_BLIT] / f, v[FC_BARRIER] / f, v[FC_SUBMIT] / f);
}
