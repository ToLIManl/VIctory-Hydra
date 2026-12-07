//! Ported `larp-amd-main` CHANGELOG stability fixes (Phase 2 Wave 1 — S13)
//! for RAGE 9 (`game_scarlett_master.exe` `1.0.2.1`, BLAKE3
//! `b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).
//!
//! All loader hooks and patches in this module are gated behind the default-OFF
//! flag `VICTORY_LS_FIXES=1`:
//! 1. `range_allocator` (`slot_ensure` at `0x00BC_0380`): runs `slot_ensure`
//!    under the allocator's own recursive lock (`0x076B_8E70`) to prevent
//!    multi-thread double-linking cycles and watchdog hangs in busy areas.
//! 2. `audio_mix_unlock` (`0x0526_7747` -> `0x0526_7C7F` + `0x05A6_5430`):
//!    points `aud_mix_output_streams_q`'s early return at the unlocking exit so
//!    the audio thread never deadlocks (crash at `+0x4DC_BC9D`) when no audio
//!    output device is available.
//! 3. `rain_height_range` (`0x0200_E050` + call sites `0x0359_DEFD` &
//!    `0x0359_DF10`): snapshots the rain collision volume's `(top, bottom)`
//!    height range (`phase + 0xF50`) at `pass_rain_collision_render_prepare_q`
//!    so `pass_weathering_heightmap_build` reads the range matching the depth
//!    map rather than the next tick's range (eliminates ground-fog jumps in rain).
//! 4. `ui_pool_for_resolution` (`0x0247_AD45` Series S / `0x0247_AD4A` Series X):
//!    patches the 2 MiB-aligned UI memory pool size for custom resolutions so
//!    `System Init` does not hit the `+0x247AF2D` unused-pool assert; skips
//!    Series X `0x0247_AD4A` when `native_1440p` already patched it.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Result, bail};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::callhook;
use crate::rage_hook::{
    HookKind, HookSlot, install_wrapper_detour, is_rva_hooked_in_registry,
    verify_pdata_and_text_for_detour,
};
use victory_core::larp_bus;

// ============================================================================
// 1. `range_allocator` (`slot_ensure` race hang — `0x00BC_0380`)
// ============================================================================
//
// The title's range allocator with 16-bit node indices (its node array
// `[+0x908F020]`, 20-byte nodes on two doubly linked lists between a head and
// a tail sentinel; each slot's 48-byte record at `[+0x908EFF0]` names a node
// for each of its two ranges), and the race that breaks its lists.
//
// `slot_ensure(owner, size, slot)` reads a slot's two range sizes with no lock
// held, then frees and allocates each range through functions that each take
// the allocator's lock for themselves. Two worker threads that ensure the same
// slot at once both find it too small and both allocate its node, which links
// a live node twice; the lists then hold a cycle (a worker walks it forever,
// the frame never begins and the title's watchdog ends it with a write to 0 at
// +0x2215C35) or a -1 link. Holding the allocator's own recursive lock across
// the whole of `slot_ensure` keeps the lists whole.
//
// Found and fixed in VIctory (pull request 466), ported through larp-linux;
// the lock functions are the pager's (`StreamPager::lock_fn`, `unlock_fn`).

/// `slot_ensure(owner, size, slot) -> u64`, whose only caller is `+0x82CD41`.
pub const RVA_SLOT_ENSURE: usize = 0x00BC_0380;
/// Verified prologue: `push rsi; push rdi; push rbp; push rbx; sub rsp, 28h`.
pub const PRO_SLOT_ENSURE: &[u8] = &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28];
/// Offsets in the retail `1.0.2.1` image of the allocator's lock token and the
/// title's recursive lock enter/leave routines.
pub const RVA_RANGE_LOCK: usize = 0x076B_8E70;
pub const RVA_RANGE_LOCK_FN: usize = 0x0000_4B40;
pub const RVA_RANGE_UNLOCK_FN: usize = 0x04D9_DAB0;

static SLOT_ENSURE_HOOK: HookSlot =
    HookSlot::new("ls_s13_range_slot_ensure", RVA_SLOT_ENSURE, HookKind::Entry, true);
/// `slot_ensure` as it was, and the title's lock functions and the range
/// allocator's lock token, as addresses.
static SLOT_ENSURE: AtomicUsize = AtomicUsize::new(0);
static RANGE_LOCK: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static RANGE_ALLOCATOR_INSTALLED: AtomicBool = AtomicBool::new(false);

/// In place of `slot_ensure(owner, size, slot)`: the function, with the range
/// allocator's lock held from its unlocked size check to its last allocation, so
/// two workers cannot both allocate a slot's live node. The lock is the title's
/// own and recursive: the frees and allocations inside take it again as they did.
extern "system" fn slot_ensuring(owner: u64, size: u64, slot: u64) -> u64 {
    let [lock_fn, unlock_fn, lock] = [0, 1, 2].map(|i| RANGE_LOCK[i].load(Ordering::Acquire));
    // SAFETY: the title's function as it was and its lock functions, whose
    // addresses were stored before the detour was placed; the registers reach
    // the function as its caller set them.
    unsafe {
        let original: extern "system" fn(u64, u64, u64) -> u64 =
            std::mem::transmute(SLOT_ENSURE.load(Ordering::Acquire));
        let enter: extern "system" fn(usize) = std::mem::transmute(lock_fn);
        let leave: extern "system" fn(usize) = std::mem::transmute(unlock_fn);
        enter(lock);
        let result = original(owner, size, slot);
        leave(lock);
        result
    }
}

