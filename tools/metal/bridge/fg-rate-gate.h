// Glue between the low-rate gate (fg-rate.h) and the presenting thread. Included by
// tools/macos/metal-bridge.sh after the frame generation state it uses.
#pragma once
#include "fg-rate.h"

// WINMAC_METALFX_FG_MIN_FPS (default 18 on Apple families 7 to 9, off on family 10; "0" turns it off): frame
// generation pauses while the real rate stays under this for 2 s and comes back over 1.25 times it for 2 s.
static double fg_min_fps(void)
{
    static double v = -1;
    if (v < 0) {
        const char *e = getenv("WINMAC_METALFX_FG_MIN_FPS");
        char *end = NULL;
        double n = e && e[0] ? strtod(e, &end) : -1;
        v = end && !*end && isfinite(n) && n >= 0 ? n : (gpu_family && gpu_family < 1010 ? 18.0 : 0.0);
    }
    return v;
}
static FGRate fg_rate;
static int fg_rate_paused; // presenting thread, under submit_lock: the gate, not the settings, turned it off
static void fg_rate_gate(void)
{
    double min = fg_min_fps();
    if (!fg_rate_step(&fg_rate, now_ns(), min)) return;
    int cut = fg_rate.cut;
    pthread_mutex_lock(&submit_lock);
    int change = cut ? mfx_fg_enabled : fg_rate_paused;
    if (change) {
        mfx_fg_enabled = !cut;
        fg_rate_paused = cut;
        atomic_store_explicit(&fg_snap_valid, 0, memory_order_release);
        atomic_store_explicit(&fg_prev_ready, 0, memory_order_release);
        fg_need_reset = 1;
        fg_drop_projection();
    }
    pthread_mutex_unlock(&submit_lock);
    if (change)
        fprintf(stderr, "winmac_metal: frame generation %s: %.1f real frames a second, %s %.1f for 2 s "
                "(WINMAC_METALFX_FG_MIN_FPS=0 keeps it on)\n", cut ? "paused" : "back on",
                fg_rate.ema > 0 ? 1.0 / fg_rate.ema : 0.0, cut ? "under" : "over", cut ? min : min * 1.25);
}
