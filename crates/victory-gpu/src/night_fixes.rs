//! Flag-gated fixes and 1 Hz telemetry for Workstream W2 (`NIGHT_PLAN_20261206.md` & `VIDEO_BUGS_report.md`):
//! - **B1 (`VICTORY_FIX_TEX_FLICKER_V2=1`, default `0`):**
//!   - **B1-A (`f=639` neutral-grey `(128,128,128)` flashes, `14,203` slots):** Keeps valid
//!     old multi-mip SRVs (`mips >= 2`) across `Kin::Moved` mip-prepend/relocation rewrites
//!     while rejecting unrelated `Kin::Sized` swaps and 1-mip ping-pong render targets, rescues
//!     superseded `A -> B -> C` flips, and wakes placed textures on aliased 64 KiB physical pages
//!     (`66` `CHANGED_AFTER_UPLOAD_NO_NOTIFY` warnings).
//!   - **B1-B (unaligned raw buffer twins):** Fixes `ListViews` `beside()` so unaligned
//!     raw buffer twins (`368-406/frame`) are patched in place instead of nulled (without
//!     touching `VICTORY_REMAP_SYNC` or `VICTORY_SUBMIT_BACKPRESSURE`).
//! - **B3 (`VICTORY_FIX_MIP_BLUR=1`, default `0`):**
//!   - Eliminates `731,363` (`40.4%`) `RemapQueue` history evictions via interval compaction before
//!     eviction and larger ring capacity (`1M`).
//!   - Wakes dead `VICTORY_PAGE_WRITES_TEX=1` (`0` events in `watch.rs:4377`) on completed reads.
//!   - Avoids false standby-cache `PRESSURED` latching when commit & shared GPU RAM have headroom
//!     (keeping `ramtrim::class_open` strictly stock to avoid 37s working-set scan stalls).
//!   - Serves `urgent` (`FLAG_MAPPED`/`FLAG_SOON`) and `fresh` mip upgrades ahead of speculative
//!     `FLAG_CHECKED` rechecks in `TextureQueue` (`oldest 2,937f` -> FIFO bounded) and applies
//!     automatic upscaler negative `MipLODBias` (`log2(render/display)`) on world heap samplers.
//! - **B5 (`VICTORY_FIX_CAR_VANISH=1` [full `TailRing` + CPU fixes] or `=soft` [CPU-only, no
//!   `.translator` change], default `0`):**
//!   - Eliminates the `[737,280..1,236,992)` direct bindless `NULL (999,999)` hole via zero-load
//!     ALU `ViewRemapMode::TailRing` (`745,472 + ((idx - 737,280) & 0xFFFF)` with `188,991`
//!     dynamic table slots), eliminates the 4-frame `COPIED_GRACE` `NULL` window on persistent
//!     bindless slots (`[0..737,280)` and `[1,236,992..1,245,184)`), isolates unread neighbor
//!     slots in `tables`, mirrors read persistent buffer slots alongside `ListViews`, and enables
//!     the `ListViews` raw-twin fix (without forcing `remap_sync` or `submit_backpressure`).

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;
const END_CHUNK: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum B5Mode {
    Off,
    /// CPU-only B5 fixes (`0` `.translator` / PSO cache key change).
    SoftCpuOnly,
    /// Full `ViewRemapMode::TailRing` middle-ring ALU remap + all CPU B5 fixes
    /// (adds `remap_mode=tail_ring_v1` to `.translator`).
    FullTailRing,
}

/// Parses `VICTORY_FIX_CAR_VANISH` (`0`/unset = `Off`, `1`/`ring`/`full` = `FullTailRing`,
/// `soft`/`cpu` = `SoftCpuOnly`).
pub fn parse_b5_mode(raw: Option<&str>) -> B5Mode {
    let Some(s) = raw.map(str::trim) else {
        return B5Mode::Off;
    };
    if s == "1" || s.eq_ignore_ascii_case("ring") || s.eq_ignore_ascii_case("full") {
        B5Mode::FullTailRing
    } else if s.eq_ignore_ascii_case("soft") || s.eq_ignore_ascii_case("cpu") {
        B5Mode::SoftCpuOnly
    } else {
        B5Mode::Off
    }
}