/// Detours the title's `slot_ensure` in the image at `base` to run under its
/// range allocator's lock. Without it two workers can link one node twice, and
/// the title hangs minutes to hours into play at a busy place and ends at its
/// watchdog. Call before the title runs.
unsafe fn install_range_allocator(base: usize, size: usize) -> bool {
    if !larp_bus::ls_range_lock_on() {
        tracing::info!("ls_fixes: range_allocator disabled via VICTORY_LS_RANGE_LOCK=0");
        return false;
    }
    if RVA_SLOT_ENSURE + PRO_SLOT_ENSURE.len() > size
        || RVA_RANGE_LOCK >= size
        || RVA_RANGE_LOCK_FN >= size
        || RVA_RANGE_UNLOCK_FN >= size
    {
        tracing::warn!("hook: range allocator offsets out of image bounds ({size:#x})");
        return false;
    }
    if is_rva_hooked_in_registry(RVA_SLOT_ENSURE) {
        tracing::warn!(
            rva = format_args!("{RVA_SLOT_ENSURE:#x}"),
            "hook: range allocator's slot_ensure already hooked; skipping"
        );
        return false;
    }
    if let Err(e) = verify_pdata_and_text_for_detour(RVA_SLOT_ENSURE, PRO_SLOT_ENSURE.len()) {
        tracing::warn!(
            rva = format_args!("{RVA_SLOT_ENSURE:#x}"),
            error = %e,
            "hook: range allocator's slot_ensure .pdata/.text check failed"
        );
        return false;
    }
    for (i, rva) in [RVA_RANGE_LOCK_FN, RVA_RANGE_UNLOCK_FN, RVA_RANGE_LOCK]
        .into_iter()
        .enumerate()
    {
        RANGE_LOCK[i].store(base + rva, Ordering::Release);
    }
    // SAFETY: verified retail 1.0.2.1 image mapped at `base`, single-threaded
    // startup; `install_wrapper_detour` verifies the exact prologue bytes.
    match unsafe {
        install_wrapper_detour(
            &SLOT_ENSURE_HOOK,
            base + RVA_SLOT_ENSURE,
            PRO_SLOT_ENSURE,
            Some(&[]),
            slot_ensuring as *const () as usize,
            &SLOT_ENSURE,
        )
    } {
        Ok(_) => {
            tracing::info!(
                "hook: range allocator's slot_ensure at title+{RVA_SLOT_ENSURE:#x} runs under its lock"
            );
            RANGE_ALLOCATOR_INSTALLED.store(true, Ordering::Release);
            true
        }
        Err(e) => {
            tracing::warn!(
                "hook: range allocator's slot_ensure at title+{RVA_SLOT_ENSURE:#x} not placed: {e}; its race can hang the title"
            );
            false
        }
    }
}

// ============================================================================
// 2. `audio_mix_unlock` (`0x0526_7747` / `+0x4DC_BC9D` crash)
// ============================================================================

/// The audio mixer's lock leak, and the title's mode without an audio output.
///
/// `aud_mix_output_streams_q(manager, params)` (title+0x526_7720) takes the
/// stream manager's lock (`manager+0`, a recursive lock of the title's) and,
/// when the manager has no output stream (`manager+0x52C` is 0), returns at
/// once without giving it back. Its first update leaves the lock held by the
/// job worker, the audio thread (title+0x1E9_5040) waits for it forever on its
/// next pass, nothing empties the effect command buffers the game thread fills
/// each tick, and the title breaks in `aud_cmdbuf_write_q` (title+0x4DC_BC9D)
/// once one is full, about 15 s in (frame 82). The early return is pointed at
/// the function's own unlocking exit, which ends the same way otherwise.
#[derive(Debug, Clone, Copy)]
pub struct AudioMixUnlock {
    /// Offset in the image of the early return's `je rel32` (after the lock
    /// and `cmp dword [rdi+52Ch], 0`), with its bytes.
    pub rva: usize,
    pub bytes: [u8; 6],
    /// Offset in the image of the function's unlocking exit (`mov rcx, rdi`,
    /// the epilogue, `vzeroupper` and a jump to the unlock; `rdi` holds the
    /// manager from before the lock on), with all its bytes.
    pub tail: usize,
    pub tail_bytes: [u8; 30],
    /// `aud_engine_set_no_output_q(engine, on)`: `on` (dl) 1 when the title
    /// gives up on an output, 0 when it has one again; hooked to say so, every
    /// register kept.
    pub no_output_rva: usize,
    pub no_output_entry: &'static [u8],
}

impl AudioMixUnlock {
    /// The `je rel32` that goes to [`Self::tail`] in place of [`Self::bytes`];
    /// `None` if the distance does not fit.
    pub fn patched(&self) -> Option<[u8; 6]> {
        let rel = i32::try_from(self.tail as i64 - (self.rva as i64 + 6)).ok()?;
        let mut code = [0x0F, 0x84, 0, 0, 0, 0];
        code[2..].copy_from_slice(&rel.to_le_bytes());
        Some(code)
    }
}

