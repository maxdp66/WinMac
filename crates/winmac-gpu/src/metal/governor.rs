//! mac (`WINMAC_METAL_GOVERNOR=1`, off unless set): the Metal device's
//! memory as one budget for the layer, looked at once a frame, with
//! something done before the limit is reached.
//!
//! The idea and the figures: the system's budget and the use are asked once
//! a frame and held, the layer aims to stay under a target of the budget
//! less a sixteenth of it (at least 256 MiB), and what can give gives first
//! when the use nears it. On Metal
//! the budget is the working set macOS recommends for the device
//! (`recommendedMaxWorkingSetSize`, 17.8 GiB on a 24 GB Mac) and the use is
//! what the device has allocated (`currentAllocatedSize`), both through one
//! new bridge call a frame (tools/macos/metal-bridge.sh, entry 20). macOS
//! does not refuse what goes past the working set either: on a 24 GB M5 Pro
//! two sessions froze in GPU address faults with the device at 17.7 and
//! 17.9 GiB of 17.8.
//!
//! **Past the target** ([`Figures::over`]):
//! - the textures no heap slot shows go, the longest unused first, until
//!   what was let go covers the excess (`super::texture::evict_unused`,
//!   which otherwise waits for 256 MiB of them or 3 GiB of textures), and
//!   the pass runs every [`EVICT_EVERY`] frames. After an empty scan it waits
//!   for the regular 15-frame pass unless texture growth requests one. Their
//!   room in the texture heaps is what the next textures take, so the heaps
//!   do not grow for them;
//! - the render targets `WINMAC_METAL_TARGET_EVICT` already lets go are
//!   looked for in the same passes, so as often;
//! - the bridge gives every empty heap back at once, as it does above
//!   `WINMAC_METAL_BUDGET_GB`.
//!
//! A texture made between two looks is counted with the use ([`growing`]),
//! as heaps that grew would be counted: a load makes
//! hundreds, and the pass is asked for before the next look says so.
//!
//! **Before a change that makes the title reset its frame**
//! ([`reset_refusal`], asked by the settings menu for its rows marked "now,
//! resets" and the upscaler's mode): the title then has its old and its new
//! render targets together, which took 1.4 to 1.8 GiB in the sessions
//! measured, and the two that froze had less. With less than
//! [`RESET_ROOM`] between the use and the target the change is refused and
//! the menu says so.
//!
//! Nothing here moves the title's own demand: that is its stream budget
//! (`WINMAC_STREAM_BUDGET`). Not implemented: classes of pools
//! and the account behind them, the kept mip textures and
//! the placement of copies in the PC's memory, which have no counterpart
//! on this line.
//!
//! **macOS's own memory** (`WINMAC_METAL_HOST_PRESSURE=1`, with the governor,
//! on in the 16gb set): the device's working set is not what runs out on a
//! 16 GB Mac. macOS sat at pressure warning for a whole session while the use
//! stood under the target and nothing was let go. With it, every
//! [`HOST_EVERY`] frames macOS's count of available memory
//! (`kern.memorystatus_level` of `hw.memsize`) and, under Rosetta, its
//! pressure level are read; below a low mark (5/32 of the memory, 2.5 GiB on
//! 16 GB; `WINMAC_METAL_HOST_LOW_GB`) or at warning, the bytes up to a free
//! mark (the low one and 1 GiB; `WINMAC_METAL_HOST_FREE_GB`) count as past
//! the target ([`host_excess`]), at least 256 MiB at warning and 1 GiB at
//! critical, until that much is free and the warning gone. Everything that
//! gives for the target gives for it: unused textures, kept mip levels,
//! staging pools, empty heaps and the title's stream budget.
//!
//! **What is wired** (`WINMAC_METAL_GOVERNOR_WIRED=1`, off unless set, and
//! only where macOS's wired count can be read, the title's code under
//! Rosetta): the use is the residency set's bytes (what the GPU has wired)
//! instead of what the device has allocated, and the budget is no more than
//! the GPU's wired limit (`iogpu.wired_limit_mb`, else the working set) less
//! what else macOS has wired. Allocated bytes stay in the line.
//!
//! `WINMAC_METAL_GOVERNOR_GB=<GiB>` names a lower budget for the run:
//! the lower of it and the system's holds. For a
//! run that is to behave as a Mac with less memory.
//! `WINMAC_METAL_RESET_ROOM_MB=<MiB>` is the room a reset needs.
//!
//! One line a minute says the budget, the target, the use and what was let
//! go ([`line`]). It also says how much of the use is outside the residency
//! set: title memory wrapped and not used by GPU work yet
//! (`WINMAC_METAL_LAZY_RESIDENCY`), and what the set leaves out. That part
//! is said and still counted: on a 16 GB M5 it was 3.1 of 11.2 GiB, so the
//! use stood past the target for the whole session with no texture unused,
//! which reads as a governor that does nothing unless the line says where
//! the use is. It is not taken off the use, as it cannot be assumed to be
//! free (see [`NO_COLD_TEXTURES`]).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The room under the target a frame reset of the title's needs, unless
/// `WINMAC_METAL_RESET_ROOM_MB` says another: old and new render targets
/// together.
const RESET_ROOM: u64 = 1536 << 20;
/// Past the target the eviction pass runs every so many frames.
const EVICT_EVERY: u64 = 5;
/// How often the line is said.
const LINE_EVERY: Duration = Duration::from_secs(60);
/// macOS's memory is read every so many frames (`WINMAC_METAL_HOST_PRESSURE`).
const HOST_EVERY: u64 = 30;
/// What counts as past the target at least at macOS's pressure warning, and at critical.
const HOST_WARN_LEAST: u64 = 256 << 20;
const HOST_CRITICAL_LEAST: u64 = 1 << 30;

