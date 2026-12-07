//! S5 (`VICTORY_LS_TEXEVENTS=1`) runtime hook installer in `victory-loader`:
//!
//! 1. 25 `ls_mips::install` replacements/call-sites (all-or-nothing)
//! 2. Shared `tex_unlock(lock)` (`0x04E8_ABE0`): chains via S2
//!    `ls_buf_hooks::register_texevents_unlock_cb` when S2 claimed it, or
//!    installs a standalone detour when S2 is OFF (zero double-hooking!)
//! 3. Bink `tex_bink_writeback_frame_planes` (`0x0532_F140`) using S4
//!    `ls_streaming_hooks::pager_windows()`
//! 4. 7 diagnostics-only `mip_counts` detours (`#[cfg(feature = "diagnostics")]`).
//!
//! Default OFF (`VICTORY_LS_TEXEVENTS=0`): strict zero-hook no-op.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicUsize, Ordering};

use victory_core::larp_bus;
use victory_core::ls_streaming_hooks::S4Windows;
use victory_core::ls_tex_hooks::{HookFn, S5Hooks, VideoSkip};
#[cfg(feature = "diagnostics")]
use victory_core::ls_tex_hooks::MipCountsGlobals;

use crate::ls_mips::MipsCallbacks;

/// Set of all RVAs claimed by S5 (`ls_mips` + `ls_tex_hooks`).
static CLAIMED_RVAS: OnceLock<Mutex<HashSet<usize>>> = OnceLock::new();

fn claimed_set() -> &'static Mutex<HashSet<usize>> {
    CLAIMED_RVAS.get_or_init(|| Mutex::new(HashSet::new()))
}

pub(crate) fn claim_rva(rva: usize) {
    claimed_set().lock().unwrap_or_else(|e| e.into_inner()).insert(rva);
}

/// Returns `true` if `rva` was claimed by S5 (`ls_mips` or `ls_tex_hooks`).
pub fn is_rva_claimed(rva: usize) -> bool {
    if rva == 0 {
        return false;
    }
    claimed_set()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&rva)
}

/// Callbacks supplied by `apps/victory` bridging `victory-loader::ls_tex_hooks`
/// into `victory-gpu::{ls_texevents, mips}` without circular crate deps.
#[derive(Clone, Copy)]
pub struct S5Callbacks {
    pub mips: MipsCallbacks,
    pub texevents_unlocking: fn(Option<u8>),
    pub texevents_video_written: fn(S4Windows, usize, u32, &[(u32, usize)]),
    pub texevents_video_skipped: fn(VideoSkip),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_hooked: fn(MipCountsGlobals),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_queued: fn(usize) -> u8,
    #[cfg(feature = "diagnostics")]
    pub mip_counts_asked: fn(usize, u8, u8, u32),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_eligible: fn(u32, u16, usize, u8, bool, bool),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_lowered: fn(i64, i64),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_expiring: fn(bool),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_released: fn(),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_record_made: fn(),
    #[cfg(feature = "diagnostics")]
    pub mip_counts_band_set: fn(u8, u8),
}

static CB: OnceLock<S5Callbacks> = OnceLock::new();

#[inline]
fn cb() -> &'static S5Callbacks {
    CB.get().expect("S5Callbacks set before S5 hooks run")
}

fn format_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")
}