/// Verified `1.0.2.1` retail build descriptor for `audio_mix_unlock`.
pub const AUDIO_MIX_UNLOCK_1021: AudioMixUnlock = AudioMixUnlock {
    // je title+0x526_7CFB (the epilogue and ret that skip the unlock).
    rva: 0x0526_7747,
    bytes: [0x0F, 0x84, 0xAE, 0x05, 0x00, 0x00],
    // mov rcx, rdi; add rsp, 468h; pop rbx, rbp, rdi, rsi, r12, r13,
    // r14, r15; vzeroupper; jmp title+0x4D9_DAB0 (the unlock).
    tail: 0x0526_7C7F,
    tail_bytes: [
        0x48, 0x89, 0xF9, 0x48, 0x81, 0xC4, 0x68, 0x04, 0x00, 0x00, 0x5B, 0x5D, 0x5F, 0x5E, 0x41,
        0x5C, 0x41, 0x5D, 0x41, 0x5E, 0x41, 0x5F, 0xC5, 0xF8, 0x77, 0xE9, 0x13, 0x5E, 0xB3, 0xFF,
    ],
    // push rsi, rdi, rbx; sub rsp, 20h.
    no_output_rva: 0x05A6_5430,
    no_output_entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
};

/// Whether the title is in its mode without an audio output, as the last
/// [`audio_output_mode`] saw it.
static AUDIO_NO_OUTPUT: AtomicBool = AtomicBool::new(false);
static AUDIO_MIX_UNLOCK_INSTALLED: AtomicBool = AtomicBool::new(false);

/// Entered at `aud_engine_set_no_output_q(engine, on)`: says when the title
/// gives up on an audio output, and when it has one again after that.
unsafe extern "C" fn audio_output_mode(regs: *mut callhook::Regs) {
    // SAFETY: the thunk passes its saved registers.
    let on = unsafe { (*regs).rdx } & 0xFF != 0;
    let was = AUDIO_NO_OUTPUT.swap(on, Ordering::Relaxed);
    if on && !was {
        tracing::warn!(
            "audio: the title found no audio output it could use and runs without sound (it may stay silent until the playback device changes or the game restarts)"
        );
    } else if !on && was {
        tracing::info!("audio: the title has an output again");
    }
}

/// Points the early return of the title's audio mix, taken when it has no
/// output stream, at the function's own exit that gives the stream manager's
/// lock back, and says when the title runs without an output. Call before the
/// title runs.
unsafe fn install_audio_mix_unlock(base: usize, size: usize) -> bool {
    let p = &AUDIO_MIX_UNLOCK_1021;
    if p.rva + p.bytes.len() > size
        || p.tail + p.tail_bytes.len() > size
        || p.no_output_rva + p.no_output_entry.len() > size
    {
        tracing::warn!("hook: audio mix lock offsets out of image bounds ({size:#x})");
        return false;
    }
    // SAFETY: verified retail 1.0.2.1 image mapped at `base`, no title code
    // runs yet; `hook_entry` verifies the prologue bytes.
    if let Err(e) =
        unsafe { callhook::hook_entry(base + p.no_output_rva, p.no_output_entry, audio_output_mode) }
    {
        tracing::warn!("hook: audio output mode not watched: {e}");
    }
    // SAFETY: verified bounds inside the mapped image at `base`.
    let tail =
        unsafe { std::slice::from_raw_parts((base + p.tail) as *const u8, p.tail_bytes.len()) };
    if tail != p.tail_bytes {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit at title+{:#x} is {tail:02x?}, expected {:02x?}",
            p.tail,
            p.tail_bytes
        );
        return false;
    }
    let Some(new) = p.patched() else {
        tracing::warn!(
            "hook: audio mix lock not patched: the unlocking exit is out of a jump's reach"
        );
        return false;
    };
    // SAFETY: single-threaded startup; `patch_bytes` checks all 6 stock bytes
    // before writing a same-length `je rel32` to the unlocking exit.
    match unsafe { callhook::patch_bytes(base + p.rva, &p.bytes, &new) } {
        Ok(()) => {
            tracing::debug!(
                "hook: the audio mix gives the stream lock back when it has no output stream"
            );
            AUDIO_MIX_UNLOCK_INSTALLED.store(true, Ordering::Release);
            true
        }
        Err(e) => {
            tracing::warn!("hook: audio mix lock at title+{:#x} not patched: {e}", p.rva);
            false
        }
    }
}

// ============================================================================
// 3. `rain_height_range` (`0x0200_E050` + 2 call sites `0x0359_DEFD`/`0x0359_DF10`)
// ============================================================================