/// The device's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Figures {
    /// The budget: the system's, or the run's where that is lower.
    pub(crate) budget: u64,
    /// The working set macOS recommends for the device.
    pub(crate) system: u64,
    /// What the device has allocated.
    pub(crate) used: u64,
}

impl Figures {
    /// With a budget of `asked` bytes named for the run (0: none).
    fn new(system: u64, used: u64, asked: u64) -> Figures {
        Figures { budget: if asked == 0 { system } else { system.min(asked) }, system, used }
    }

    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The bytes the use is past the target by, with `grown` more since
    /// the look; 0 at or under it.
    pub(crate) fn over(&self, grown: u64) -> u64 {
        (self.used + grown).saturating_sub(self.target())
    }

    /// The bytes between the use and the target; 0 at or past it.
    pub(crate) fn room(&self) -> u64 {
        self.target().saturating_sub(self.used)
    }

    /// With the budget no more than `wired` bytes (0: no such limit).
    fn wired_at_most(mut self, wired: u64) -> Figures {
        if wired != 0 {
            self.budget = self.budget.min(wired);
        }
        self
    }
}

/// `WINMAC_METAL_GOVERNOR_WIRED`: the budget the GPU's wired `limit` (0:
/// the device's working set, `system`) leaves with macOS's `wired` bytes,
/// of which `resident` are the residency set's.
fn wired_budget(system: u64, limit: u64, wired: u64, resident: u64) -> u64 {
    let limit = if limit == 0 { system } else { limit };
    limit.saturating_sub(wired.saturating_sub(resident)).max(1)
}

/// A number of the environment's in a unit of `unit` bytes (`"12.5"` GiB,
/// `"1536"` MiB), in bytes; 0 for none, nothing or what is no number.
fn bytes_of(value: Option<&str>, unit: u64) -> u64 {
    match value.and_then(|v| v.trim().parse::<f64>().ok()) {
        Some(n) if n.is_finite() && n > 0.0 => (n * unit as f64) as u64,
        _ => 0,
    }
}

/// Whether the governor is on (read once, and said).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("WINMAC_METAL_GOVERNOR");
        if on {
            let asked = asked();
            tracing::info!(
                "WINMAC_METAL_GOVERNOR: the device's memory is looked at once a frame; past a target of the budget less \
                 a sixteenth, unused textures and the reset's old render targets go and empty heaps are given back; a \
                 change that resets is refused with less than {} MiB of room{}",
                reset_room() >> 20,
                if asked == 0 { String::new() } else { format!("; a budget of {:.1} GiB named for the run (WINMAC_METAL_GOVERNOR_GB)", gib(asked)) }
            );
        }
        on
    })
}

/// `WINMAC_METAL_HOST_PRESSURE=1` with the governor (read once, and said).
fn host_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on() && crate::switch::on("WINMAC_METAL_HOST_PRESSURE");
        if on {
            tracing::info!(
                "WINMAC_METAL_HOST_PRESSURE: macOS's available memory and pressure level count for the governor's target"
            );
        }
        on
    })
}