#[inline]
pub fn b5_mode() -> B5Mode {
    static MODE: OnceLock<B5Mode> = OnceLock::new();
    *MODE.get_or_init(|| parse_b5_mode(std::env::var("VICTORY_FIX_CAR_VANISH").ok().as_deref()))
}

/// `VICTORY_FIX_TEX_FLICKER_V2=1` (default OFF `false`).
#[inline]
pub fn b1_tex_flicker_v2() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FIX_TEX_FLICKER_V2").is_some_and(|v| v == "1"))
}

/// `VICTORY_FIX_MIP_BLUR=1` (default OFF `false`).
#[inline]
pub fn b3_mip_blur() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FIX_MIP_BLUR").is_some_and(|v| v == "1"))
}

/// `VICTORY_FIX_CAR_VANISH=1` (or `soft`; default OFF `false`).
#[inline]
pub fn b5_car_vanish() -> bool {
    b5_mode() != B5Mode::Off
}

/// Whether `VICTORY_FIX_CAR_VANISH=1` activates `ViewRemapMode::TailRing` (`[737,280..1,236,992)`
/// mapped to `[745,472..811,008)` instead of `NULL 999,999`).
#[inline]
pub fn b5_tail_ring_enabled() -> bool {
    b5_mode() == B5Mode::FullTailRing
}

// ---------------------------------------------------------------------------
// Telemetry Atomics (1 Hz `[NIGHT:B1]`, `[NIGHT:B3]`, `[NIGHT:B5]` logs)
// ---------------------------------------------------------------------------

pub static B1_MOVED_KEPT: AtomicU64 = AtomicU64::new(0);
pub static B1_SIZED_REJECTED: AtomicU64 = AtomicU64::new(0);
pub static B1_MOVED_REJECTED: AtomicU64 = AtomicU64::new(0);
pub static B1_FLIPS_RESCUED: AtomicU64 = AtomicU64::new(0);
pub static B1_ALIAS_WAKES: AtomicU64 = AtomicU64::new(0);

pub static B3_URGENT_DUE: AtomicU64 = AtomicU64::new(0);
pub static B3_FRESH_DUE: AtomicU64 = AtomicU64::new(0);
pub static B3_RECHECK_DEFERRED: AtomicU64 = AtomicU64::new(0);
pub static B3_OLDEST_DUE_FRAMES: AtomicU64 = AtomicU64::new(0);
pub static B3_REMAP_COMPACTED: AtomicU64 = AtomicU64::new(0);
pub static B3_PAGE_WRITES_WOKEN: AtomicU64 = AtomicU64::new(0);
pub static B3_RAM_UNTHROTTLED: AtomicU64 = AtomicU64::new(0);
pub static B3_LAST_MIP_BIAS_BITS: AtomicU32 = AtomicU32::new(0);

pub static B5_IMM_PERSIST_MIRRORED: AtomicU64 = AtomicU64::new(0);
pub static B5_HOLE_RING_MIRRORED: AtomicU64 = AtomicU64::new(0);
pub static B5_HOLE_DIRECT_WRITES: AtomicU64 = AtomicU64::new(0);
pub static B5_UNREAD_TABLE_SPARED: AtomicU64 = AtomicU64::new(0);
pub static B5_TABLE_BUF_MIRRORED: AtomicU64 = AtomicU64::new(0);
pub static B5_UPPER_LIVE: AtomicU32 = AtomicU32::new(0);
pub static B5_UPPER_UNMIRRORED: AtomicU32 = AtomicU32::new(0);
pub static B5_SKIPPED_DEAD_TWINS: AtomicU64 = AtomicU64::new(0);

static ENG_STREAM_USED_MB: AtomicU32 = AtomicU32::new(0);
static ENG_STREAM_PEAK_MB: AtomicU32 = AtomicU32::new(0);
static ENG_STREAM_BUDGET_MB: AtomicU32 = AtomicU32::new(0);
static ENG_STREAM_OOM: AtomicU32 = AtomicU32::new(0);
static ENG_TEX_MIP_SCALE_BITS: AtomicU32 = AtomicU32::new(0);