/// The rain collision volume's height range, taken with the view it belongs to.
///
/// In rain the title draws a top-down depth map of the scene around the camera
/// (the rain collision phase), and `pass_weathering_heightmap_build` turns it
/// into the map of world heights that the fog march and the weathering read:
/// `height = top + depth * (bottom - top)`. The phase's update, in the game
/// tick, writes the view and the top and bottom together. At the update/render
/// sync the phase's prepare copies the view for the depth draws, but not the
/// top and bottom: the build reads those from the phase when the render thread
/// records it, and by then the next frame's tick may have written the next
/// frame's. A frame's depth is then read with the next frame's range and every
/// height of the map is wrong for that frame: the ground fog jumps for a frame
/// whenever the range changes. Nothing in the title orders the two.
///
/// So the pair is copied where the view is, right after the prepare
/// ([`prepared`]), and the build's two reads are pointed at the copy
/// ([`read`]).
pub mod rainrange {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

    static RANGE_AT: OnceLock<usize> = OnceLock::new();
    /// The top and the bottom as the phase had them at its last prepare (the
    /// floats' bits), laid out as the phase has them: the title's two loads
    /// read them here.
    static RANGE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

    /// The hooks are about to be placed for this build. Call before them.
    pub fn hooked(range_at: usize) {
        let _ = RANGE_AT.set(range_at);
    }

    /// The phase's prepare has copied its view for the draws: the range that
    /// goes with that view is copied too.
    ///
    /// # Safety
    /// `phase` is the rain collision phase object, whose prepare just ran.
    pub unsafe fn prepared(phase: usize) {
        let Some(&range_at) = RANGE_AT.get() else {
            return;
        };
        // SAFETY: two floats of the phase object (the caller); read as bits.
        let pair = unsafe { ((phase + range_at) as *const [u32; 2]).read_unaligned() };
        RANGE[0].store(pair[0], Relaxed);
        RANGE[1].store(pair[1], Relaxed);
        #[cfg(feature = "diagnostics")]
        count::PHASE.store(phase, Relaxed);
    }

    /// What the build's two calls of the phase's getter get: an address whose
    /// `range_at` is the copy, so the load after each call reads the top or
    /// the bottom of the last prepare.
    pub fn read() -> usize {
        let range_at = RANGE_AT.get().copied().unwrap_or(0);
        #[cfg(feature = "diagnostics")]
        count::read(range_at);
        (RANGE.as_ptr() as usize).wrapping_sub(range_at)
    }

    /// Diagnostics: how often the copy differed from the phase's own range at
    /// the build's reads, which is how often the title would have read a range
    /// that was not its depth's.
    #[cfg(feature = "diagnostics")]
    pub mod count {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

        /// The phase object, from its prepare.
        pub(super) static PHASE: AtomicUsize = AtomicUsize::new(0);
        /// The build's reads (two a frame), and those at which the phase's own
        /// range was not the copy's.
        static READS: AtomicU64 = AtomicU64::new(0);
        static MOVED: AtomicU64 = AtomicU64::new(0);

        pub(super) fn read(range_at: usize) {
            READS.fetch_add(1, Relaxed);
            let phase = PHASE.load(Relaxed);
            if phase == 0 {
                return;
            }
            // SAFETY: two floats of the phase object, which lives as long as
            // the title's render phases; the tick may be writing them, and
            // either value is a range it had.
            let live = unsafe { ((phase + range_at) as *const [u32; 2]).read_volatile() };
            let copy = [super::RANGE[0].load(Relaxed), super::RANGE[1].load(Relaxed)];
            MOVED.fetch_add(u64::from(live != copy), Relaxed);
        }

        /// Returns `(reads, moved)` and resets both counters.
        pub fn take_counts() -> (u64, u64) {
            (READS.swap(0, Relaxed), MOVED.swap(0, Relaxed))
        }
    }
}

/// A direct 5-byte `call rel32` in title code: where it is and its expected bytes.
#[derive(Debug, Clone, Copy)]
pub struct CallSite {
    pub rva: usize,
    pub bytes: [u8; 5],
}

/// `pass_rain_collision_render_prepare_q(phase) -> byte`, run for every phase
/// at the update/render sync.
pub const RVA_RAIN_PREPARE: usize = 0x0200_E050;
/// Verified prologue: `push rsi; push rdi; sub rsp, 38h`.
pub const PRO_RAIN_PREPARE: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38];
/// The two calls of `pass_rain_collision_phase_get()` in
/// `pass_weathering_heightmap_build`.
pub const RAIN_READ_SITES: [CallSite; 2] = [
    CallSite { rva: 0x0359_DEFD, bytes: [0xE8, 0x2E, 0xB5, 0xC0, 0xFD] },
    CallSite { rva: 0x0359_DF10, bytes: [0xE8, 0x1B, 0xB5, 0xC0, 0xFD] },
];
/// In the phase object: the top, then the bottom (two floats, world heights).
pub const RAIN_RANGE_AT: usize = 0xF50;

static RAIN_PREPARE_HOOK: HookSlot =
    HookSlot::new("ls_s13_rain_prepare", RVA_RAIN_PREPARE, HookKind::Entry, true);
/// `pass_rain_collision_render_prepare_q` as it was.
static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);
static RAIN_HEIGHT_RANGE_INSTALLED: AtomicBool = AtomicBool::new(false);

/// In place of `pass_rain_collision_render_prepare_q(phase)`: the function
/// copies the phase's view for its depth draws, then the layer copies the
/// height range that goes with that view (`rainrange`).
extern "system" fn rain_collision_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> u64 =
        unsafe { std::mem::transmute(RAIN_PREPARE.load(Ordering::Acquire)) };
    let result = original(phase);
    // SAFETY: the rain collision phase object, whose prepare this is.
    unsafe { rainrange::prepared(phase) };
    result
}

