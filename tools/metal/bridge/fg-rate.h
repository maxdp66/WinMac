// Frame generation pauses while the real rate stays under a floor: a frame made
// between two rendered ones 55 ms or more apart smears, adds latency and takes
// GPU time from the rendered frames. Hysteresis keeps it from flickering.
#pragma once

typedef struct {
    int cut;
    double ema;
    unsigned long long prev, since;
} FGRate;

// How long the rate must stay past a threshold before the state changes.
#define FG_RATE_HOLD_NS 2000000000ull

// A gap this long is a load or a pause, not a frame rate.
#define FG_RATE_GAP_S 0.5

// One rendered frame presented at now_ns. Under min_fps (smoothed) for two
// seconds: cut. Over min_fps * 1.25 for two seconds: uncut. min_fps <= 0
// turns the gate off. Returns 1 when cut changed.
static int fg_rate_step(FGRate *r, unsigned long long now_ns, double min_fps)
{
    if (!(min_fps > 0)) {
        int was = r->cut;
        *r = (FGRate){0};
        return was;
    }
    unsigned long long prev = r->prev;
    r->prev = now_ns;
    if (!prev || now_ns <= prev) return 0;
    double dt = (double)(now_ns - prev) * 1e-9;
    if (dt > FG_RATE_GAP_S) {
        r->since = 0;
        return 0;
    }
    r->ema = r->ema > 0 ? 0.9 * r->ema + 0.1 * dt : dt;
    int past = r->cut ? r->ema < 1.0 / (min_fps * 1.25) : r->ema > 1.0 / min_fps;
    if (!past) {
        r->since = 0;
        return 0;
    }
    if (!r->since) {
        r->since = now_ns;
        return 0;
    }
    if (now_ns - r->since < FG_RATE_HOLD_NS) return 0;
    r->cut = !r->cut;
    r->since = 0;
    return 1;
}
