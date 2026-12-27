//! What the keyboard and mouse controls need from the running title, for the supported build (RVAs from the
//! preferred base `0x140000000`; the image's BLAKE3 hash is checked): whether the player is at the wheel of a car,
//! boat or bike, whether the weapon wheel is up, and a direct 1:1 mouse camera.
//!
//! Ported (reduced) from earlier GPL-3.0-or-later projects (see NOTICE).
//!
//! On any other build nothing is read or hooked: the keys act as on foot and the mouse drives the right stick.
//! It also sees whether the map is open and can keep a vehicle's camera from re-centring.
//! `WINMAC_MOUSE_CAMERA=stick` leaves the camera unhooked.

/// The title as the last input poll saw it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Title {
    /// In the driver's seat of a car, boat or bike (not an aircraft).
    pub driving: bool,
    /// In the pilot's seat of a plane or helicopter.
    pub flying: bool,
    /// The world map is open.
    pub map: bool,
    /// Holding no weapon.
    pub unarmed: bool,
    /// Not in the front end or a pause menu.
    pub playing: bool,
}

/// How long a seat outlives a read that misses it, in µs. The misses seen in play last 130 to 200 ms; on the on-foot
/// keys the mouse buttons are the triggers, which a vehicle takes as gas and brake.
#[cfg(any(windows, test))]
const SEAT_HOLD_US: u64 = 400_000;

/// The player's seat (`Some(true)` an aircraft's), kept through reads that miss it for a moment.
#[cfg(any(windows, test))]
struct SeatHold {
    seat: Option<bool>,
    /// When the reads in play began to miss the seat.
    missed: Option<u64>,
}

#[cfg(any(windows, test))]
impl SeatHold {
    const fn new() -> Self {
        Self { seat: None, missed: None }
    }

    /// The seat to act on at `now`. `read` is this poll's read, `None` while a menu or the map is up: no seat is
    /// acted on there, but the last one is kept, so play goes on with it if the first reads after it miss.
    fn update(&mut self, read: Option<Option<bool>>, now: u64) -> Option<bool> {
        let Some(read) = read else {
            self.missed = None;
            return None;
        };
        if read.is_some() {
            *self = Self { seat: read, missed: None };
        } else if now.saturating_sub(*self.missed.get_or_insert(now)) >= SEAT_HOLD_US {
            self.seat = None;
        }
        self.seat
    }
}

/// Turns the reads and the mouse look hook on, if the image is the supported build's.
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
#[cfg(windows)]
pub unsafe fn install(base: usize) {
    // SAFETY: the caller's promise.
    unsafe { image::install(base) }
}

#[cfg(windows)]
pub(crate) use image::{add_motion, camera_live, drop_motion, look, set_auto_center, set_look, set_zoom};

#[cfg(not(windows))]
pub(crate) fn look() -> Title {
    Title {
        playing: true,
        ..Default::default()
    }
}