/// In place of `pass_rain_collision_phase_get()` at the height map build's
/// two calls: the load after each reads the copy's top or bottom.
extern "system" fn rain_height_range_read() -> usize {
    rainrange::read()
}

/// Allocates an executable `jmp [rip+0]; <hook>` relay page within 32-bit
/// displacement reach of `near_to`.
fn make_relay(near_to: usize, hook: usize) -> Result<usize> {
    let page = crate::tls::near(near_to, 0)?;
    let mut code = [0u8; 14];
    code[..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]);
    code[6..14].copy_from_slice(&(hook as u64).to_le_bytes());
    // SAFETY: fresh 4096-byte writable page from `tls::near`.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
        let mut old = 0u32;
        if VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old) == 0 {
            bail!(
                "VirtualProtect(call_site relay RX) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        FlushInstructionCache(GetCurrentProcess(), page.cast(), code.len());
    }
    Ok(page as usize)
}

/// Retargets a direct 5-byte `call rel32` at `target` (verified against `old`)
/// to call `dest` (either the hook directly or a relay within `rel32` reach).
unsafe fn retarget_call_site(target: usize, old: &[u8; 5], dest: usize) -> Result<()> {
    if old[0] != 0xE8 {
        bail!("expected E8 call opcode at {target:#x}");
    }
    let rel = i32::try_from(dest as i64 - (target as i64 + 5))
        .map_err(|_| anyhow::anyhow!("call target {dest:#x} out of rel32 reach of {target:#x}"))?;
    let mut new = [0xE8u8; 5];
    new[1..].copy_from_slice(&rel.to_le_bytes());
    // SAFETY: caller verified mapped code and single-threaded startup;
    // `patch_bytes` re-checks all 5 bytes before writing.
    unsafe { callhook::patch_bytes(target, old, &new) }
}

/// Detours the rain collision phase's prepare and retargets the height map
/// build's two reads of the phase's height range in the image at `base`: the
/// build then turns a frame's depth into heights with the range that depth was
/// drawn with, not with what the next tick has made of it. Call before the
/// title runs.
unsafe fn install_rain_height_range(base: usize, size: usize) -> bool {
    const WITHOUT: &str = "the height map's build reads the range as the tick leaves it (heights off for a frame when it changes)";

    if RVA_RAIN_PREPARE + PRO_RAIN_PREPARE.len() > size
        || RAIN_READ_SITES.iter().any(|s| s.rva + s.bytes.len() > size)
    {
        tracing::warn!("hook: rain height range offsets out of image bounds ({size:#x}): {WITHOUT}");
        return false;
    }
    // Check BOTH call sites BEFORE placing the prepare detour so the two reads
    // can never disagree with each other or with prepare.
    for site in &RAIN_READ_SITES {
        // SAFETY: verified bounds inside the mapped image at `base`.
        let found = unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, 5) };
        if found != site.bytes {
            tracing::warn!(
                "hook: the height map build's call at title+{:#x} is not the code the table names: {WITHOUT}",
                site.rva
            );
            return false;
        }
    }
    if is_rva_hooked_in_registry(RVA_RAIN_PREPARE) {
        tracing::warn!(
            rva = format_args!("{RVA_RAIN_PREPARE:#x}"),
            "hook: pass_rain_collision_render_prepare_q already hooked; skipping: {WITHOUT}"
        );
        return false;
    }
    if let Err(e) = verify_pdata_and_text_for_detour(RVA_RAIN_PREPARE, PRO_RAIN_PREPARE.len()) {
        tracing::warn!(
            rva = format_args!("{RVA_RAIN_PREPARE:#x}"),
            error = %e,
            "hook: pass_rain_collision_render_prepare_q .pdata/.text check failed: {WITHOUT}"
        );
        return false;
    }
    // Pre-allocate the shared relay for both call sites (only 19 bytes apart)
    // before mutating any image bytes.
    let hook_fn = rain_height_range_read as *const () as usize;
    let call_dest = if RAIN_READ_SITES.iter().all(|s| {
        i32::try_from(hook_fn as i64 - ((base + s.rva) as i64 + 5)).is_ok()
    }) {
        hook_fn
    } else {
        match make_relay(base + RAIN_READ_SITES[0].rva, hook_fn) {
            Ok(relay) => relay,
            Err(e) => {
                tracing::warn!(
                    "hook: rain height range relay allocation failed: {e}; {WITHOUT}"
                );
                return false;
            }
        }
    };
    if !RAIN_READ_SITES.iter().all(|s| {
        i32::try_from(call_dest as i64 - ((base + s.rva) as i64 + 5)).is_ok()
    }) {
        tracing::warn!("hook: rain height range relay out of rel32 reach; {WITHOUT}");
        return false;
    }

    rainrange::hooked(RAIN_RANGE_AT);

    // SAFETY: verified retail 1.0.2.1 image mapped at `base`, single-threaded startup.
    match unsafe {
        install_wrapper_detour(
            &RAIN_PREPARE_HOOK,
            base + RVA_RAIN_PREPARE,
            PRO_RAIN_PREPARE,
            Some(&[]),
            rain_collision_prepared as *const () as usize,
            &RAIN_PREPARE,
        )
    } {
        Ok(_) => tracing::debug!(
            "hook: pass_rain_collision_render_prepare_q at title+{RVA_RAIN_PREPARE:#x} (the height range copied with the view)"
        ),
        Err(e) => {
            tracing::warn!(
                "hook: pass_rain_collision_render_prepare_q at title+{RVA_RAIN_PREPARE:#x} not placed: {e}; {WITHOUT}"
            );
            return false;
        }
    }

    for site in &RAIN_READ_SITES {
        // SAFETY: direct call of this exact image, compared above; the hook has
        // the called function's signature; no title code runs yet.
        match unsafe { retarget_call_site(base + site.rva, &site.bytes, call_dest) } {
            Ok(()) => tracing::debug!(
                "hook: the height map build's call at title+{:#x} reads the copied height range",
                site.rva
            ),
            Err(e) => panic!(
                "the height map build's call at title+{:#x} not changed after it was compared: {e}; its two reads would \
                 be of different ranges",
                site.rva
            ),
        }
    }
    RAIN_HEIGHT_RANGE_INSTALLED.store(true, Ordering::Release);
    true
}