/// `WINMAC_METAL_GOVERNOR_WIRED=1` with the governor (read once, and said).
fn wired_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = on() && crate::switch::on("WINMAC_METAL_GOVERNOR_WIRED");
        if on {
            tracing::info!(
                "WINMAC_METAL_GOVERNOR_WIRED: the use is the residency set's bytes, the budget the GPU's wired limit less \
                 what else macOS has wired (where macOS's wired count can be read)"
            );
        }
        on
    })
}

/// The low and free marks of macOS's available memory, in bytes, for a Mac
/// of `total` bytes and the marks named in the environment (GiB; none: 0).
fn host_marks(total: u64, low: u64, free: u64) -> (u64, u64) {
    let low = if low == 0 { total / 32 * 5 } else { low };
    let free = if free == 0 { low + (1 << 30) } else { free.max(low) };
    (low, free)
}

/// With `available` bytes by macOS's count, its `pressure` level (0 unread)
/// and the marks: what counts as past the target, and whether that holds
/// on (from below `low` or a warning until `free` is available and the
/// warning gone).
fn host_excess(available: u64, pressure: u32, low: u64, free: u64, engaged: bool) -> (u64, bool) {
    let warned = pressure >= 2;
    let engaged = warned || available < if engaged { free } else { low };
    if !engaged {
        return (0, false);
    }
    let mut excess = free.saturating_sub(available);
    if warned {
        excess = excess.max(HOST_WARN_LEAST);
    }
    if pressure >= 4 {
        excess = excess.max(HOST_CRITICAL_LEAST);
    }
    (excess, excess > 0)
}

/// macOS's memory at the last read (`WINMAC_METAL_HOST_PRESSURE`), for the
/// line and the governor.
#[derive(Clone, Copy, Default)]
struct Host {
    available: u64,
    total: u64,
    level: u64,
    pressure: u32,
    compressor: Option<u64>,
    swap: Option<u64>,
    wired: Option<crate::release_copies::host::Wired>,
    excess: u64,
    engaged: bool,
}

static HOST: std::sync::Mutex<Host> = std::sync::Mutex::new(Host {
    available: 0,
    total: 0,
    level: 0,
    pressure: 0,
    compressor: None,
    swap: None,
    wired: None,
    excess: 0,
    engaged: false,
});
/// The bytes macOS's memory counts past the target (0: none, or off).
static HOST_OVER: AtomicU64 = AtomicU64::new(0);
/// `WINMAC_METAL_GOVERNOR_WIRED`: the budget the wired count leaves (0: none).
static WIRED_BUDGET: AtomicU64 = AtomicU64::new(0);
/// What the device has allocated at the last look, and the target handed
/// to the bridge (its empty heaps are given back above it).
static ALLOCATED: AtomicU64 = AtomicU64::new(0);
static BRIDGE_TARGET: AtomicU64 = AtomicU64::new(0);

/// Reads macOS's memory (every [`HOST_EVERY`] frames).
fn read_host(m: &super::Metal) {
    static MARKS: OnceLock<(u64, u64)> = OnceLock::new();
    let Some((total, level, compressor, swap)) = m.host_memory() else { return };
    let wired = crate::release_copies::host::wired();
    let (low, free) = *MARKS.get_or_init(|| {
        let named = |name: &str| bytes_of(std::env::var(name).ok().as_deref(), 1 << 30);
        let (low, free) = host_marks(total, named("WINMAC_METAL_HOST_LOW_GB"), named("WINMAC_METAL_HOST_FREE_GB"));
        tracing::info!(
            low_gib = gib(low),
            free_gib = gib(free),
            "metal memory governor: macOS's available memory counts past the target below the low mark, until the free \
             mark (WINMAC_METAL_HOST_LOW_GB / WINMAC_METAL_HOST_FREE_GB)"
        );
        (low, free)
    });
    let available = total / 100 * level;
    let pressure = wired.map_or(0, |w| w.pressure);
    let mut host = HOST.lock().unwrap_or_else(|e| e.into_inner());
    let was = host.engaged;
    let (excess, engaged) = if host_on() { host_excess(available, pressure, low, free, was) } else { (0, false) };
    if engaged != was {
        tracing::info!(
            available_gib = gib(available),
            pressure,
            excess_mib = excess >> 20,
            "metal memory governor: macOS's memory {}",
            if engaged { "is short: the governor gives back for it" } else { "is enough again" }
        );
    }
    *host = Host { available, total, level, pressure, compressor, swap, wired, excess, engaged };
    HOST_OVER.store(excess, Relaxed);
}