#[cfg(windows)]
mod image {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex};
    use std::time::Instant;

    use winmac_loader::callhook::{self, Regs};

    use super::{SeatHold, Title};

    const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
    const USER_PAUSE: usize = 0x0abb_e2e0;
    const MENU_PAUSE: usize = 0x0abb_e2e1;
    const SYS_PAUSE: usize = 0x0744_6278;
    const LOCAL_PLAYER: usize = 0x0ab5_6e38;
    const UI_HUD_MGR: usize = 0x0999_abd8;
    const HUD_STD_STATE_VFN: usize = 0x04df_8430;
    const ENGINE_TIME_MS: usize = 0x0abb_ef40;

    const LOOK_PULL: usize = 0x00e4_e3d0;
    const LOOK_PULL_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53];

    /// The call that makes the main viewport from a camera frame (`rdx`), and its target; the frame's vertical
    /// field of view in degrees.
    const VIEWPORT_CALL_SITE: usize = 0x04a2_4896;
    const VIEWPORT_FROM_FRAME: usize = 0x0087_4e80;
    const FRAME_FOV: usize = 0x50;
    /// The aim zoom asked for, `f32` bits.
    static ZOOM_BITS: AtomicU32 = AtomicU32::new(0);

    pub(crate) fn set_zoom(zoom: f32) {
        ZOOM_BITS.store(zoom.to_bits(), Ordering::Relaxed);
    }

    /// Before the viewport is made: the copy's field of view narrowed by the zoom.
    unsafe extern "C" fn making_viewport(regs: *mut Regs) {
        // SAFETY: `callhook`'s saved registers.
        let frame = unsafe { (*regs).rdx } as usize;
        let zoom = f32::from_bits(ZOOM_BITS.load(Ordering::Relaxed));
        if frame == 0 || zoom <= 1.0 {
            return;
        }
        let at = (frame + FRAME_FOV) as *mut f32;
        // SAFETY: the call's second argument, the title's own local copy of the camera frame.
        let fov = unsafe { at.read_unaligned() };
        if (1.0..130.0).contains(&fov) {
            let narrowed = 2.0 * ((fov.to_radians() / 2.0).tan() / zoom).atan();
            // SAFETY: as above.
            unsafe { at.write_unaligned(narrowed.to_degrees()) };
        }
    }

    const PED_COMP_STRIDE: usize = 0x0abb_eecc;
    const PED_COMP_MAP: usize = 0x0abb_eed8;
    const PED_COMP_POOLS: usize = 0x0abb_eee8;
    const PED_COMP_VEH_ALT: usize = 0x46;
    const PED_COMP_VEHICLE: usize = 0x47;
    const PED_IN_VEHICLE_BIT: u32 = 0x20;
    const PED_POOL: usize = 0x0abb_6918;
    const ENTITY_POOL_PED: usize = 0x0abb_e7d8;
    const GLOBAL_COMP_REGISTRY: usize = 0x0abb_f3b0;
    const GLOBAL_COMP_REG_STRIDE: usize = 0x238;
    const VEH_SEAT_COMP_SLOT_OFF: usize = 0x77;
    const ENTITY_TYPE_VEHICLE: u8 = 2;
    const ENTITY_TYPE_PED: u8 = 3;
    const INVALID_HANDLE_IDX: u32 = 0x0001_ffff;
    const PED_COMP_WEAPON: usize = 0x4b;
    const WEAPON_UNARMED_HASH: u32 = 0xa271_9263;

    /// The follow camera's call to its auto-center update.
    const AUTO_CENTER_CALL_SITE: usize = 0x007c_5ee1;
    const AUTO_CENTER_UPDATE: usize = 0x00b6_9900;
    /// The map's per-frame update; while it runs the map is open.
    const MAP_UPDATE_ENTRY: usize = 0x0232_2ea0;
    const MAP_UPDATE_PROLOGUE: [u8; 8] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54];
    const MAP_LIVE_US: u64 = 250_000;

    /// Radians per mouse count at speed 1.
    const CAMERA_SENS: f32 = 0.0015;
    /// The camera counts as live while the title asked for it this recently.
    const LIVE_US: u64 = 100_000;
    /// A second look camera that asks within this time gets the same motion.
    const BLEND_US: u64 = 1_500;

    /// The image, after hash verification (zero until verified).
    static BASE: AtomicUsize = AtomicUsize::new(0);
    static HOOKED: AtomicBool = AtomicBool::new(false);
    static AFTER: AtomicUsize = AtomicUsize::new(0);
    static WHEEL_OPEN: AtomicBool = AtomicBool::new(false);
    static PAUSED: AtomicBool = AtomicBool::new(false);
    static SPEED_BITS: AtomicU32 = AtomicU32::new(0x3f80_0000);
    static INVERT_Y: AtomicBool = AtomicBool::new(false);
    static KEEP_CAMERA: AtomicBool = AtomicBool::new(false);
    static AC_AFTER: AtomicUsize = AtomicUsize::new(0);
    static LAST_MAP_US: AtomicU64 = AtomicU64::new(0);
    static DRIVING: AtomicBool = AtomicBool::new(false);
    static SEAT: Mutex<SeatHold> = Mutex::new(SeatHold::new());
    static CAM_DX: AtomicI32 = AtomicI32::new(0);
    static CAM_DY: AtomicI32 = AtomicI32::new(0);
    static LAST_LOOK_US: AtomicU64 = AtomicU64::new(0);
    static BLEND_LATCH: Mutex<(usize, u64, i32, i32)> = Mutex::new((0, 0, 0, 0));
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    static ENV_SPEED: LazyLock<f64> = LazyLock::new(|| {
        std::env::var("WINMAC_MOUSE_SENS")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && (0.1..=8.0).contains(v))
            .unwrap_or(1.0)
    });

    thread_local! {
        /// Calls of `look_pull` under way on this thread: `(real_ret, block)`.
        static LOOK_CALLS: RefCell<Vec<(u64, u64)>> = const { RefCell::new(Vec::new()) };
        /// Auto-center updates under way: `(real_ret, camera, heading, pitch)`.
        static CENTER_CALLS: RefCell<Vec<(u64, u64, f32, f32)>> = const { RefCell::new(Vec::new()) };
    }

    fn now_us() -> u64 {
        START.elapsed().as_micros() as u64 + 1
    }

    fn ptr_ok(at: u64) -> bool {
        at >= 0x1_0000 && (at >> 47) == 0 && (at & 3) == 0
    }

    /// The `T` (integers or bytes) the title has at `at`, or `None` if that is not readable. The input poll follows
    /// the title's pointers while its own threads free and move what they lead to, so the copy is the kernel's,
    /// which reports a page that is gone where a plain read would end the process. What it reads may still be old
    /// or another object's: callers check it as they check every pointer.
    fn peek<T: Copy>(at: u64) -> Option<T> {
        use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut value = std::mem::MaybeUninit::<T>::uninit();
        // SAFETY: the kernel checks the source; the destination is `T`'s own room.
        let ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                at as *const _,
                value.as_mut_ptr().cast(),
                size_of::<T>(),
                std::ptr::null_mut(),
            )
        };
        // SAFETY: the call copied all of it, and any bytes are an integer or an array of bytes.
        (ok != 0).then(|| unsafe { value.assume_init() })
    }

    /// [`peek`], for a pointer that looks like one.
    fn pointer(at: u64) -> Option<u64> {
        peek::<u64>(at).filter(|&to| ptr_ok(to))
    }

    /// The mapped image's size, from its headers.
    fn image_size(base: usize) -> usize {
        // SAFETY: a mapped image keeps its headers: `e_lfanew` at 0x3c, `SizeOfImage` at NT headers + 0x50.
        unsafe {
            let nt = base + ((base + 0x3c) as *const u32).read_unaligned() as usize;
            ((nt + 0x50) as *const u32).read_unaligned() as usize
        }
    }

    /// # Safety
    /// `base` is the mapped title image and no title thread runs yet.
    pub(super) unsafe fn install(base: usize) {
        // The map update's first bytes say whether the addresses here are this image's.
        let known = MAP_UPDATE_ENTRY + MAP_UPDATE_PROLOGUE.len() <= image_size(base)
            // SAFETY: inside the mapped image, checked on the line above.
            && unsafe { std::slice::from_raw_parts((base + MAP_UPDATE_ENTRY) as *const u8, MAP_UPDATE_PROLOGUE.len()) }
                == MAP_UPDATE_PROLOGUE;
        if !known {
            tracing::warn!("controls: unrecognized executable, skipping driving keys and direct mouse look");
            return;
        }
        BASE.store(base, Ordering::Release);
        tracing::info!("controls: W / S are gas / brake at the wheel");
        // SAFETY: the caller's promise; each hook checks the bytes it replaces.
        unsafe { install_vehicle_and_map(base) };
        // SAFETY: the caller's promise; the bytes are checked to be that call first.
        match unsafe { callhook::redirect_call(base + VIEWPORT_CALL_SITE, base + VIEWPORT_FROM_FRAME, making_viewport) } {
            Ok(()) => tracing::info!("controls: scroll zoom hooked"),
            Err(e) => tracing::warn!(error = %e, "controls: scroll zoom not hooked"),
        }
        if std::env::var("WINMAC_MOUSE_CAMERA")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "stick"))
        {
            return;
        }
        if LOOK_PULL + LOOK_PULL_PROLOGUE.len() > image_size(base) {
            return;
        }
        let hooked = callhook::after_stub(look_returned).and_then(|stub| {
            AFTER.store(stub, Ordering::Relaxed);
            // SAFETY: the caller's promise; `hook_entry` checks the prologue before it writes.
            unsafe { callhook::hook_entry(base + LOOK_PULL, &LOOK_PULL_PROLOGUE, look_entered) }
        });
        match hooked {
            Ok(()) => {
                HOOKED.store(true, Ordering::Release);
                tracing::info!(
                    "controls: direct mouse look on (WINMAC_MOUSE_CAMERA=stick turns it off)"
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, "controls: mouse look not hooked, the mouse drives the right stick")
            }
        }
    }

    /// # Safety
    /// As [`install`], for the known build.
    unsafe fn install_vehicle_and_map(base: usize) {
        if MAP_UPDATE_ENTRY + MAP_UPDATE_PROLOGUE.len() > image_size(base) {
            return;
        }
        // SAFETY: the caller's promise; `hook_entry` checks the prologue before it writes.
        if let Err(e) = unsafe {
            callhook::hook_entry(base + MAP_UPDATE_ENTRY, &MAP_UPDATE_PROLOGUE, map_updated)
        } {
            tracing::warn!(error = %e, "controls: the map is not hooked, the mouse is as in play on it");
        }
        let hooked = callhook::after_stub(center_returned).and_then(|stub| {
            AC_AFTER.store(stub, Ordering::Relaxed);
            // SAFETY: the caller's promise; `redirect_call` checks the call's bytes before it writes.
            unsafe {
                callhook::redirect_call(
                    base + AUTO_CENTER_CALL_SITE,
                    base + AUTO_CENTER_UPDATE,
                    center_entered,
                )
            }
        });
        if let Err(e) = hooked {
            tracing::warn!(error = %e, "controls: camera auto-center not hooked, the title's stays");
        }
    }

    unsafe extern "C" fn map_updated(_: *mut Regs) {
        LAST_MAP_US.store(now_us(), Ordering::Relaxed);
    }

    /// Before the auto-center update: with auto-center off and the player driving or flying, the heading and pitch
    /// it follows are kept, to be put back after it.
    unsafe extern "C" fn center_entered(regs: *mut Regs) {
        // SAFETY: `callhook`'s saved volatile registers and stack return slot.
        let regs = unsafe { &mut *regs };
        let ac = regs.rcx;
        if !KEEP_CAMERA.load(Ordering::Relaxed)
            || !DRIVING.load(Ordering::Relaxed)
            || (regs.rdx & 0xff) != 0
            || !ptr_ok(ac)
        {
            return;
        }
        // SAFETY: `ac + 0xd8` / `0xe0` hold pointers to the current heading and pitch, each checked.
        let (h, p) = unsafe {
            let h = ((ac + 0xd8) as *const u64).read_unaligned();
            let p = ((ac + 0xe0) as *const u64).read_unaligned();
            if !ptr_ok(h) || !ptr_ok(p) {
                return;
            }
            (
                (h as *const f32).read_unaligned(),
                (p as *const f32).read_unaligned(),
            )
        };
        if h.is_finite() && p.is_finite() {
            CENTER_CALLS.with(|c| c.borrow_mut().push((regs.ret, ac, h, p)));
            regs.ret = AC_AFTER.load(Ordering::Relaxed) as u64;
        }
    }

    unsafe extern "C" fn center_returned(_rax: u64, slot: *mut u64) {
        let Some((ret, ac, h, p)) = CENTER_CALLS.with(|c| c.borrow_mut().pop()) else {
            tracing::error!("controls: the auto-center hook lost a return address");
            std::process::abort();
        };
        // SAFETY: the after stub's return-address slot on the stack.
        unsafe { *slot = ret };
        let out = [h, p, 0.0f32, 0.0f32];
        // SAFETY: `ac` is the live auto-center whose update just returned; its output pointer is checked, and its
        // four damped springs are put at rest at the kept values.
        unsafe {
            let to = ((ac + 0xe8) as *const u64).read_unaligned();
            if ptr_ok(to) {
                (to as *mut [f32; 4]).write_unaligned(out);
            }
            let a = ac as *mut u8;
            a.add(0xf0).cast::<[f32; 4]>().write_unaligned(out);
            for (at, value) in [(0x48, 0.0), (0x64, 0.0), (0x80, h), (0x9c, p)] {
                let spring = a.add(at);
                spring.cast::<f32>().write_unaligned(value);
                spring.add(0x04).cast::<f32>().write_unaligned(0.0);
                spring.add(0x10).cast::<f32>().write_unaligned(value);
                spring.add(0x18).cast::<f32>().write_unaligned(1.0);
            }
            a.add(0x178).cast::<f32>().write_unaligned(0.0);
        }
    }

    /// Off: the camera in a vehicle stays where it was left.
    pub(crate) fn set_auto_center(on: bool) {
        KEEP_CAMERA.store(!on, Ordering::Relaxed);
    }

    /// What the controls ask of the mouse look.
    pub(crate) fn set_look(paused: bool, speed: f32, invert_y: bool) {
        PAUSED.store(paused, Ordering::Relaxed);
        SPEED_BITS.store(speed.to_bits(), Ordering::Relaxed);
        INVERT_Y.store(invert_y, Ordering::Relaxed);
    }

    /// Reads the title's state; called by the input poll.
    pub(crate) fn look() -> Title {
        let base = BASE.load(Ordering::Acquire);
        if base == 0 {
            return Title {
                playing: true,
                ..Default::default()
            };
        }
        let last_map = LAST_MAP_US.load(Ordering::Relaxed);
        let map = last_map != 0 && now_us().saturating_sub(last_map) < MAP_LIVE_US;
        // SAFETY: `base` is the verified image.
        let (playing, seat, wheel, unarmed) = unsafe {
            let playing = in_play(base);
            if playing && !map {
                log_hud(base);
                (true, Some(seat(base)), wheel_shown(base), unarmed(base))
            } else {
                (playing, None, false, false)
            }
        };
        let seat = SEAT.lock().unwrap_or_else(|e| e.into_inner()).update(seat, now_us());
        WHEEL_OPEN.store(wheel, Ordering::Relaxed);
        if DRIVING.swap(seat.is_some(), Ordering::Relaxed) != seat.is_some() {
            tracing::info!(
                driving = seat.is_some(),
                aircraft = seat == Some(true),
                "controls: seat changed"
            );
        }
        // Each change of the map and the menus is logged (which the mouse and keys follow).
        static SHOWN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0xff);
        let shown = u8::from(map) | u8::from(playing) << 1;
        if SHOWN.swap(shown, Ordering::Relaxed) != shown {
            tracing::info!(map, playing, "controls: map / menu state changed");
        }
        Title {
            driving: seat == Some(false),
            flying: seat == Some(true),
            map,
            unarmed,
            playing,
        }
    }

    /// Raw mouse motion, in the host's counts.
    pub(crate) fn add_motion(dx: i32, dy: i32) {
        if HOOKED.load(Ordering::Relaxed) {
            CAM_DX.fetch_add(dx, Ordering::Relaxed);
            CAM_DY.fetch_add(dy, Ordering::Relaxed);
        }
    }

    /// Drops motion not yet given to the camera (the mouse was let go).
    pub(crate) fn drop_motion() {
        CAM_DX.store(0, Ordering::Relaxed);
        CAM_DY.store(0, Ordering::Relaxed);
    }

    fn wheel_up() -> bool {
        PAUSED.load(Ordering::Relaxed) || WHEEL_OPEN.load(Ordering::Relaxed)
    }

    /// The mouse turns the camera directly now; otherwise it goes to the right stick.
    pub(crate) fn camera_live() -> bool {
        let last = LAST_LOOK_US.load(Ordering::Relaxed);
        HOOKED.load(Ordering::Relaxed)
            && last != 0
            && now_us().saturating_sub(last) < LIVE_US
            && !wheel_up()
    }

    /// The motion since the last hand-out; repeated for the second camera that asks within [`BLEND_US`]. Motion
    /// gathered while the camera was not asked for (menus, the map) is dropped, so the view does not jump.
    fn take_motion(block: usize) -> (i32, i32) {
        let now = now_us();
        let last = LAST_LOOK_US.swap(now, Ordering::Relaxed);
        let mut latch = BLEND_LATCH.lock().unwrap_or_else(|e| e.into_inner());
        let (last_block, last_us, last_dx, last_dy) = *latch;
        if block != last_block && last_block != 0 && now.saturating_sub(last_us) < BLEND_US {
            return (last_dx, last_dy);
        }
        let dx = CAM_DX.swap(0, Ordering::AcqRel);
        let dy = CAM_DY.swap(0, Ordering::AcqRel);
        let (dx, dy) = if last == 0 || now.saturating_sub(last) >= LIVE_US {
            (0, 0)
        } else {
            (dx, dy)
        };
        *latch = (block, now, dx, dy);
        (dx, dy)
    }

    unsafe extern "C" fn look_entered(regs: *mut Regs) {
        // SAFETY: `callhook`'s saved volatile registers and stack return slot.
        let regs = unsafe { &mut *regs };
        let block = regs.rcx;
        if !ptr_ok(block) {
            return;
        }
        LOOK_CALLS.with(|c| c.borrow_mut().push((regs.ret, block)));
        regs.ret = AFTER.load(Ordering::Relaxed) as u64;
    }

    unsafe extern "C" fn look_returned(_rax: u64, slot: *mut u64) {
        let Some((ret, block)) = LOOK_CALLS.with(|c| c.borrow_mut().pop()) else {
            tracing::error!("controls: the mouse look hook lost a return address");
            std::process::abort();
        };
        // SAFETY: the after stub's return-address slot on the stack.
        unsafe { *slot = ret };
        if wheel_up() {
            drop_motion();
            LAST_LOOK_US.store(now_us(), Ordering::Relaxed);
            return;
        }
        let (dx, dy) = take_motion(block as usize);
        if dx == 0 && dy == 0 {
            return;
        }
        let _ = std::panic::catch_unwind(|| {
            let base = BASE.load(Ordering::Relaxed);
            let speed = f32::from_bits(SPEED_BITS.load(Ordering::Relaxed));
            let sens = CAMERA_SENS
                * speed
                * crate::modules::gameinput::controls::mouse_speed(*ENV_SPEED) as f32;
            let invert = INVERT_Y.load(Ordering::Relaxed);
            // SAFETY: `block` is the live look input block whose callee just filled `+0x00..+0x38`;
            // `base + ENGINE_TIME_MS` lies inside the mapped image.
            unsafe {
                let zoom = |at: usize| {
                    let z = (block as *const u8).add(at).cast::<f32>().read_unaligned();
                    if z.is_finite() && (0.02..=2.0).contains(&z) {
                        z
                    } else {
                        1.0
                    }
                };
                // The mouse right turns clockwise (-heading), the mouse up raises the pitch.
                let dh = -(dx as f32) * sens * zoom(0x30);
                let dp = if invert { dy as f32 } else { -(dy as f32) } * sens * zoom(0x34);
                let heading = (block as *mut u8).cast::<f32>();
                let pitch = (block as *mut u8).add(0x04).cast::<f32>();
                let (h, p) = (heading.read_unaligned(), pitch.read_unaligned());
                heading.write_unaligned(if h.is_finite() { h + dh } else { dh });
                pitch.write_unaligned(if p.is_finite() { p + dp } else { dp });
                // The block's "looked lately" fields, as for a stick that moved.
                let now_ms = ((base + ENGINE_TIME_MS) as *const u32).read_unaligned();
                (block as *mut u8)
                    .add(0x8c)
                    .cast::<f32>()
                    .write_unaligned(1.0);
                (block as *mut u8)
                    .add(0x90)
                    .cast::<u32>()
                    .write_unaligned(now_ms);
                (block as *mut u8).add(0x94).write(1);
            }
        });
    }

    /// # Safety
    /// `base` is the verified image.
    unsafe fn in_play(base: usize) -> bool {
        // SAFETY: `.data` globals of the image.
        unsafe {
            *((base + UI_FRONTEND_ACTIVE) as *const u8) == 0
                && *((base + USER_PAUSE) as *const u8) == 0
                && *((base + MENU_PAUSE) as *const u8) == 0
                && *((base + SYS_PAUSE) as *const u8) == 0
                && ((base + LOCAL_PLAYER) as *const u64).read_unaligned() != 0
        }
    }

    /// The HUD manager's sorted table: where it is and how many entries of 16 bytes (hash, component) it has.
    ///
    /// # Safety
    /// `base` is the verified image.
    unsafe fn hud_table(base: usize) -> Option<(u64, usize)> {
        // SAFETY: a `.data` global of the image.
        let mgr = unsafe { ((base + UI_HUD_MGR) as *const u64).read_unaligned() };
        if !ptr_ok(mgr) {
            return None;
        }
        // The table's address, then its count.
        let [entries, count] = peek::<[u64; 2]>(mgr + 0x20)?;
        let count = usize::from(count as u16);
        (ptr_ok(entries) && (1..=4096).contains(&count)).then_some((entries, count))
    }

    /// Entry `i` of the table at `entries`: its hash and component.
    fn hud_entry(entries: u64, i: usize) -> Option<(u32, u64)> {
        let [hash, comp] = peek::<[u64; 2]>(entries + (i * 16) as u64)?;
        Some((hash as u32, comp))
    }

    /// Whether the HUD component at `comp` is of the standard kind and shown.
    fn hud_shown(base: usize, comp: u64) -> Option<bool> {
        if !ptr_ok(comp) {
            return None;
        }
        let vtbl = pointer(comp)?;
        if peek::<u64>(vtbl + 0x28)? != (base + HUD_STD_STATE_VFN) as u64 {
            return None;
        }
        // Its visibility at 0x34, a word at 0x38 and a byte at 0x3a.
        let fields = peek::<u64>(comp + 0x34)?;
        if (fields >> 48) as u8 != 2 || (fields >> 32) as u16 != 0 {
            return None;
        }
        Some(fields & 2 != 0 || fields & 1 == 0)
    }

    /// The title shows its weapon / equipment wheel (the HUD manager's `hud_quick_select`).
    ///
    /// # Safety
    /// `base` is the verified image.
    unsafe fn wheel_shown(base: usize) -> bool {
        const HASH: u32 = joaat(b"hud_quick_select");
        /// Where the entry was last, looked at first: the search is a read a step.
        static LAST: AtomicUsize = AtomicUsize::new(0);
        let shown = || {
            // SAFETY: the caller's promise.
            let (entries, count) = unsafe { hud_table(base) }?;
            let last = LAST.load(Ordering::Relaxed);
            if last < count
                && let Some((HASH, comp)) = hud_entry(entries, last)
            {
                return hud_shown(base, comp);
            }
            let (mut lo, mut hi) = (0usize, count);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let (hash, comp) = hud_entry(entries, mid)?;
                match hash.cmp(&HASH) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => {
                        LAST.store(mid, Ordering::Relaxed);
                        return hud_shown(base, comp);
                    }
                }
            }
            None
        };
        shown().unwrap_or(false)
    }

    /// `WINMAC_HUD_LOG=1`: logs each HUD component the title starts or stops showing, by its name's hash (and the
    /// name, where it is one of a few guesses), to find which one the phone is.
    ///
    /// # Safety
    /// `base` is the verified image.
    unsafe fn log_hud(base: usize) {
        use std::sync::Mutex;
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("WINMAC_HUD_LOG").is_ok_and(|v| v.trim() == "1")) {
            return;
        }
        static SHOWN: Mutex<Vec<u32>> = Mutex::new(Vec::new());
        const GUESSES: &[&[u8]] = &[
            b"hud_quick_select", b"phone", b"cellphone", b"hud_phone", b"phone_camera", b"cellphone_camera",
            b"camera", b"hud_camera", b"phone_hud", b"smartphone",
        ];
        let mut now = Vec::new();
        // SAFETY: the caller's promise.
        let Some((entries, count)) = (unsafe { hud_table(base) }) else {
            return;
        };
        for i in 0..count {
            if let Some((hash, comp)) = hud_entry(entries, i)
                && hud_shown(base, comp) == Some(true)
            {
                now.push(hash);
            }
        }
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let name = |h: u32| {
            GUESSES.iter().find(|g| joaat(g) == h).map_or(String::new(), |g| String::from_utf8_lossy(g).into_owned())
        };
        for &h in now.iter().filter(|h| !shown.contains(h)) {
            tracing::info!(hash = format_args!("{h:08x}"), name = %name(h), "controls: HUD component shown");
        }
        for &h in shown.iter().filter(|h| !now.contains(h)) {
            tracing::info!(hash = format_args!("{h:08x}"), name = %name(h), "controls: HUD component hidden");
        }
        *shown = now;
    }

    const fn joaat(name: &[u8]) -> u32 {
        let mut hash = 0u32;
        let mut i = 0;
        while i < name.len() {
            hash = hash.wrapping_add(name[i].to_ascii_lowercase() as u32);
            hash = hash.wrapping_add(hash << 10);
            hash ^= hash >> 6;
            i += 1;
        }
        hash = hash.wrapping_add(hash << 3);
        hash ^= hash >> 11;
        hash.wrapping_add(hash << 15)
    }

    /// The component `comp_id` of entity `ent_idx` in a component table; `map` and `pools` may be any values.
    fn component(ent_idx: usize, stride: usize, map: u64, pools: u64, comp_id: usize) -> Option<u64> {
        if ent_idx == INVALID_HANDLE_IDX as usize
            || !(1..=512).contains(&stride)
            || comp_id >= stride
            || !(map >= 0x1_0000 && (map >> 47) == 0 && (map & 1) == 0)
            || !ptr_ok(pools)
        {
            return None;
        }
        let slot = peek::<u16>(map + ((ent_idx * stride + comp_id) * 2) as u64)?;
        if slot == 0xffff {
            return None;
        }
        let [pool, size] = peek::<[u64; 2]>(pools + (comp_id * 16) as u64)?;
        if !ptr_ok(pool) || !(1..=0x4_0000).contains(&size) {
            return None;
        }
        let comp = pool.checked_add(u64::from(slot).checked_mul(size)?)?;
        ptr_ok(comp).then_some(comp)
    }

    /// # Safety
    /// `base` is the verified image.
    unsafe fn ped_component(base: usize, handle: u32, comp_id: usize) -> Option<u64> {
        if (handle & 0x003e_0000) != 0x0006_0000 {
            return None;
        }
        // SAFETY: `.data` globals of the image.
        let (stride, map, pools) = unsafe {
            (
                ((base + PED_COMP_STRIDE) as *const u32).read_unaligned() as usize,
                ((base + PED_COMP_MAP) as *const u64).read_unaligned(),
                ((base + PED_COMP_POOLS) as *const u64).read_unaligned(),
            )
        };
        component((handle & INVALID_HANDLE_IDX) as usize, stride, map, pools, comp_id)
    }

    /// # Safety
    /// `base` is the verified image.
    unsafe fn ped_from_pool(base: usize, ped_ref: u32) -> Option<u64> {
        let idx = ped_ref & INVALID_HANDLE_IDX;
        if idx == INVALID_HANDLE_IDX {
            return None;
        }
        // SAFETY: `.data` globals of the image.
        let pool = unsafe {
            [PED_POOL, ENTITY_POOL_PED].into_iter().map(|at| ((base + at) as *const u64).read_unaligned())
        }
        .find(|&pool| ptr_ok(pool))?;
        // The storage, the element's size at 0x08, the flags at 0x28 and their mask at 0x30.
        let [storage, size, _, _, _, flags, mask] = peek::<[u64; 7]>(pool)?;
        let (size, mask) = (u64::from(size as u32), mask as u32);
        if !ptr_ok(storage) || !ptr_ok(flags) || mask == 0 || !(1..=0x4_0000).contains(&size) {
            return None;
        }
        let flag = peek::<u32>(flags + u64::from(idx) * 4)?;
        if (flag & mask) != mask || (flag & 0x07fe_0000) != (ped_ref & 0xfffe_0000) {
            return None;
        }
        let ped = storage.checked_add(u64::from(idx).checked_mul(size)?)?;
        (entity_type(ped)? == ENTITY_TYPE_PED).then_some(ped)
    }

    /// The type of the entity at `at`.
    fn entity_type(at: u64) -> Option<u8> {
        if ptr_ok(at) { peek::<u8>(at + 0x30) } else { None }
    }

    /// The handle of the entity at `at`, if it is of type `kind`.
    fn entity_handle(at: u64, kind: u8) -> Option<u32> {
        if entity_type(at)? != kind {
            return None;
        }
        peek::<u32>(at + 0x9c)
    }

    /// The vehicle the local player is in, and its handle.
    ///
    /// # Safety
    /// `base` is the verified image; `player` may be any value.
    unsafe fn vehicle_of(base: usize, player: u64) -> Option<(u64, u32)> {
        let handle = entity_handle(player, ENTITY_TYPE_PED)?;
        let vehicle = |at: u64| {
            let veh = peek::<u64>(at)?;
            Some((veh, entity_handle(veh, ENTITY_TYPE_VEHICLE)?))
        };
        // SAFETY: the caller's promise.
        let of = |comp_id| unsafe { ped_component(base, handle, comp_id) };
        let main = || {
            let comp = of(PED_COMP_VEHICLE)?;
            if peek::<u32>(comp + 0x10)? & PED_IN_VEHICLE_BIT == 0 {
                return None;
            }
            vehicle(comp + 0x898)
        };
        let other = || {
            let comp = of(PED_COMP_VEH_ALT)?;
            if peek::<u8>(comp + 0xdb2)? & 1 == 0 {
                return None;
            }
            vehicle(comp + 0xda0)
        };
        main().or_else(other)
    }

    /// Whether `player` drives the vehicle of `handle`: the vehicle's seat component from the registry, then its
    /// driver's ped.
    ///
    /// # Safety
    /// `base` is the verified image.
    unsafe fn is_driver(base: usize, handle: u32, player: u64) -> Option<bool> {
        if (handle & 0x003e_0000) != 0x0004_0000 {
            return None;
        }
        let reg = base + GLOBAL_COMP_REGISTRY + ((handle >> 17) & 0x1f) as usize * GLOBAL_COMP_REG_STRIDE;
        // SAFETY: the registry is `.data` of the image.
        let (stride, comp_slot, map, pools) = unsafe {
            (
                ((reg + 0x14) as *const u32).read_unaligned() as usize,
                ((reg + VEH_SEAT_COMP_SLOT_OFF) as *const u8).read() as usize,
                ((reg + 0x20) as *const u64).read_unaligned(),
                ((reg + 0x30) as *const u64).read_unaligned(),
            )
        };
        if comp_slot == 0xff {
            return None;
        }
        let mgr = component((handle & INVALID_HANDLE_IDX) as usize, stride, map, pools, comp_slot)? + 0x40;
        let driver = peek::<u8>(mgr)?;
        if driver > 0x0f {
            return None;
        }
        let ped = peek::<u32>(mgr + 0x44 + u64::from(driver) * 4)?;
        // SAFETY: the caller's promise.
        Some(unsafe { ped_from_pool(base, ped) }? == player)
    }

    /// Whether the vehicle at `veh` is a plane or helicopter, which keep the on-foot keys (its model's info).
    fn is_aircraft(veh: u64) -> Option<bool> {
        let info = pointer(veh + 0x20)?;
        if peek::<u8>(info + 0x99)? & 0x07 != 5 {
            return Some(false);
        }
        let kind = peek::<u32>(info + 0x1dc)?;
        Some(kind <= 6 && (0x62u32 >> kind) & 1 != 0)
    }

    /// The player at the controls of a vehicle: `Some(true)` an aircraft's.
    ///
    /// # Safety
    /// `base` is the verified image.
    unsafe fn seat(base: usize) -> Option<bool> {
        // SAFETY: a `.data` global of the image, and the caller's promise.
        unsafe {
            let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
            let (veh, handle) = vehicle_of(base, player)?;
            is_driver(base, handle, player)?.then(|| is_aircraft(veh).unwrap_or(false))
        }
    }

    /// Whether the local player's weapon component names no weapon.
    ///
    /// # Safety
    /// `base` is the verified image.
    unsafe fn unarmed(base: usize) -> bool {
        // SAFETY: a `.data` global of the image, and the caller's promise.
        let weapon = || unsafe {
            let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
            let comp = ped_component(base, entity_handle(player, ENTITY_TYPE_PED)?, PED_COMP_WEAPON)?;
            peek::<u32>(comp + 0x1714)
        };
        weapon() == Some(WEAPON_UNARMED_HASH)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// A pointer to memory that is gone is no value, not a fault.
        #[test]
        fn memory_that_is_gone_reads_as_nothing() {
            use windows_sys::Win32::System::Memory::{
                MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc,
            };
            // SAFETY: a fresh page, written while mapped.
            let at = unsafe {
                let at = VirtualAlloc(std::ptr::null(), 0x1000, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
                assert!(!at.is_null());
                at.cast::<u64>().write(0x1234_5678);
                at as u64
            };
            assert_eq!(peek::<u64>(at), Some(0x1234_5678));
            assert_eq!(pointer(at), Some(0x1234_5678));
            assert_eq!(pointer(at + 8), None, "null is no pointer");
            // Never mapped, whatever other tests allocate.
            let at = 0x1_0000_u64 - 0x1000;
            assert_eq!(peek::<u64>(at), None);
            assert_eq!(pointer(at), None);
            assert_eq!(entity_type(0x7fff_ffff_0000), None);
            assert_eq!(component(3, 8, 0x7fff_ffff_0000, 0x7fff_ffff_0000, 1), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SEAT_HOLD_US, SeatHold};

    const CAR: Option<bool> = Some(false);
    const PLANE: Option<bool> = Some(true);

    #[test]
    fn a_short_miss_keeps_the_seat() {
        let mut hold = SeatHold::new();
        assert_eq!(hold.update(Some(CAR), 1_000), CAR);
        assert_eq!(hold.update(Some(None), 10_000), CAR);
        assert_eq!(hold.update(Some(None), 200_000), CAR);
        assert_eq!(hold.update(Some(CAR), 210_000), CAR);
        // A later miss has the whole time again.
        assert_eq!(hold.update(Some(None), 500_000), CAR);
        assert_eq!(hold.update(Some(None), 500_000 + SEAT_HOLD_US - 1), CAR);
    }

    #[test]
    fn getting_out_ends_the_seat_after_the_hold() {
        let mut hold = SeatHold::new();
        hold.update(Some(PLANE), 0);
        assert_eq!(hold.update(Some(None), 10), PLANE);
        assert_eq!(hold.update(Some(None), 10 + SEAT_HOLD_US), None);
        assert_eq!(hold.update(Some(None), 20 + SEAT_HOLD_US), None);
    }

    #[test]
    fn menus_have_no_seat_and_play_goes_on_with_the_last_one() {
        let mut hold = SeatHold::new();
        hold.update(Some(CAR), 0);
        hold.update(Some(None), 100);
        // However long the pause, the hold starts with the first miss after it.
        assert_eq!(hold.update(None, 200), None);
        assert_eq!(hold.update(None, 60_000_000), None);
        assert_eq!(hold.update(Some(None), 60_000_100), CAR);
        assert_eq!(hold.update(Some(None), 60_000_100 + SEAT_HOLD_US), None);
    }

    #[test]
    fn a_seat_read_is_taken_at_once_and_on_foot_stays_on_foot() {
        let mut hold = SeatHold::new();
        assert_eq!(hold.update(Some(None), 0), None);
        assert_eq!(hold.update(None, 10), None);
        assert_eq!(hold.update(Some(None), 20), None);
        assert_eq!(hold.update(Some(CAR), 30), CAR);
        assert_eq!(hold.update(Some(PLANE), 40), PLANE);
    }
}