/// Verifies bounds, zero double-hook, and exact prologue bytes, logging §10
/// `info!` on success and `error!` with expected vs found hex on failure.
unsafe fn install_detour_checked(
    base: usize,
    size: usize,
    f: &HookFn,
    hook: usize,
    original: &AtomicUsize,
    label: &str,
) -> bool {
    if f.rva.saturating_add(f.entry.len()) > size {
        tracing::error!(
            rva = format_args!("{:#x}", f.rva),
            name = f.name,
            label,
            "S5 hook out of image bounds"
        );
        return false;
    }
    if crate::ls_buf_hooks::is_rva_claimed(f.rva) {
        tracing::error!(
            rva = format_args!("{:#x}", f.rva),
            name = f.name,
            label,
            "S5 hook RVA already claimed by another subsystem (zero double-hook)"
        );
        return false;
    }
    // SAFETY: checked within `[base, base + size)`.
    let found = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
    if found != f.entry {
        tracing::error!(
            rva = format_args!("{:#x}", f.rva),
            name = f.name,
            label,
            expected = %format_hex(f.entry),
            found = %format_hex(found),
            "S5 hook prologue mismatch"
        );
        return false;
    }
    // SAFETY: verified prologue bytes, image mapped at `base`, no title thread running.
    match unsafe { crate::detour::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
        Ok(()) => {
            claim_rva(f.rva);
            tracing::info!(rva = format_args!("{:#x}", f.rva), name = f.name, label, "S5 detour installed");
            true
        }
        Err(e) => {
            tracing::error!(
                rva = format_args!("{:#x}", f.rva),
                name = f.name,
                label,
                error = %e,
                "S5 detour install failed"
            );
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Standalone `tex_unlock` detour (only used when S2 did NOT claim `0x04E8_ABE0`)
// ---------------------------------------------------------------------------

static ORIG_TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);

extern "system" fn detour_s5_tex_unlock(lock: *mut u8) -> u64 {
    // SAFETY: trampoline stored by `detour::detour` before hook activation.
    let orig: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_TEX_UNLOCK.load(Ordering::Acquire)) };
    let mode = if !lock.is_null() {
        // SAFETY: title's `LockInfo` struct; byte +0x3C holds the lock mode (1=read, 2..5=write).
        Some(unsafe { lock.add(0x3C).read() })
    } else {
        None
    };
    (cb().texevents_unlocking)(mode);
    let ret = orig(lock);
    (cb().texevents_unlocking)(None);
    ret
}

// ---------------------------------------------------------------------------
// Bink `tex_bink_writeback_frame_planes` detour (`0x0532_F140`)
// ---------------------------------------------------------------------------

static ORIG_WRITEBACK: AtomicUsize = AtomicUsize::new(0);
static VIDEO_FIELDS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];

extern "system" fn planes_written_back(player: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: trampoline stored by `detour::detour`.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_WRITEBACK.load(Ordering::Acquire)) };
    let result = original(player, b, c, d);
    let field = |i: usize| VIDEO_FIELDS[i].load(Ordering::Relaxed);
    let [no_textures_at, state_at, playing, set_at, sets_at, set_stride, plane_stride, sets, planes] =
        std::array::from_fn(field);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    // SAFETY: live Bink player object passed by the title; verified per-build offsets.
    let (no_textures, state) = unsafe { (p.add(no_textures_at).read(), p.add(state_at).read()) };
    if no_textures != 0 {
        (cb().texevents_video_skipped)(VideoSkip::NoTextures);
        return result;
    }
    if usize::from(state) != playing {
        (cb().texevents_video_skipped)(VideoSkip::NotPlaying);
        return result;
    }
    // SAFETY: as above.
    let set = unsafe { p.add(set_at).cast::<u32>().read_unaligned() };
    if set as usize >= sets {
        (cb().texevents_video_skipped)(VideoSkip::SetIndex);
        return result;
    }
    let mut present = Vec::with_capacity(planes);
    for plane in 0..planes {
        // SAFETY: as above: the set's planes, 16 bytes each (`{u64 buffer, u32 allocate, ...}`).
        let (buffer, allocate) = unsafe {
            let at = p.add(sets_at + set_stride * set as usize + plane_stride * plane);
            (at.cast::<u64>().read_unaligned(), at.add(8).cast::<u32>().read_unaligned())
        };
        if allocate != 0 && buffer != 0 {
            present.push((plane as u32, buffer as usize));
        }
    }
    (cb().texevents_video_written)(
        crate::ls_streaming_hooks::pager_windows(),
        player as usize,
        set,
        &present,
    );
    result
}

// ---------------------------------------------------------------------------
// Diagnostics-only `mip_counts` detours (7 functions)
// ---------------------------------------------------------------------------

#[cfg(feature = "diagnostics")]
static MIP_COUNTS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