/// The budget named for the run, in bytes; 0: the system's.
fn asked() -> u64 {
    static ASKED: OnceLock<u64> = OnceLock::new();
    *ASKED.get_or_init(|| bytes_of(std::env::var("WINMAC_METAL_GOVERNOR_GB").ok().as_deref(), 1 << 30))
}

/// The room a reset needs.
fn reset_room() -> u64 {
    static ROOM: OnceLock<u64> = OnceLock::new();
    *ROOM.get_or_init(|| match bytes_of(std::env::var("WINMAC_METAL_RESET_ROOM_MB").ok().as_deref(), 1 << 20) {
        0 => RESET_ROOM,
        room => room,
    })
}

/// The last look: the system's working set (0: no look yet) and the use.
static SYSTEM: AtomicU64 = AtomicU64::new(0);
static USED: AtomicU64 = AtomicU64::new(0);
/// The bytes of the textures made since the last look ([`growing`]).
static GROWN: AtomicU64 = AtomicU64::new(0);
// A residency set excludes some allocations. Never treat the gap as free
// memory. Instead, avoid extra scans after an empty candidate list.
static NO_COLD_TEXTURES: AtomicBool = AtomicBool::new(false);

pub(crate) fn scanned(empty: bool) {
    NO_COLD_TEXTURES.store(empty, Relaxed);
}

fn needs_pass(frame: u64, over: bool, asked: bool, empty: bool) -> bool {
    frame.is_multiple_of(EVICT_EVERY) && (asked || (over && (!empty || frame.is_multiple_of(15))))
}

/// A texture made since the last look took the use past the target.
static ASKED_PASS: AtomicBool = AtomicBool::new(false);

/// The figures of the last look; `None` before the first, and with the
/// governor off.
pub(crate) fn figures() -> Option<Figures> {
    match SYSTEM.load(Relaxed) {
        0 => None,
        system => Some(Figures::new(system, USED.load(Relaxed), asked()).wired_at_most(WIRED_BUDGET.load(Relaxed))),
    }
}

/// The target handed to the bridge at the last look (0: none, or the
/// governor off): what another asker of the device's memory hands the
/// bridge so that it does not take the governor's away (`super::poolheap`'s
/// line). The device's allocated bytes the governor's figures stand for.
pub(crate) fn target_now() -> u64 {
    BRIDGE_TARGET.load(Relaxed)
}

/// The target for the bridge, which compares the device's `allocated`
/// bytes with it: past the governor's target by `excess` (the device's or
/// macOS's), so much under them; else so much above them as there is room.
fn bridge_target(allocated: u64, room: u64, excess: u64) -> u64 {
    allocated.saturating_add(room).saturating_sub(excess).max(1)
}

/// The bytes the use is past the target by, with what was made since the
/// look, or what macOS's memory counts past it where that is more; 0 at or
/// under it, before the first look, and with the governor off.
pub(crate) fn over() -> u64 {
    figures().map_or(0, |f| f.over(GROWN.load(Relaxed)).max(HOST_OVER.load(Relaxed)))
}

/// A texture of `bytes` is made in the texture heaps: counted with the
/// use until the next look, and past the target the eviction pass is asked
/// for at the next frame.
pub(crate) fn growing(bytes: u64) {
    if !on() {
        return;
    }
    let grown = GROWN.fetch_add(bytes, Relaxed) + bytes;
    if figures().is_some_and(|f| f.over(grown) > 0) {
        ASKED_PASS.store(true, Relaxed);
    }
}

// What was done since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Textures let go for the target that the fixed thresholds would have
/// kept, and their bytes.
pub(crate) const TEXTURES: usize = 2;
pub(crate) const TEXTURE_BYTES: usize = 3;
/// Render targets released in a pass run past the target, and their bytes.
pub(crate) const TARGETS: usize = 4;
pub(crate) const TARGET_BYTES: usize = 5;
const PASSES: usize = 6;
const REFUSED: usize = 7;
const COUNTS: usize = 8;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// When the line was last said, the bridge's count of heap bytes given
/// back then, and the highest use since.
struct Said {
    at: Option<Instant>,
    pruned: u64,
    peak: u64,
}

