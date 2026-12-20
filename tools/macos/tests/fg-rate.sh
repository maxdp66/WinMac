#!/bin/sh
# The low-rate frame generation gate: no game, no GPU.
set -eu
cd "$(dirname "$0")/../../.."
check=$(mktemp "${TMPDIR:-/tmp}/winmac-fg-rate.XXXXXX")
trap 'rm -f "$check"' EXIT
clang -std=c11 -Wall -Werror -x c -o "$check" - <<'C'
#include <assert.h>
#include "tools/metal/bridge/fg-rate.h"
typedef unsigned long long u64;
static u64 t;
// Present frames every dt seconds for s seconds; count changes of state.
static int run(FGRate *r, double dt, double s, double min)
{
    int flips = 0;
    for (double e = 0; e < s; e += dt) {
        t += (u64)(dt * 1e9);
        flips += fg_rate_step(r, t, min);
    }
    return flips;
}
int main(void) {
    FGRate r = {0};
    // 30 fps menus, then the world at 8 fps: cut after about two seconds, once.
    assert(run(&r, 1.0 / 30, 5, 18) == 0 && !r.cut);
    assert(run(&r, 0.120, 1.9, 18) == 0 && !r.cut);
    assert(run(&r, 0.120, 1.5, 18) == 1 && r.cut);
    assert(run(&r, 0.120, 30, 18) == 0 && r.cut);
    // Between 18 and 22.5 fps the state holds either way: no flicker.
    assert(run(&r, 1.0 / 20, 30, 18) == 0 && r.cut);
    // Over 22.5 fps for two seconds: back on.
    assert(run(&r, 1.0 / 25, 1.5, 18) == 0 && r.cut);
    assert(run(&r, 1.0 / 25, 2.0, 18) == 1 && !r.cut);
    assert(run(&r, 1.0 / 20, 30, 18) == 0 && !r.cut);
    // A rate that swings around the floor every second never settles past it for two.
    for (int i = 0; i < 10; ++i) {
        assert(run(&r, 1.0 / 14, 1.0, 18) == 0);
        assert(run(&r, 1.0 / 26, 1.0, 18) == 0);
    }
    assert(!r.cut);
    // A load (one long gap) is not a rate and restarts the hold.
    assert(run(&r, 0.120, 1.5, 18) == 0);
    t += 3000000000ull;
    assert(fg_rate_step(&r, t, 18) == 0);
    assert(run(&r, 0.120, 1.5, 18) == 0 && !r.cut);
    assert(run(&r, 0.120, 1.0, 18) == 1 && r.cut);
    // Off (0): uncut at once, and nothing after.
    assert(fg_rate_step(&r, t + 1, 0) == 1 && !r.cut);
    assert(run(&r, 0.120, 10, 0) == 0 && !r.cut);
    return 0;
}
C
"$check"
echo 'Frame generation rate gate checks passed'