/// Updated from `victory-loader::rage_hook` at `Present` with verified RAGE 9
/// streaming pool and texture mip-scale globals.
pub fn publish_engine_stream_telemetry(
    used_mb: u32,
    peak_mb: u32,
    budget_mb: u32,
    oom: u8,
    tex_mip_scale: f32,
) {
    ENG_STREAM_USED_MB.store(used_mb, Ordering::Relaxed);
    ENG_STREAM_PEAK_MB.store(peak_mb, Ordering::Relaxed);
    ENG_STREAM_BUDGET_MB.store(budget_mb, Ordering::Relaxed);
    ENG_STREAM_OOM.store(u32::from(oom), Ordering::Relaxed);
    ENG_TEX_MIP_SCALE_BITS.store(tex_mip_scale.to_bits(), Ordering::Relaxed);
}

/// Emits per-second `[NIGHT:B1]`, `[NIGHT:B3]`, and `[NIGHT:B5]` telemetry lines
/// strictly for whichever night fix flags are enabled (`0` overhead when all OFF).
pub fn emit_1s_logs(frame: u64) {
    let b1 = b1_tex_flicker_v2();
    let b3 = b3_mip_blur();
    let b5 = b5_car_vanish();
    if !b1 && !b3 && !b5 {
        return;
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    {
        let mut guard = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if guard.is_some_and(|prev| now.saturating_duration_since(prev) < Duration::from_secs(1)) {
            return;
        }
        *guard = Some(now);
    }

    let used_mb = ENG_STREAM_USED_MB.load(Ordering::Relaxed);
    let peak_mb = ENG_STREAM_PEAK_MB.load(Ordering::Relaxed);
    let budget_mb = ENG_STREAM_BUDGET_MB.load(Ordering::Relaxed);
    let oom = ENG_STREAM_OOM.load(Ordering::Relaxed);
    let mip_scale = f32::from_bits(ENG_TEX_MIP_SCALE_BITS.load(Ordering::Relaxed));

    if b1 {
        let moved_kept = B1_MOVED_KEPT.swap(0, Ordering::Relaxed);
        let sized_rej = B1_SIZED_REJECTED.swap(0, Ordering::Relaxed);
        let moved_rej = B1_MOVED_REJECTED.swap(0, Ordering::Relaxed);
        let flips_rescued = B1_FLIPS_RESCUED.swap(0, Ordering::Relaxed);
        let alias_wakes = B1_ALIAS_WAKES.swap(0, Ordering::Relaxed);
        tracing::info!(
            "[NIGHT:B1] frame={frame} moved_kept={moved_kept} sized_rejected={sized_rej} rt1mip_rejected={moved_rej} flips_rescued={flips_rescued} alias_wakes={alias_wakes}"
        );
    }

    if b3 {
        let urgent = B3_URGENT_DUE.swap(0, Ordering::Relaxed);
        let fresh = B3_FRESH_DUE.swap(0, Ordering::Relaxed);
        let deferred = B3_RECHECK_DEFERRED.swap(0, Ordering::Relaxed);
        let oldest = B3_OLDEST_DUE_FRAMES.swap(0, Ordering::Relaxed);
        let compacted = B3_REMAP_COMPACTED.swap(0, Ordering::Relaxed);
        let pw_woken = B3_PAGE_WRITES_WOKEN.swap(0, Ordering::Relaxed);
        let unthrottled = B3_RAM_UNTHROTTLED.swap(0, Ordering::Relaxed);
        let bias = f32::from_bits(B3_LAST_MIP_BIAS_BITS.load(Ordering::Relaxed));
        tracing::info!(
            "[NIGHT:B3] frame={frame} urgent_due={urgent} fresh_due={fresh} recheck_deferred={deferred} oldest_due_frames={oldest} remap_compacted={compacted} page_writes_woken={pw_woken} ram_unthrottled={unthrottled} mip_bias={bias:+.3} stream_used_mb={used_mb}/{budget_mb} peak_mb={peak_mb} stream_oom={oom} eng_mip_scale={mip_scale:.2}"
        );
    }

    if b5 {
        let mode = match b5_mode() {
            B5Mode::FullTailRing => "tail_ring",
            B5Mode::SoftCpuOnly => "soft_cpu",
            B5Mode::Off => "off",
        };
        let imm = B5_IMM_PERSIST_MIRRORED.swap(0, Ordering::Relaxed);
        let ring_mir = B5_HOLE_RING_MIRRORED.swap(0, Ordering::Relaxed);
        let hole_dir = B5_HOLE_DIRECT_WRITES.swap(0, Ordering::Relaxed);
        let spared = B5_UNREAD_TABLE_SPARED.swap(0, Ordering::Relaxed);
        let tbl_buf = B5_TABLE_BUF_MIRRORED.swap(0, Ordering::Relaxed);
        let dead_twins = B5_SKIPPED_DEAD_TWINS.swap(0, Ordering::Relaxed);
        let upper_live = B5_UPPER_LIVE.load(Ordering::Relaxed);
        let upper_unmirrored = B5_UPPER_UNMIRRORED.load(Ordering::Relaxed);
        tracing::info!(
            "[NIGHT:B5] frame={frame} mode={mode} imm_persist_mirrored={imm} hole_ring_mirrored={ring_mir} hole_direct_writes={hole_dir} unread_table_spared={spared} table_buf_mirrored={tbl_buf} dead_twins_skipped={dead_twins} upper_live={upper_live} upper_unmirrored={upper_unmirrored} stream_used_mb={used_mb}/{budget_mb} stream_oom={oom}"
        );
    }
}

// ---------------------------------------------------------------------------
// B1 Pure Logic: Texture Stand-In Verification & Flip Rescue
// ---------------------------------------------------------------------------

/// Verifies whether `old` (`[a, a + old_bytes)`) and `new` (`[b, b + new_bytes)`)
/// share the **same non-trivial tail-mip 4 KiB block**, proving `new` is a genuine
/// mip-stream upgrade or relocation of `old` rather than slot reuse by an unrelated
/// texture (`Claude 04:25 B1-A directive`):
/// - On Xbox Scarlett RDNA2 (`victory_formats::texture::Layout::bytes_from`), packed
///   tail mips (`1x1 .. 16x16`) sit at offset `0` (`[0..4096)`) while newly streamed
///   `mip 0` sits at the high end (`bytes - 4096`), where `old`'s `mip 0` was unmapped
///   or unpopulated (which caused stock `same_ends` to reject `96.2%` = `14,203` of
///   valid mip upgrades!).
/// - On linear/array layouts where `mip 0` is at `0` and tail mips are at the end,
///   `[old_bytes - 4096 .. old_bytes)` matches `[new_bytes - 4096 .. new_bytes)`.
/// - A 4 KiB block that is uniform/constant (e.g. all `0x00` or all `0xFF`) is NOT
///   accepted alone so blank-bordered render targets or cleared pools never false-match.
/// - 1-mip large surfaces (`mips <= 1 && bytes >= 64 KiB`, e.g. `960x540 fmt=67` RTs)
///   are always rejected.
pub fn b1_same_texture_tail_mip(
    a: u64,
    old_bytes: u64,
    old_mips: u32,
    b: u64,
    new_bytes: u64,
    new_mips: u32,
    read: impl Fn(u64, &mut [u8]) -> bool,
) -> bool {
    if a == 0 || b == 0 || old_bytes == 0 || new_bytes == 0 {
        return false;
    }
    if a == b && old_bytes == new_bytes {
        return true;
    }
    if (old_mips <= 1 || new_mips <= 1) && old_bytes.max(new_bytes) >= 65_536 {
        return false;
    }

    let non_uniform = |slice: &[u8]| -> bool {
        let Some(&first) = slice.first() else {
            return false;
        };
        // Reject uniform blocks (all 0x00, all 0x80, all 0xFF, etc.) or blocks with < 8 non-zero bytes.
        let mut diff = 0usize;
        let mut nz = 0usize;
        for &byte in slice {
            diff += usize::from(byte != first);
            nz += usize::from(byte != 0);
            if diff >= 8 && nz >= 8 {
                return true;
            }
        }
        false
    };

    let mut x = [0u8; END_CHUNK as usize];
    let mut y = [0u8; END_CHUNK as usize];

    // Small textures (<= 4 KiB): compare whole span directly.
    let min_bytes = old_bytes.min(new_bytes);
    if min_bytes <= END_CHUNK {
        let len = min_bytes as usize;
        return read(a, &mut x[..len]) && read(b, &mut y[..len]) && x[..len] == y[..len];
    }

    // 1. Check Xbox RDNA2 packed tail-mip block at offset `0` (`[0 .. 4096)`).
    let head_len = END_CHUNK as usize;
    if read(a, &mut x[..head_len])
        && read(b, &mut y[..head_len])
        && x[..head_len] == y[..head_len]
        && non_uniform(&x[..head_len])
    {
        return true;
    }

    // 2. Check high-end tail-mip block (`[old_bytes - 4096 ..)` == `[new_bytes - 4096 ..)`)
    // for forward-mip layouts where `mip 0` is at offset `0` and tail mips sit at the end.
    if old_mips >= 2
        && new_mips >= 2
        && read(a + old_bytes - END_CHUNK, &mut x[..head_len])
        && read(b + new_bytes - END_CHUNK, &mut y[..head_len])
        && x[..head_len] == y[..head_len]
        && non_uniform(&x[..head_len])
    {
        return true;
    }

    false
}

/// Decides whether `old` is allowed to remain displayed while `new` uploads:
/// - `Kin::Same`: always `true`.
/// - `Kin::Moved` or `Kin::Sized`: allowed ONLY when `b1_same_texture_tail_mip`
///   (`tail_mip_verified == true`) confirms they share the same non-trivial tail-mip
///   bytes (accepting genuine mip-upgrades while rejecting unrelated texture swaps!).
#[inline]
pub fn b1_allow_standin_v2(
    is_same: bool,
    is_sized: bool,
    is_moved: bool,
    tail_mip_verified: bool,
    fix_v2: bool,
) -> bool {
    if is_same {
        return true;
    }
    if is_moved {
        return tail_mip_verified;
    }
    if is_sized {
        return if fix_v2 { tail_mip_verified } else { true };
    }
    false
}

/// Whether a pending `Flip` for view `B` that was superseded by descriptor write `C`
/// (`record_key(handle) == C != B`) can immediately flip to `C`: valid when `B` and `C`
/// view the exact same placed texture and `C`'s `first_mip >= B`'s `first_mip`.
#[inline]
pub fn b1_can_rescue_superseded_flip(
    same_placed_tex: bool,
    uploaded_first_mip: u32,
    current_first_mip: u32,
) -> bool {
    same_placed_tex && current_first_mip >= uploaded_first_mip
}

// ---------------------------------------------------------------------------
// B3 Pure Logic: RemapQueue Compaction, TextureQueue Priority, RAM Trim & Bias
// ---------------------------------------------------------------------------

/// Coalesces `(sequence, (start, end))` remap history entries by merging any
/// touching or overlapping address intervals while preserving the **maximum**
/// sequence number of each merged group, then sorting back into ascending
/// `sequence` order so `partition_point(|(seq, _)| *seq <= cursor)` remains valid
/// for every heap cursor without evicting history!
pub fn b3_compact_remap_history(entries: &mut Vec<(u64, (u64, u64))>) {
    if entries.len() <= 1 {
        return;
    }
    entries.sort_unstable_by_key(|&(_, (start, end))| (start, end));
    let mut merged: Vec<(u64, (u64, u64))> = Vec::with_capacity(entries.len());
    for &(seq, (start, end)) in entries.iter() {
        if let Some((last_seq, (_, last_end))) = merged.last_mut()
            && start <= *last_end
        {
            *last_seq = (*last_seq).max(seq);
            *last_end = (*last_end).max(end);
        } else {
            merged.push((seq, (start, end)));
        }
    }
    merged.sort_unstable_by_key(|&(seq, _)| seq);
    *entries = merged;
}

/// Orders due texture slots under `VICTORY_FIX_MIP_BLUR=1` so speculative
/// `FLAG_CHECKED` rechecks (`checked_pos != no_checked`) NEVER starve unuploaded
/// `fresh` textures or `FLAG_MAPPED` / `FLAG_SOON` mip arrivals.
pub fn b3_order_due<C: Copy>(
    again: Vec<(u32, u64, u32)>,
    mut fresh: Vec<(u32, u64)>,
    checked: &[C],
    no_checked: u32,
    max: usize,
    is_hot: impl Fn(u32) -> bool,
) -> (Vec<(u32, u64)>, Vec<Option<C>>, [u64; 3]) {
    if max == 0 {
        return (Vec::new(), Vec::new(), [0, 0, 0]);
    }

    let mut urgent: Vec<(u32, u64)> = Vec::new();
    let mut recheck: Vec<(u32, u64, u32)> = Vec::new();
    for (index, write, checked_pos) in again {
        if checked_pos == no_checked {
            urgent.push((index, write));
        } else {
            recheck.push((index, write, checked_pos));
        }
    }

    let counts = [urgent.len() as u64, fresh.len() as u64, recheck.len() as u64];
    let cap = (urgent.len() + fresh.len() + recheck.len()).min(max);
    let mut order: Vec<(u32, u64)> = Vec::with_capacity(cap);
    let mut known: Vec<Option<C>> = Vec::with_capacity(cap);

    // 1. Sampled-hot fresh slots first.
    if !fresh.is_empty() {
        let mut hot = Vec::new();
        fresh.retain(|&(index, write)| {
            if is_hot(index) {
                hot.push((index, write));
                false
            } else {
                true
            }
        });
        if !hot.is_empty() {
            hot.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
            for item in hot.into_iter().take(max - order.len()) {
                order.push(item);
                known.push(None);
            }
        }
    }

    // 2. Urgent `again` slots (partial mips `FLAG_MAPPED`, `FLAG_SOON`, unmapped retries).
    if order.len() < max && !urgent.is_empty() {
        let need = max - order.len();
        if urgent.len() > need {
            urgent.select_nth_unstable_by_key(need, |e| std::cmp::Reverse(e.1));
            urgent.truncate(need);
        }
        urgent.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
        for item in urgent {
            order.push(item);
            known.push(None);
        }
    }

    // 3. `fresh` unuploaded & mip-upgrade slots: 2-oldest : 1-newest anti-starvation drain.
    if order.len() < max && !fresh.is_empty() {
        fresh.sort_unstable_by_key(|e| e.1);
        let (mut lo, mut hi) = (0usize, fresh.len());
        while lo < hi && order.len() < max && order.len() < cap {
            for _ in 0..2 {
                if lo < hi && order.len() < max {
                    order.push(fresh[lo]);
                    known.push(None);
                    lo += 1;
                }
            }
            if lo < hi && order.len() < max {
                hi -= 1;
                order.push(fresh[hi]);
                known.push(None);
            }
        }
    }

    // 4. Speculative `FLAG_CHECKED` whole-texture rechecks LAST.
    if order.len() < max && !recheck.is_empty() {
        let need = max - order.len();
        if recheck.len() > need {
            recheck.select_nth_unstable_by_key(need, |e| std::cmp::Reverse(e.1));
            recheck.truncate(need);
        }
        recheck.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
        for (index, write, checked_pos) in recheck {
            order.push((index, write));
            known.push(checked.get(checked_pos as usize).copied());
        }
    }

    debug_assert_eq!(order.len(), known.len());
    (order, known, counts)
}

/// Host RAM pressure hysteresis on `>= 24 GiB` hosts under `VICTORY_FIX_MIP_BLUR=1`.
#[inline]
pub fn b3_next_ram_pressure(
    was: bool,
    physical_bytes: u64,
    commit_bytes: u64,
    shared_tight: bool,
) -> bool {
    if was {
        if physical_bytes < 1024 * MIB || commit_bytes < 4096 * MIB {
            return true;
        }
        if (shared_tight || commit_bytes < 6144 * MIB) && physical_bytes < 2048 * MIB {
            return true;
        }
        false
    } else {
        if physical_bytes <= 512 * MIB || commit_bytes <= 3072 * MIB {
            return true;
        }
        if (shared_tight || commit_bytes < 6144 * MIB) && physical_bytes <= 1408 * MIB {
            return true;
        }
        false
    }
}

/// Computes automatic negative `MipLODBias` (`log2(render_width / output_width)`)
/// when DLSS/upscaling renders below native output resolution AND local VRAM + Shared
/// GPU memory have safe headroom (`vram_has_mip_headroom`, Claude 04:25 B3 directive:
/// never spill 12 GB VRAM into Shared RAM!).
#[inline]
pub fn b3_auto_upscaler_mip_bias(ratio: Option<f32>) -> f32 {
    let Some(r) = ratio.filter(|r| r.is_finite() && *r > 0.0 && *r < 0.99) else {
        return 0.0;
    };
    r.log2().clamp(-1.0, 0.0)
}

/// Checks DXGI local VRAM and shared GPU memory budgets before promoting mip bias:
/// requires at least `1536 MiB` local VRAM headroom below budget and `< 2560 MiB`
/// shared GPU memory usage (and `!residency::shared_pressed()`).
#[cfg(windows)]
pub fn vram_has_mip_headroom() -> bool {
    if crate::residency::shared_pressed() {
        return false;
    }
    let Some([vram_budget, vram_used, _shared_budget, shared_used]) =
        crate::host::host_made().and_then(|h| h.video_memory())
    else {
        return false;
    };
    vram_budget > 0
        && vram_used.saturating_add(1536 * MIB) < vram_budget
        && shared_used < 2560 * MIB
}

#[cfg(not(windows))]
pub fn vram_has_mip_headroom() -> bool {
    false
}

// ---------------------------------------------------------------------------
// B5 Pure Logic: Persistent & Middle-Ring Bindless Mirroring
// ---------------------------------------------------------------------------

#[inline]
pub fn b5_should_defer_copied_slot(
    has_tail_remap: bool,
    index: u32,
    upper_start: u32,
    fix_b5: bool,
) -> bool {
    if !fix_b5 {
        return true;
    }
    if has_tail_remap || index >= upper_start {
        return false;
    }
    true
}

#[inline]
pub fn b5_should_mark_persistent_table_slot(
    n: u32,
    is_past_remap_fitted: bool,
    entry_read: bool,
    fix_active: bool,
) -> bool {
    if is_past_remap_fitted || entry_read {
        return true;
    }
    if fix_active {
        return false;
    }
    n <= 64
}

#[inline]
pub fn b5_needs_persistent_buffer_mirror(
    is_texture: bool,
    entry_read: bool,
    fix_b5: bool,
) -> bool {
    fix_b5 && !is_texture && entry_read
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b1_tail_mip_matches_genuine_rdna2_mip_upgrade_and_rejects_unrelated_or_1mip_rt() {
        let size = 128 * 1024usize;
        let mut old_tex = vec![0u8; size];
        let mut new_tex = vec![0u8; size];
        // Populate realistic non-uniform packed tail mips at offset `0..4096` (Xbox RDNA2 layout).
        for i in 0..4096 {
            let b = ((i * 37 + 13) & 0xFF) as u8;
            old_tex[i] = b;
            new_tex[i] = b;
        }
        // `new_tex` has newly streamed `mip 0` at `size - 4096..size`, whereas `old_tex` is unmapped there!
        for i in (size - 4096)..size {
            new_tex[i] = ((i * 91 + 7) & 0xFF) as u8;
        }
        let read_upgrade = |addr: u64, out: &mut [u8]| -> bool {
            let (which, off) = (addr >> 32, (addr & 0xffff_ffff) as usize);
            if which == 1 {
                // Simulate unmapped `mip 0` past first 64 KiB on `old_tex`!
                if off + out.len() > 65_536 {
                    return false;
                }
                out.copy_from_slice(&old_tex[off..off + out.len()]);
                true
            } else {
                out.copy_from_slice(&new_tex[off..off + out.len()]);
                true
            }
        };
        // 1. Genuine mip0 upgrade with unmapped old mip0 -> ACCEPTED (keeps old SRV, 0 grey flash)!
        let verified = b1_same_texture_tail_mip(
            1 << 32,
            size as u64,
            8,
            2 << 32,
            size as u64,
            8,
            read_upgrade,
        );
        assert!(verified);
        assert!(b1_allow_standin_v2(false, false, true, verified, true));

        // 2. Unrelated texture reusing slot (different tail mips at `0..4096`) -> REJECTED (shown neutral)!
        new_tex[16] ^= 0xFF;
        let read_unrelated = |addr: u64, out: &mut [u8]| -> bool {
            let (which, off) = (addr >> 32, (addr & 0xffff_ffff) as usize);
            let src = if which == 1 { &old_tex } else { &new_tex };
            out.copy_from_slice(&src[off..off + out.len()]);
            true
        };
        let verified_unrelated = b1_same_texture_tail_mip(
            1 << 32,
            size as u64,
            8,
            2 << 32,
            size as u64,
            8,
            read_unrelated,
        );
        assert!(!verified_unrelated);
        assert!(!b1_allow_standin_v2(false, false, true, verified_unrelated, true));
        assert!(!b1_allow_standin_v2(false, true, false, verified_unrelated, true));

        // 3. 1-mip `960x540` render target (`mips = 1`) -> REJECTED even if bytes match!
        new_tex[16] ^= 0xFF;
        assert!(!b1_same_texture_tail_mip(
            1 << 32,
            size as u64,
            1,
            2 << 32,
            size as u64,
            1,
            |addr: u64, out: &mut [u8]| -> bool {
                let (which, off) = (addr >> 32, (addr & 0xffff_ffff) as usize);
                let src = if which == 1 { &old_tex } else { &new_tex };
                out.copy_from_slice(&src[off..off + out.len()]);
                true
            },
        ));
    }

    #[test]
    fn b1_superseded_flip_rescue_checks_mip_coverage() {
        assert!(b1_can_rescue_superseded_flip(true, 0, 0));
        assert!(b1_can_rescue_superseded_flip(true, 1, 2));
        assert!(!b1_can_rescue_superseded_flip(true, 2, 0));
        assert!(!b1_can_rescue_superseded_flip(false, 0, 0));
    }

    #[test]
    fn b3_remap_compaction_merges_intervals_and_preserves_cursor_visibility() {
        let mut entries = vec![
            (1, (0x1000, 0x2000)),
            (2, (0x5000, 0x6000)),
            (3, (0x2000, 0x3000)), // touches seq 1 -> merges to (3, (0x1000, 0x3000))
            (4, (0x1800, 0x2800)), // overlaps -> merges to (4, (0x1000, 0x3000))
        ];
        b3_compact_remap_history(&mut entries);
        assert_eq!(entries, vec![(2, (0x5000, 0x6000)), (4, (0x1000, 0x3000))]);
        // A heap at cursor = 2 still sees seq = 4 covering [0x1000, 0x3000).
        let pos = entries.partition_point(|(seq, _)| *seq <= 2);
        assert_eq!(&entries[pos..], &[(4, (0x1000, 0x3000))]);
    }

    #[test]
    fn b3_due_order_serves_urgent_and_fresh_before_speculative_rechecks() {
        const NO: u32 = u32::MAX;
        let checked = vec![100u64, 200u64, 300u64];
        let again = vec![(10, 500, 0), (11, 501, 1), (12, 502, 2), (99, 450, NO)];
        let fresh = vec![(30, 1), (31, 2), (32, 3), (40, 4)];

        let (order, known, counts) =
            b3_order_due(again.clone(), fresh.clone(), &checked, NO, 5, |s| s == 40);
        assert_eq!(counts, [1, 4, 3]);
        assert_eq!(order, vec![(40, 4), (99, 450), (30, 1), (31, 2), (32, 3)]);
        assert!(known.iter().all(Option::is_none));

        let (order_all, known_all, _) = b3_order_due(again, fresh, &checked, NO, 8, |s| s == 40);
        assert_eq!(order_all.len(), 8);
        assert_eq!(known_all[5..], [Some(300), Some(200), Some(100)]);
    }

    #[test]
    fn b3_ram_pressure_and_mip_bias_invariants() {
        assert!(!b3_next_ram_pressure(false, 1235 * MIB, 22_849 * MIB, false));
        assert!(b3_next_ram_pressure(false, 281 * MIB, 22_849 * MIB, false));
        assert!(b3_next_ram_pressure(false, 1235 * MIB, 2900 * MIB, false));
        assert!((b3_auto_upscaler_mip_bias(Some(1113.0 / 1920.0)) - (-0.7866)).abs() < 0.01);
    }

    #[test]
    fn b5_mode_parsing_and_persistent_isolation() {
        assert_eq!(parse_b5_mode(None), B5Mode::Off);
        assert_eq!(parse_b5_mode(Some("0")), B5Mode::Off);
        assert_eq!(parse_b5_mode(Some("1")), B5Mode::FullTailRing);
        assert_eq!(parse_b5_mode(Some("soft")), B5Mode::SoftCpuOnly);

        assert!(!b5_should_defer_copied_slot(true, 1_237_500, 1_236_992, true));
        assert!(!b5_should_mark_persistent_table_slot(32, false, false, true));
        assert!(b5_needs_persistent_buffer_mirror(false, true, true));
    }
}