static SAID: std::sync::Mutex<Said> = std::sync::Mutex::new(Said { at: None, pruned: 0, peak: 0 });

/// Once a frame, at its present (`super::memory::reap`): asks the bridge
/// for the device's memory and holds it. True when the eviction pass is to
/// run in this frame for the target's sake.
pub(crate) fn look(frame: u64) -> bool {
    if !on() {
        return false;
    }
    let Some(m) = super::metal() else { return false };
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    let due = said.at.is_none_or(|at| at.elapsed() >= LINE_EVERY);
    // The target as the last look had it: the bridge gives empty heaps back above it.
    let memory = m.memory(BRIDGE_TARGET.load(Relaxed), due);
    if memory.working_set == 0 {
        return false;
    }
    let reads_host = host_on() || wired_on();
    if reads_host && (frame.is_multiple_of(HOST_EVERY) || SYSTEM.load(Relaxed) == 0) {
        read_host(m);
    }
    let host = if reads_host { Some(*HOST.lock().unwrap_or_else(|e| e.into_inner())) } else { None };
    let wired = host.and_then(|h| h.wired).filter(|_| wired_on() && memory.resident != 0);
    let used = if wired.is_some() { memory.resident } else { memory.allocated };
    WIRED_BUDGET.store(
        wired.map_or(0, |w| wired_budget(memory.working_set, w.limit, w.wired, memory.resident)),
        Relaxed,
    );
    SYSTEM.store(memory.working_set, Relaxed);
    USED.store(used, Relaxed);
    ALLOCATED.store(memory.allocated, Relaxed);
    GROWN.store(0, Relaxed);
    let f = Figures::new(memory.working_set, used, asked()).wired_at_most(WIRED_BUDGET.load(Relaxed));
    said.peak = said.peak.max(f.used);
    add(LOOKS, 1);
    let host_over = HOST_OVER.load(Relaxed);
    let over_bytes = f.over(0).max(host_over);
    let over = over_bytes > 0;
    if over {
        add(LOOKS_OVER, 1);
    }
    BRIDGE_TARGET.store(bridge_target(memory.allocated, f.room(), over_bytes), Relaxed);
    if due {
        if said.at.is_some() {
            let counts: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
            let mut text = line(f, said.peak, memory.pruned.saturating_sub(said.pruned), &counts, &memory);
            if let Some(h) = host {
                text.push_str(&host_line(&h, memory.allocated, wired.is_some()));
            }
            tracing::info!("{text}");
        }
        *said = Said { at: Some(Instant::now()), pruned: memory.pruned, peak: f.used };
    }
    drop(said);
    if over {
        crate::mips::trim_for_pressure(f.target(), over_bytes);
    }
    crate::pager::adjust_budget_for_headroom(frame, over_bytes, if host_over > 0 { 0 } else { f.room() }, host_over > 0);
    let pass = needs_pass(frame, over, ASKED_PASS.load(Relaxed), NO_COLD_TEXTURES.load(Relaxed));
    if pass {
        ASKED_PASS.store(false, Relaxed);
        add(PASSES, 1);
    }
    pass
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / f64::from(1u32 << 30)
}