#[cfg(feature = "diagnostics")]
unsafe fn mip_original<F: Copy>(i: usize) -> F {
    let at = MIP_COUNTS[i].load(Ordering::Acquire);
    // SAFETY: trampoline pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_add_entry(job: u64, texinfo: u64, target: u64, prio: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(0) };
    let queued = (cb().mip_counts_queued)(texinfo as usize);
    let outcome = original(job, texinfo, target, prio);
    (cb().mip_counts_asked)(texinfo as usize, target as u8, queued, outcome as u32);
    outcome
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_eligible(class: u64, slot: u64, job: u64, target: u64, force: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(1) };
    let result = original(class, slot, job, target, force);
    (cb().mip_counts_eligible)(
        class as u32,
        slot as u16,
        job as usize,
        target as u8,
        force as u8 != 0,
        result as u8 != 0,
    );
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_lower_caps(saved: u64, shortfall: u64, lo: u64, hi: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(2) };
    let read = || {
        if saved == 0 {
            return 0;
        }
        unsafe { (saved as *const i64).read_unaligned() }
    };
    let before = read();
    let result = original(saved, shortfall, lo, hi);
    (cb().mip_counts_lowered)(shortfall as i64, read().wrapping_sub(before));
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_expire(map: u64) -> u64 {
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(3) };
    (cb().mip_counts_expiring)(true);
    let result = original(map);
    (cb().mip_counts_expiring)(false);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_release(handle: u64) -> u64 {
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(4) };
    if handle != 0 && unsafe { (handle as *const u32).read_unaligned() } & 0x1FFF_FFFF != 0 {
        (cb().mip_counts_released)();
    }
    original(handle)
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_record_init(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(5) };
    (cb().mip_counts_record_made)();
    original(a, b, c, d, e, f, g)
}

#[cfg(feature = "diagnostics")]
extern "system" fn mip_set_band(owner: u64, band: u64) -> u64 {
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { mip_original(6) };
    let old = if owner != 0 { (unsafe { (owner as *const u8).add(13).read() } >> 4) & 7 } else { 4 };
    (cb().mip_counts_band_set)(old, band as u8);
    original(owner, band)
}

/// Summary of S5 hook installation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct S5InstallReport {
    pub mips_hooks: usize,
    pub tex_unlock_chained: bool,
    pub tex_unlock_direct: bool,
    pub video_planes_ok: bool,
    pub mip_counts_hooks: usize,
}