// ============================================================================
// 4. `ui_pool_for_resolution` (Series S `0x0247_AD45` / Series X `0x0247_AD4A`)
// ============================================================================

/// Series X UI memory pool immediate (`mov ecx, 0x04000000`, 64 MiB).
pub const RVA_UI_POOL_X: usize = 0x0247_AD4A;
pub const STOCK_UI_POOL_X: [u8; 5] = [0xB9, 0x00, 0x00, 0x00, 0x04];
/// Series S UI memory pool immediate (`mov eax, 0x05200000`, 82 MiB).
pub const RVA_UI_POOL_S: usize = 0x0247_AD45;
pub const STOCK_UI_POOL_S: [u8; 5] = [0xB8, 0x00, 0x00, 0x20, 0x05];

static UI_POOL_PATCHED: AtomicBool = AtomicBool::new(false);

/// Computes the 2 MiB-aligned UI memory pool size for two 3840x2160 legacy UI
/// surfaces plus two `w x h` RGBA8 64 KiB-tiled (`SW_64KB_D_X`, 128x128 px/tile)
/// UI targets. The title asserts at `+0x247AF2D` that at most `0x1FFFFF` bytes
/// remain unused in this pool (Issues #7 & #14).
pub fn ui_pool_bytes_for(w: u32, h: u32) -> u32 {
    let surface_64k = |sw: u32, sh: u32| -> u64 {
        u64::from(sw.div_ceil(128)) * u64::from(sh.div_ceil(128)) * 65_536
    };
    let total = surface_64k(3840, 2160) * 2 + surface_64k(w, h) * 2;
    total.next_multiple_of(2 << 20) as u32
}

/// Computes the `(rva, expected_bytes, replacement_bytes, pool_bytes)` patch
/// plan for a requested output resolution, coordinating with `native_1440p.rs`
/// so `0x0247_AD4A` is never touched when `native_1440p` is active.
pub fn ui_pool_patch_plan(
    series_s: bool,
    native_1440p: bool,
    (w, h): (u32, u32),
) -> Option<(usize, [u8; 5], [u8; 5], u32)> {
    // `native_1440p::prepare()` already patched Series X `0x0247_AD4A` on the
    // prepared image before mapping — skip it here so there is zero conflict.
    if !series_s && native_1440p {
        return None;
    }
    // Stock Series X @ 3840x2160 (legacy flag 0) and Stock Series S @ 1920x1080
    // already match the binary's stock immediates.
    if (!series_s && (w, h) == (3840, 2160)) || (series_s && (w, h) == (1920, 1080)) {
        return None;
    }
    let pool = ui_pool_bytes_for(w, h);
    let bytes = pool.to_le_bytes();
    if series_s {
        Some((
            RVA_UI_POOL_S,
            STOCK_UI_POOL_S,
            [0xB8, bytes[0], bytes[1], bytes[2], bytes[3]],
            pool,
        ))
    } else {
        Some((
            RVA_UI_POOL_X,
            STOCK_UI_POOL_X,
            [0xB9, bytes[0], bytes[1], bytes[2], bytes[3]],
            pool,
        ))
    }
}

/// Parses a `WxH` resolution string within plausible console bounds.
pub fn parse_resolution(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.trim().split_once(['x', 'X'])?;
    let w = w.trim().parse::<u32>().ok()?;
    let h = h.trim().parse::<u32>().ok()?;
    ((640..=7680).contains(&w) && (360..=4320).contains(&h)).then_some((w, h))
}