/// The line: the figures now, the highest use since the last line, and
/// what was done since it (`counts`, and `pruned` bytes of empty heaps the
/// bridge gave back).
fn line(f: Figures, peak: u64, pruned: u64, counts: &[u64; COUNTS], pools: &super::bridge::MemoryArgs) -> String {
    let mib = |b: u64| b >> 20;
    format!(
        "metal memory governor: target {:.2} of a budget of {:.2} GiB{}, the use {:.2} GiB, {} it by {} MiB{}, the highest \
         since the last line {:.2}; since the last line: {} of {} looks over the target, {} eviction passes for it, {} \
         unused textures let go for it ({} MiB), {} render targets released in those passes ({} MiB), {} MiB of empty \
         heaps given back, {} changes that reset refused; heaps now: textures {} MiB ({} used), render targets {} MiB \
         ({} used), buffers {} MiB ({} used)",
        gib(f.target()),
        gib(f.budget),
        if f.budget < f.system { format!(" (WINMAC_METAL_GOVERNOR_GB; the system's {:.2})", gib(f.system)) } else { String::new() },
        gib(f.used),
        if f.used > f.target() { "over" } else { "under" },
        mib(f.used.abs_diff(f.target())),
        // Nothing to say before the set holds anything.
        match pools.resident {
            0 => String::new(),
            resident => format!(
                " ({:.2} GiB of the use is outside the residency set: counted, and nothing a pass can let go)",
                gib(f.used.saturating_sub(resident))
            ),
        },
        gib(peak),
        counts[LOOKS_OVER],
        counts[LOOKS],
        counts[PASSES],
        counts[TEXTURES],
        mib(counts[TEXTURE_BYTES]),
        counts[TARGETS],
        mib(counts[TARGET_BYTES]),
        mib(pruned),
        counts[REFUSED],
        mib(pools.tex),
        mib(pools.tex_used),
        mib(pools.rt),
        mib(pools.rt_used),
        mib(pools.buf),
        mib(pools.buf_used),
    )
}

/// The line's part for macOS's memory (`WINMAC_METAL_HOST_PRESSURE`,
/// `WINMAC_METAL_GOVERNOR_WIRED`).
fn host_line(h: &Host, allocated: u64, wired_use: bool) -> String {
    let mut s = format!(
        "; macOS: {:.2} of {:.2} GiB available ({} %), pressure level {}",
        gib(h.available),
        gib(h.total),
        h.level,
        match h.pressure {
            0 => "unread".to_string(),
            p => p.to_string(),
        }
    );
    if let Some(c) = h.compressor {
        s.push_str(&format!(", compressor {:.2} GiB", gib(c)));
    }
    if let Some(w) = h.swap {
        s.push_str(&format!(", swap {:.2} GiB", gib(w)));
    }
    if let Some(w) = h.wired {
        s.push_str(&format!(", wired {:.2} GiB (GPU limit {})", gib(w.wired), match w.limit {
            0 => "macOS's own".to_string(),
            l => format!("{:.2} GiB", gib(l)),
        }));
    }
    if wired_use {
        s.push_str(&format!(", the use is the residency set's (allocated {:.2} GiB)", gib(allocated)));
    }
    if h.engaged {
        s.push_str(&format!(", {} MiB counted past the target for it", h.excess >> 20));
    }
    s
}

/// Why a change that makes the title reset its frame is refused with these
/// figures, where a reset needs `need` bytes of room: `None` with room.
/// One row of the settings menu's panel (74 characters).
fn refusal(f: Figures, need: u64) -> Option<String> {
    (f.room() < need)
        .then(|| format!("Not changed: a reset needs {:.1} GiB of GPU memory and {:.1} are left.", gib(need), gib(f.room())))
}