/// Installs all S5 (`VICTORY_LS_TEXEVENTS=1`) title hooks AFTER S4 (`stream_pager`,
/// `streamed_final`) and S2 (`ls_buf_hooks`) so `pager_windows()` and shared
/// `tex_unlock` chaining are ready.
///
/// Strict no-op when `VICTORY_LS_TEXEVENTS=0`.
///
/// # Safety
/// The title image of `size` bytes is mapped at `base` and no title thread has started yet.
pub unsafe fn install(
    table: Option<&'static S5Hooks>,
    base: usize,
    size: usize,
    callbacks: S5Callbacks,
) -> Result<S5InstallReport, String> {
    if !larp_bus::ls_texevents_on() {
        return Ok(S5InstallReport::default());
    }
    let Some(t) = table else {
        let msg = "VICTORY_LS_TEXEVENTS=1 requested, but no verified S5 hook table exists for this build";
        tracing::error!("{msg}");
        return Err(msg.into());
    };
    let _ = CB.set(callbacks);

    let mut report = S5InstallReport::default();

    // 1. All-or-nothing 25 `mips::install` replacements/call-sites.
    // SAFETY: image mapped at `base` of `size` bytes, no title thread started.
    report.mips_hooks = unsafe { crate::ls_mips::install(&t.mips, base, size, callbacks.mips) }?;

    // 2. Shared `tex_unlock` (`0x04E8_ABE0`): chain via S2 if claimed, else install direct detour.
    if crate::ls_buf_hooks::is_rva_claimed_by_s2(t.tex_unlock.rva) {
        crate::ls_buf_hooks::register_texevents_unlock_cb(callbacks.texevents_unlocking);
        report.tex_unlock_chained = true;
        tracing::info!(
            rva = format_args!("{:#x}", t.tex_unlock.rva),
            name = t.tex_unlock.name,
            "S5 tex_unlock chained via S2 ls_buf_hooks dispatcher (zero double-hook)"
        );
    } else {
        // SAFETY: verified prologue & bounds.
        report.tex_unlock_direct = unsafe {
            install_detour_checked(
                base,
                size,
                &t.tex_unlock,
                detour_s5_tex_unlock as *const () as usize,
                &ORIG_TEX_UNLOCK,
                "tex_unlock",
            )
        };
    }

    // 3. Bink `tex_bink_writeback_frame_planes` (`0x0532_F140`) — requires S4 pager windows.
    if crate::ls_streaming_hooks::pager_windows_known() {
        let v = &t.video_planes;
        let fields = [
            v.no_textures_at,
            v.state_at,
            usize::from(v.playing),
            v.set_at,
            v.sets_at,
            v.set_stride,
            v.plane_stride,
            v.sets as usize,
            v.planes as usize,
        ];
        for (slot, value) in VIDEO_FIELDS.iter().zip(fields) {
            slot.store(value, Ordering::Relaxed);
        }
        // SAFETY: verified prologue & bounds.
        report.video_planes_ok = unsafe {
            install_detour_checked(
                base,
                size,
                &v.writeback,
                planes_written_back as *const () as usize,
                &ORIG_WRITEBACK,
                "video_planes",
            )
        };
    } else {
        tracing::warn!(
            rva = format_args!("{:#x}", t.video_planes.writeback.rva),
            "S5 tex_bink_writeback_frame_planes skipped: S4 pager windows not initialized (enable VICTORY_LS_STREAMING=1 for Bink writeback)"
        );
    }

    // 4. Diagnostics-only 7 `mip_counts` detours.
    #[cfg(feature = "diagnostics")]
    {
        let m = &t.mip_counts;
        (callbacks.mip_counts_hooked)(MipCountsGlobals {
            slots: base + m.slots,
            classes: base + m.classes,
            limits: base + m.limits,
            starved: base + m.starved,
            pressure: base + m.pressure,
            reserve: base + m.reserve,
            used: base + m.used,
            budget: base + m.budget,
            step: base + m.step,
            view: base + m.view,
            scales: base + m.scales,
            mip_bias: base + m.mip_bias,
            motion: base + m.motion,
        });
        let detours: [(&HookFn, usize); 7] = [
            (&m.add_entry, mip_add_entry as *const () as usize),
            (&m.eligible, mip_eligible as *const () as usize),
            (&m.lower_caps, mip_lower_caps as *const () as usize),
            (&m.expire, mip_expire as *const () as usize),
            (&m.release, mip_release as *const () as usize),
            (&m.record_init, mip_record_init as *const () as usize),
            (&m.set_band, mip_set_band as *const () as usize),
        ];
        for (i, (f, hook)) in detours.into_iter().enumerate() {
            // SAFETY: verified prologue & bounds.
            if unsafe { install_detour_checked(base, size, f, hook, &MIP_COUNTS[i], "mip_counts") } {
                report.mip_counts_hooks += 1;
            }
        }
    }

    tracing::info!(
        mips_hooks = report.mips_hooks,
        tex_unlock_chained = report.tex_unlock_chained,
        tex_unlock_direct = report.tex_unlock_direct,
        video_planes = report.video_planes_ok,
        mip_counts_hooks = report.mip_counts_hooks,
        "S5 hook installation summary"
    );
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ls_tex_hooks_defaults_off_and_rva_claiming_propagates() {
        if std::env::var_os("VICTORY_LS_TEXEVENTS").is_none() {
            assert!(!larp_bus::ls_texevents_on());
            assert!(!is_rva_claimed(0));
            assert!(!is_rva_claimed(0x0012_2CE0));
            assert!(!is_rva_claimed(0x0532_F140));
        }

        let synthetic = 0x0532_F141;
        assert!(!is_rva_claimed(synthetic));
        claim_rva(synthetic);
        assert!(is_rva_claimed(synthetic));
        assert!(crate::ls_buf_hooks::is_rva_claimed(synthetic));
        claimed_set().lock().unwrap().remove(&synthetic);
        assert!(!is_rva_claimed(synthetic));
    }
}