fn detected_ui_pool_target() -> Option<(bool, bool, (u32, u32))> {
    let (series_s, native_1440p) = match larp_bus::ls_ui_pool_context() {
        Some(ctx) => ctx,
        None => {
            let series_s = std::env::var("VICTORY_MENU_CONSOLE")
                .ok()
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("series-s"));
            let native_1440p = std::env::var("VICTORY_NATIVE_1440P").as_deref() == Ok("1")
                || std::env::var("VICTORY_RENDER_1080P").as_deref() == Ok("1");
            (series_s, native_1440p)
        }
    };
    // Series X with `native_1440p=true` is already patched by `native_1440p::prepare()`;
    // Series X with `native_1440p=false` keeps the legacy UI flag at 0 (stock 64 MiB pool),
    // where `VICTORY_MENU_OUTPUT` / `VICTORY_DISPLAY_MODE` only change DXGI/DLSS output size.
    // Patching `0x0247_AD4A` in that mode would leave >0x1FFFFF unused bytes and hit the
    // title's `+0x247AF2D` `int3` assert during System Init.
    if !series_s {
        return None;
    }
    let res = ["VICTORY_OUTPUT", "VICTORY_MENU_OUTPUT", "VICTORY_DISPLAY_MODE"]
        .into_iter()
        .find_map(|var| std::env::var(var).ok().and_then(|v| parse_resolution(&v)))?;
    Some((series_s, native_1440p, res))
}

/// Patches the Series S (`+0x247AD45`) or Series X (`+0x247AD4A`, when
/// `native_1440p` is inactive) UI memory pool size in the retail build when a
/// custom output resolution is requested, preventing the `+0x247AF2D`
/// (`exit -2147483645`) assert at `System Init`.
pub unsafe fn ui_pool_for_resolution(
    base: usize,
    size: usize,
    series_s: bool,
    native_1440p: bool,
    (w, h): (u32, u32),
) -> bool {
    let Some((rva, expected, replacement, pool)) =
        ui_pool_patch_plan(series_s, native_1440p, (w, h))
    else {
        if !series_s && native_1440p {
            tracing::debug!(
                "hook: UI pool at title+{RVA_UI_POOL_X:#x} left to native_1440p (zero conflict)"
            );
        }
        return false;
    };
    if rva + expected.len() > size {
        tracing::warn!("hook: UI pool at title+{rva:#x} out of image bounds ({size:#x})");
        return false;
    }
    // SAFETY: verified retail 1.0.2.1 image mapped at `base`, single-threaded
    // startup; `patch_bytes` verifies exact stock opcode bytes before patching.
    match unsafe { callhook::patch_bytes(base + rva, &expected, &replacement) } {
        Ok(()) => {
            tracing::info!(
                series_s,
                width = w,
                height = h,
                pool_mb = pool >> 20,
                rva = format_args!("{rva:#x}"),
                "hook: UI memory pool patched for custom resolution"
            );
            UI_POOL_PATCHED.store(true, Ordering::Release);
            true
        }
        Err(e) => {
            tracing::warn!("hook: UI pool at title+{rva:#x} not patched: {e}");
            false
        }
    }
}

// ============================================================================
// Status accessors & single-threaded startup installer
// ============================================================================

pub fn range_allocator_installed() -> bool {
    RANGE_ALLOCATOR_INSTALLED.load(Ordering::Acquire)
}

pub fn audio_mix_unlock_installed() -> bool {
    AUDIO_MIX_UNLOCK_INSTALLED.load(Ordering::Acquire)
}

pub fn rain_height_range_installed() -> bool {
    RAIN_HEIGHT_RANGE_INSTALLED.load(Ordering::Acquire)
}

pub fn ui_pool_patched() -> bool {
    UI_POOL_PATCHED.load(Ordering::Acquire)
}