/// Asked before a change that makes the title reset its frame: `Some` with
/// the reason, for the panel, when the device has too little room for old
/// and new render targets together (module comment); the refusal is said
/// in the log and counted. `None`: go on (also with the governor off, and
/// before the first look).
pub(crate) fn reset_refusal() -> Option<String> {
    if !on() {
        return None;
    }
    let f = figures()?;
    let why = refusal(f, reset_room())?;
    add(REFUSED, 1);
    tracing::warn!(
        used_gib = gib(f.used),
        target_gib = gib(f.target()),
        budget_gib = gib(f.budget),
        room_mib = f.room() >> 20,
        needed_mib = reset_room() >> 20,
        "metal memory governor: a change that makes the title reset its frame is refused: too little room for its old and \
         new render targets together (WINMAC_METAL_GOVERNOR; WINMAC_METAL_RESET_ROOM_MB sets the room asked for)"
    );
    Some(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_scans_back_off_until_growth_or_regular_sweep() {
        assert!(needs_pass(5, true, false, false));
        assert!(!needs_pass(10, true, false, true));
        assert!(needs_pass(15, true, false, true));
        assert!(needs_pass(10, true, true, true));
        assert!(!needs_pass(11, true, true, false));
        assert!(!needs_pass(15, false, false, false));
    }

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;

    #[test]
    fn the_target_is_the_budget_less_a_sixteenth_and_at_least_256_mib() {
        // A 24 GB Mac's working set, 17.8 GiB: a sixteenth is 1.11 GiB.
        let f = Figures::new(17_800 * MIB, 0, 0);
        assert_eq!(f.target(), 17_800 * MIB - 17_800 * MIB / 16);
        // Under 4 GiB a sixteenth is less than the least margin.
        assert_eq!(Figures::new(2 * GIB, 0, 0).target(), 2 * GIB - 256 * MIB);
        assert_eq!(Figures::new(4 * GIB, 0, 0).target(), 4 * GIB - 256 * MIB);
        assert_eq!(Figures::new(100 * MIB, 0, 0).target(), 0);
    }

    #[test]
    fn a_budget_named_for_the_run_holds_only_where_it_is_lower() {
        assert_eq!(Figures::new(16 * GIB, 0, 12 * GIB).budget, 12 * GIB);
        assert_eq!(Figures::new(16 * GIB, 0, 20 * GIB).budget, 16 * GIB);
        assert_eq!(Figures::new(16 * GIB, 0, 0).budget, 16 * GIB);
        assert_eq!(Figures::new(16 * GIB, 0, 12 * GIB).system, 16 * GIB);
    }

    #[test]
    fn over_and_room_are_counted_from_the_target() {
        let f = Figures::new(16 * GIB, 14 * GIB, 0);
        assert_eq!(f.target(), 15 * GIB);
        assert_eq!((f.over(0), f.room()), (0, GIB));
        // What was made since the look counts with the use.
        assert_eq!(f.over(GIB), 0);
        assert_eq!(f.over(GIB + MIB), MIB);
        let f = Figures::new(16 * GIB, 15 * GIB + 300 * MIB, 0);
        assert_eq!((f.over(0), f.room()), (300 * MIB, 0));
    }

    #[test]
    fn the_environments_numbers() {
        assert_eq!(bytes_of(Some("12"), GIB), 12 * GIB);
        assert_eq!(bytes_of(Some(" 12.5 "), GIB), 12 * GIB + 512 * MIB);
        assert_eq!(bytes_of(Some("1536"), MIB), 1536 * MIB);
        for none in [None, Some(""), Some("0"), Some("-3"), Some("many"), Some("NaN"), Some("inf")] {
            assert_eq!(bytes_of(none, GIB), 0, "{none:?}");
        }
    }

    /// The two sessions that froze on a 24 GB M5 Pro (7 December 2026) stood
    /// at 16.1 GiB of a working set of 17.8 before the change of the
    /// upscaler's mode; the scripted scene stands at 14.1.
    #[test]
    fn a_reset_is_refused_without_room_for_it() {
        let need = 1536 * MIB;
        let at = |used_mib: u64| Figures::new(17_800 * MIB, used_mib * MIB, 0);
        let why = refusal(at(16_100), need).expect("16.1 GiB: refused");
        assert_eq!(why, "Not changed: a reset needs 1.5 GiB of GPU memory and 0.6 are left.");
        // One row of the menu's panel, which wraps nothing there.
        assert!(why.len() <= 74, "{} characters", why.len());
        assert_eq!(refusal(at(14_100), need), None);
        // The edge: the room is the need exactly.
        let target = at(0).target();
        assert_eq!(refusal(Figures::new(17_800 * MIB, target - need, 0), need), None);
        assert!(refusal(Figures::new(17_800 * MIB, target - need + 1, 0), need).is_some());
        // Past the target there is no room at all.
        assert!(refusal(at(17_700), need).unwrap().contains("and 0.0 are left"));
    }

    #[test]
    fn the_line_says_what_was_let_go() {
        let f = Figures::new(17_800 * MIB, 16_900 * MIB, 0);
        let mut counts = [0u64; COUNTS];
        counts[LOOKS] = 1500;
        counts[LOOKS_OVER] = 40;
        counts[PASSES] = 8;
        counts[TEXTURES] = 12;
        counts[TEXTURE_BYTES] = 96 * MIB;
        counts[REFUSED] = 1;
        let pools = crate::metal::bridge::MemoryArgs { tex: 2560 * MIB, tex_used: 2400 * MIB, ..Default::default() };
        let line = line(f, 17_000 * MIB, 48 * MIB, &counts, &pools);
        assert!(line.contains("target 16.30 of a budget of 17.38 GiB, the use 16.50 GiB, over it by 212 MiB"), "{line}");
        assert!(line.contains("40 of 1500 looks over the target, 8 eviction passes for it, 12 unused textures let go for it (96 MiB)"), "{line}");
        assert!(line.contains("48 MiB of empty heaps given back, 1 changes that reset refused"), "{line}");
        assert!(line.contains("textures 2560 MiB (2400 used)"), "{line}");
        assert!(!line.contains("residency set"), "{line}");
        // A 16 GB M5 in the world: 11.19 GiB allocated, 8.1 in the residency set.
        let f = Figures::new(12_124 * MIB, 11_459 * MIB, 0);
        let pools = crate::metal::bridge::MemoryArgs { resident: 8_294 * MIB, ..pools };
        let line = super::line(f, f.used, 0, &counts, &pools);
        assert!(
            line.contains("the use 11.19 GiB, over it by 92 MiB (3.09 GiB of the use is outside the residency set: counted, and nothing a pass can let go), the highest"),
            "{line}"
        );
        let named = Figures::new(17_800 * MIB, 10 * GIB, 12 * GIB);
        assert!(super::line(named, 0, 0, &[0; COUNTS], &pools).contains("of a budget of 12.00 GiB (WINMAC_METAL_GOVERNOR_GB; the system's 17.38)"));
    }

    #[test]
    fn host_marks_default_to_five_32nds_and_a_gib_more() {
        assert_eq!(host_marks(16 * GIB, 0, 0), (2 * GIB + 512 * MIB, 3 * GIB + 512 * MIB));
        assert_eq!(host_marks(16 * GIB, 3 * GIB, 0), (3 * GIB, 4 * GIB));
        assert_eq!(host_marks(16 * GIB, 3 * GIB, 2 * GIB), (3 * GIB, 3 * GIB));
    }

    #[test]
    fn host_excess_holds_from_the_low_mark_to_the_free_one() {
        let (low, free) = (2 * GIB, 3 * GIB);
        assert_eq!(host_excess(4 * GIB, 1, low, free, false), (0, false));
        // Between the marks: nothing until it went under the low one.
        assert_eq!(host_excess(2 * GIB + 512 * MIB, 1, low, free, false), (0, false));
        assert_eq!(host_excess(GIB + 512 * MIB, 1, low, free, false), (GIB + 512 * MIB, true));
        assert_eq!(host_excess(2 * GIB + 512 * MIB, 1, low, free, true), (512 * MIB, true));
        assert_eq!(host_excess(3 * GIB, 1, low, free, true), (0, false));
        // macOS's warning counts at least 256 MiB, critical 1 GiB, whatever is available.
        assert_eq!(host_excess(5 * GIB, 2, low, free, false), (256 * MIB, true));
        assert_eq!(host_excess(5 * GIB, 4, low, free, true), (GIB, true));
        // Unread level (arm64): the marks alone.
        assert_eq!(host_excess(GIB, 0, low, free, false), (2 * GIB, true));
    }

    #[test]
    fn the_bridge_target_follows_the_excess_and_the_room() {
        // Allocated mode, under the target: the target itself.
        let f = Figures::new(16 * GIB, 14 * GIB, 0);
        assert_eq!(bridge_target(14 * GIB, f.room(), 0), f.target());
        // Past it: the target again.
        let f = Figures::new(16 * GIB, 15 * GIB + 300 * MIB, 0);
        assert_eq!(bridge_target(f.used, f.room(), f.over(0)), f.target());
        // macOS short by 512 MiB: under what is allocated, so empty heaps go.
        assert_eq!(bridge_target(10 * GIB, 0, 512 * MIB), 10 * GIB - 512 * MIB);
        assert_eq!(bridge_target(0, 0, GIB), 1);
    }

    #[test]
    fn the_wired_budget_is_the_limit_less_what_else_is_wired() {
        assert_eq!(wired_budget(12 * GIB, 12 * GIB, 10 * GIB, 7 * GIB), 9 * GIB);
        assert_eq!(wired_budget(12 * GIB, 0, 3 * GIB, 0), 9 * GIB);
        assert_eq!(wired_budget(12 * GIB, 12 * GIB, 2 * GIB, 7 * GIB), 12 * GIB);
        let f = Figures::new(12 * GIB, 7 * GIB, 0).wired_at_most(9 * GIB);
        assert_eq!(f.budget, 9 * GIB);
        assert_eq!(Figures::new(12 * GIB, 7 * GIB, 0).wired_at_most(0).budget, 12 * GIB);
    }
}