/// Installs all S13 loader-side larp CHANGELOG stability fixes when
/// `VICTORY_LS_FIXES=1` is enabled.
///
/// # Safety
/// Must be called once during single-threaded startup after
/// `rage_hook::verify_rage_1021_mapped(base, size)` and `.pdata`/`.text`
/// initialization succeeded, while no title code is running yet.
pub unsafe fn install(base: usize, size: usize) {
    if !larp_bus::ls_fixes_on() {
        return;
    }
    if larp_bus::take_ls_fixes_startup_log() {
        tracing::info!(
            "VICTORY_LS_FIXES on: larp CHANGELOG stability fixes (range_allocator 0xBC0380, audio_mix_unlock 0x5267747, rain_height_range 0x200E050, XMA lock-split, DRED removal_data, Series S ui_pool)"
        );
    }

    // SAFETY: verified retail 1.0.2.1 image mapped at `base`, single-threaded startup.
    let range_ok = unsafe { install_range_allocator(base, size) };
    let audio_ok = unsafe { install_audio_mix_unlock(base, size) };
    let rain_ok = unsafe { install_rain_height_range(base, size) };
    let ui_pool_ok = match detected_ui_pool_target() {
        Some((series_s, native_1440p, res)) => {
            unsafe { ui_pool_for_resolution(base, size, series_s, native_1440p, res) }
        }
        None => false,
    };

    tracing::debug!(
        range_allocator = range_ok,
        audio_mix_unlock = audio_ok,
        rain_height_range = rain_ok,
        ui_pool = ui_pool_ok,
        "ls_fixes: S13 loader install complete"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The early return's `je` is retargeted from the plain epilogue to the
    /// unlocking exit, and nothing else about the instruction changes.
    #[test]
    fn the_audio_mix_early_return_goes_to_the_unlocking_exit() {
        let p = AUDIO_MIX_UNLOCK_1021;
        let next = p.rva as i64 + 6;
        let old = i32::from_le_bytes(p.bytes[2..].try_into().unwrap()) as i64;
        assert_eq!(p.bytes[..2], [0x0F, 0x84], "a je rel32");
        assert!(
            next + old > p.tail as i64,
            "the plain epilogue follows the unlocking exit"
        );
        let new = p.patched().expect("in reach");
        assert_eq!(new[..2], [0x0F, 0x84]);
        let rel = i32::from_le_bytes(new[2..].try_into().unwrap()) as i64;
        assert_eq!(next + rel, p.tail as i64);
        assert_eq!(p.patched(), Some([0x0F, 0x84, 0x32, 0x05, 0x00, 0x00]));
    }

    #[test]
    fn ui_pool_matches_known_console_and_1440p_sizes() {
        assert_eq!(ui_pool_bytes_for(1920, 1080), 0x0520_0000); // 82 MiB (exact Series S stock)
        assert_eq!(ui_pool_bytes_for(2560, 1440), 0x05E0_0000); // 94 MiB (exact Darner 1440p)
        assert_eq!(ui_pool_bytes_for(3840, 2160), 0x0800_0000); // 128 MiB (exact Darner 4K S)
        assert_eq!(ui_pool_bytes_for(1664, 936), 0x04E0_0000); // 78 MiB
        assert_eq!(ui_pool_bytes_for(1280, 720), 0x0480_0000); // 72 MiB
    }

    #[test]
    fn ls_fixes_defaults_off_and_coordinates_ui_pool_with_native_1440p() {
        if std::env::var_os("VICTORY_LS_FIXES").is_none() {
            assert!(!larp_bus::ls_fixes_on());
            assert!(!range_allocator_installed());
            assert!(!audio_mix_unlock_installed());
            assert!(!rain_height_range_installed());
            assert!(!ui_pool_patched());
        }

        // Series X with native_1440p active: MUST skip 0x0247_AD4A (zero conflict).
        assert_eq!(ui_pool_patch_plan(false, true, (2560, 1440)), None);
        assert_eq!(ui_pool_patch_plan(false, true, (1920, 1080)), None);

        // Stock console sizes need no patch.
        assert_eq!(ui_pool_patch_plan(false, false, (3840, 2160)), None);
        assert_eq!(ui_pool_patch_plan(true, false, (1920, 1080)), None);

        // Series S custom resolutions target 0x0247_AD45 (`mov eax, imm32`).
        let (rva_s, expect_s, repl_s, pool_s) =
            ui_pool_patch_plan(true, false, (1280, 720)).expect("Series S 720p patch");
        assert_eq!(rva_s, RVA_UI_POOL_S);
        assert_eq!(expect_s, STOCK_UI_POOL_S);
        assert_eq!(pool_s, 0x0480_0000);
        assert_eq!(repl_s, [0xB8, 0x00, 0x00, 0x80, 0x04]);

        // Series X custom resolution without native_1440p targets 0x0247_AD4A (`mov ecx, imm32`).
        let (rva_x, expect_x, repl_x, pool_x) =
            ui_pool_patch_plan(false, false, (2560, 1440)).expect("Series X custom 1440p patch");
        assert_eq!(rva_x, RVA_UI_POOL_X);
        assert_eq!(expect_x, STOCK_UI_POOL_X);
        assert_eq!(pool_x, 0x05E0_0000);
        assert_eq!(repl_x, [0xB9, 0x00, 0x00, 0xE0, 0x05]);

        // Verified RVAs and rainrange copy/read offset round-trip.
        assert_eq!(RVA_SLOT_ENSURE, 0x00BC_0380);
        assert_eq!(RVA_RAIN_PREPARE, 0x0200_E050);
        assert_eq!(RAIN_READ_SITES[0].rva, 0x0359_DEFD);
        assert_eq!(RAIN_READ_SITES[1].rva, 0x0359_DF10);
        assert_eq!(RAIN_RANGE_AT, 0xF50);

        // Verify `rainrange::prepared` + `rainrange::read` expose the copied
        // `(top, bottom)` pair at `returned_ptr + 0xF50`.
        let mut fake_phase = vec![0u32; (RAIN_RANGE_AT / 4) + 2];
        let top_bits = 123.5f32.to_bits();
        let bottom_bits = (-45.25f32).to_bits();
        fake_phase[RAIN_RANGE_AT / 4] = top_bits;
        fake_phase[RAIN_RANGE_AT / 4 + 1] = bottom_bits;
        rainrange::hooked(RAIN_RANGE_AT);
        // SAFETY: `fake_phase` holds at least `RAIN_RANGE_AT + 8` bytes.
        unsafe { rainrange::prepared(fake_phase.as_ptr() as usize) };
        let base_ptr = rainrange::read();
        // SAFETY: `base_ptr.wrapping_add(RAIN_RANGE_AT)` points at `rainrange::RANGE`.
        let copied = unsafe {
            ((base_ptr.wrapping_add(RAIN_RANGE_AT)) as *const [u32; 2]).read_unaligned()
        };
        assert_eq!(copied, [top_bits, bottom_bits]);
    }
}
