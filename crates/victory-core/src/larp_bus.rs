//! Shared configuration & cross-crate callback bus for `W7-PORT` (`VICTORY_LARP_*`).
//!
//! Every `VICTORY_LARP_*` flag defaults to OFF (`0`) so stock / `-next` / `night`
//! behavior is 100% unchanged unless explicitly enabled.

use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::sync::{OnceLock, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

fn parse_bool_str(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "yes"
    )
}

fn env_bool(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| parse_bool_str(&v))
}

fn parse_bool_with_alias(primary: Option<&str>, alias: Option<&str>) -> bool {
    match primary {
        Some(v) => parse_bool_str(v),
        None => alias.is_some_and(parse_bool_str),
    }
}

fn env_bool_with_alias(primary: &str, alias: &str) -> bool {
    let p = std::env::var(primary).ok();
    let a = std::env::var(alias).ok();
    parse_bool_with_alias(p.as_deref(), a.as_deref())
}

fn env_u32(name: &str) -> u32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

/// Group A: full `larp.exe` heap producer hooks (Groups 20, 5, 8, 17, 7, 9, 11).
/// Automatically disabled when S3 (`VICTORY_LS_HEAPFEED=1`) is active so Group 20
/// never double-hooks the 17 heap-event RVAs.
#[inline]
pub fn heap_events_on() -> bool {
    if ls_heapfeed_on() {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LARP_HEAP_EVENTS"))
}

/// Group B: 6-site 256B constant buffer alignment patch (`0x04d9f530`, `0x04eeccd0`,
/// `0x000378dd`, `0x0004c11d`, `0x0248d6ed`, `0x0248d79d`).
#[inline]
pub fn cbv_align_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LARP_CBV_ALIGN"))
}

/// Group C: legacy water & readback copy-back hook flag (`VICTORY_LARP_WATER_COPYBACK` /
/// `VICTORY_WATER_COPYBACK`). Force-disabled (returns `false`) with an error log when
/// S7 `VICTORY_LS_COPYBACK=1` is active.
#[inline]
pub fn water_copyback_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if ls_copyback_on() {
            let _ = check_copyback_legacy_conflicts_once();
            return false;
        }
        env_bool("VICTORY_LARP_WATER_COPYBACK") || env_bool("VICTORY_WATER_COPYBACK")
    })
}

/// Group D: Group 15 NVIDIA Reflex simulation markers (`0x00812620`) + frame token (`0x024844d0`).
#[inline]
pub fn reflex_token_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LARP_REFLEX_TOKEN"))
}

/// Group E-1: disable game-side async compute queue split (`0x019f4f78`: `1 -> 0`).
#[inline]
pub fn no_async_compute_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LARP_NO_ASYNC_COMPUTE"))
}

/// Pure parser for title recording thread count (`VICTORY_REC_THREADS` primary,
/// `VICTORY_LARP_RECORDING_THREADS` legacy fallback). Accepts `5..=8`; anything else yields `0` (OFF).
pub fn parse_recording_threads(primary: Option<&str>, legacy: Option<&str>) -> u32 {
    fn parse_one(s: &str) -> u32 {
        let v = s.trim().parse::<u32>().unwrap_or(0);
        if (5..=8).contains(&v) { v } else { 0 }
    }
    match primary {
        Some(s) if !s.trim().is_empty() => parse_one(s),
        _ => legacy.map(parse_one).unwrap_or(0),
    }
}

/// Pure parser for `VICTORY_LS_SUBRENDER` (real larp Group 19 subrender recording threads).
/// Accepts `5..=8`; unset, `0`, or invalid values yield `0` (OFF).
pub fn parse_ls_subrender(raw: Option<&str>) -> u32 {
    match raw {
        Some(s) => {
            let v = s.trim().parse::<u32>().unwrap_or(0);
            if (5..=8).contains(&v) { v } else { 0 }
        }
        None => 0,
    }
}

/// Pure mutual-exclusion resolver between `VICTORY_LS_SUBRENDER` and legacy
/// `VICTORY_REC_THREADS` / `VICTORY_LARP_RECORDING_THREADS`.
/// Returns `(effective_ls_subrender, effective_legacy_rec_threads, conflicted)`.
pub fn resolve_subrender_flags(
    ls_raw: Option<&str>,
    rec_primary: Option<&str>,
    rec_legacy: Option<&str>,
) -> (u32, u32, bool) {
    let ls = parse_ls_subrender(ls_raw);
    let legacy = parse_recording_threads(rec_primary, rec_legacy);
    if ls >= 5 && legacy >= 5 {
        (ls, 0, true)
    } else if ls >= 5 {
        (ls, 0, false)
    } else {
        (0, legacy, false)
    }
}

fn log_subrender_conflict_once(ls: u32, legacy: u32) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    if ls >= 5 && legacy >= 5 {
        LOGGED.call_once(|| {
            tracing::error!(
                ls_subrender = ls,
                legacy_rec_threads = legacy,
                "VICTORY_LS_SUBRENDER={ls} conflicts with VICTORY_REC_THREADS={legacy}; disabling legacy VICTORY_REC_THREADS"
            );
        });
    }
}

/// S10 (`VICTORY_LS_SUBRENDER=5|6|7|8`, default `0` = OFF): real larp Group 19
/// subrender recording threads. When active (`>= 5`), takes precedence over legacy
/// `VICTORY_REC_THREADS` / `VICTORY_LARP_RECORDING_THREADS` and `VICTORY_W2_SUBRENDER_WORKERS`.
#[inline]
pub fn ls_subrender_workers() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        let raw = std::env::var("VICTORY_LS_SUBRENDER").ok();
        let n = parse_ls_subrender(raw.as_deref());
        if let Some(ref text) = raw {
            let trimmed = text.trim();
            if n == 0 && !trimmed.is_empty() && trimmed != "0" && !trimmed.eq_ignore_ascii_case("off") {
                tracing::warn!(
                    value = trimmed,
                    "VICTORY_LS_SUBRENDER={trimmed} is not 0 or 5..=8; leaving off"
                );
            }
        }
        if n >= 5 {
            let primary = std::env::var("VICTORY_REC_THREADS").ok();
            let legacy = std::env::var("VICTORY_LARP_RECORDING_THREADS").ok();
            let raw_legacy = parse_recording_threads(primary.as_deref(), legacy.as_deref());
            log_subrender_conflict_once(n, raw_legacy);
        }
        n
    })
}

/// Group E-2: legacy Group 19 recording threads (`5..=8`, `0` = off).
/// Primary env var: `VICTORY_REC_THREADS`; fallback: `VICTORY_LARP_RECORDING_THREADS`.
/// Automatically disabled (returns `0`) with an error log if `VICTORY_LS_SUBRENDER >= 5` is also set.
#[inline]
pub fn recording_threads() -> u32 {
    static N: OnceLock<u32> = OnceLock::new();
    *N.get_or_init(|| {
        let ls = ls_subrender_workers();
        let primary = std::env::var("VICTORY_REC_THREADS").ok();
        let legacy = std::env::var("VICTORY_LARP_RECORDING_THREADS").ok();
        let raw_legacy = parse_recording_threads(primary.as_deref(), legacy.as_deref());
        if ls >= 5 {
            log_subrender_conflict_once(ls, raw_legacy);
            return 0;
        }
        if (5..=8).contains(&raw_legacy) {
            let async_compute = if no_async_compute_on() { "off" } else { "on" };
            tracing::info!(
                "VICTORY_REC_THREADS on: title recording threads = {raw_legacy} (Group 19, async_compute={async_compute})"
            );
        }
        raw_legacy
    })
}

/// Group F-1: Group 3 engine stream pager pool budget cap in MiB (`0` = off).
#[inline]
pub fn stream_budget_mb() -> u32 {
    static MB: OnceLock<u32> = OnceLock::new();
    *MB.get_or_init(|| env_u32("VICTORY_LARP_STREAM_BUDGET_MB"))
}

/// Group F-2 (optional only, default `0`): Group 13 texture detail mip shift (`1` or `2`).
#[inline]
pub fn texture_detail_shift() -> u32 {
    static SHIFT: OnceLock<u32> = OnceLock::new();
    *SHIFT.get_or_init(|| env_u32("VICTORY_LARP_TEXTURE_DETAIL").min(2))
}

/// Group G: `VICTORY_LARP_SHADERS` specification (`off` / empty by default).
pub fn shaders_spec() -> &'static str {
    static SPEC: OnceLock<String> = OnceLock::new();
    SPEC.get_or_init(|| std::env::var("VICTORY_LARP_SHADERS").unwrap_or_default())
}

/// Group 11: legacy P1-A staged descriptor tables at title table-fill time (`0x04d9efd0` / `0x04eec8e0`).
/// Default OFF (`false`). Force-disabled (returns `false`) with an `ERROR` log when
/// S8 `VICTORY_LS_STAGE=1` is active so Group 11 is never double-hooked.
#[inline]
pub fn table_fill_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if ls_stage_on() {
            let _ = check_ls_stage_conflicts_once();
            return false;
        }
        env_bool("VICTORY_LARP_TABLE_FILL")
    })
}

// ---------------------------------------------------------------------------
// S8 (`VICTORY_LS_STAGE`, `VICTORY_LS_BYTEVIEWS`, `VICTORY_LS_PERF_FLAGS`)
// ---------------------------------------------------------------------------

/// Pure mutual-exclusion resolution between S8 (`VICTORY_LS_STAGE=1`) and
/// legacy Group 11 (`VICTORY_LARP_TABLE_FILL=1`) / incompatible `TailRemap` /
/// `TailRing` view-remap modes (`VICTORY_REMAP_VIEWS`, `VICTORY_B5_RING_REMAP`,
/// `VICTORY_TAIL_REMAP`, `VICTORY_TAIL_RING`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LsStageConflicts {
    /// Whether `VICTORY_LS_STAGE=1` is active.
    pub ls_stage: bool,
    /// Legacy `VICTORY_LARP_TABLE_FILL=1` collided with `VICTORY_LS_STAGE=1`.
    pub conflict_legacy_table_fill: bool,
    /// `TailRemap` / `VICTORY_REMAP_VIEWS` collided with `VICTORY_LS_STAGE=1`.
    pub conflict_tail_remap: bool,
    /// `TailRing` / `VICTORY_B5_RING_REMAP` / `VICTORY_TAIL_RING` collided with `VICTORY_LS_STAGE=1`.
    pub conflict_tail_ring: bool,
    /// Effective legacy `VICTORY_LARP_TABLE_FILL` permission after mutual exclusion.
    pub allow_legacy_table_fill: bool,
    /// Effective `TailRemap` / `TailRing` permission after mutual exclusion.
    pub allow_tail_remap: bool,
}

/// Pure mutual-exclusion resolver for S8 (`VICTORY_LS_STAGE=1`).
pub fn resolve_ls_stage_conflicts(
    ls_stage: bool,
    legacy_table_fill: bool,
    remap_views: Option<&str>,
    b5_ring_remap: bool,
    tail_remap_env: bool,
    tail_ring_env: bool,
) -> LsStageConflicts {
    let remap_active = remap_views.is_some_and(|v| {
        let s = v.trim();
        !s.is_empty()
            && !matches!(
                s.to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no" | "none"
            )
    });
    let wants_tail_remap = remap_active || tail_remap_env;
    let wants_tail_ring = b5_ring_remap || tail_ring_env;
    if !ls_stage {
        return LsStageConflicts {
            ls_stage: false,
            conflict_legacy_table_fill: false,
            conflict_tail_remap: false,
            conflict_tail_ring: false,
            allow_legacy_table_fill: legacy_table_fill,
            allow_tail_remap: wants_tail_remap || wants_tail_ring,
        };
    }
    LsStageConflicts {
        ls_stage: true,
        conflict_legacy_table_fill: legacy_table_fill,
        conflict_tail_remap: wants_tail_remap,
        conflict_tail_ring: wants_tail_ring,
        allow_legacy_table_fill: false,
        allow_tail_remap: false,
    }
}

/// Checks and logs (once per process) mutual-exclusion conflicts when
/// `VICTORY_LS_STAGE=1` is enabled alongside legacy `VICTORY_LARP_TABLE_FILL=1`
/// or incompatible `TailRemap`/`TailRing` flags.
pub fn check_ls_stage_conflicts_once() -> LsStageConflicts {
    static RESOLVED: OnceLock<LsStageConflicts> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let ls_stage = env_bool("VICTORY_LS_STAGE");
        let legacy_table_fill = env_bool("VICTORY_LARP_TABLE_FILL");
        let remap_views = std::env::var("VICTORY_REMAP_VIEWS").ok();
        let b5_ring_remap = env_bool("VICTORY_B5_RING_REMAP");
        let tail_remap_env = env_bool("VICTORY_TAIL_REMAP");
        let tail_ring_env = env_bool("VICTORY_TAIL_RING");
        let r = resolve_ls_stage_conflicts(
            ls_stage,
            legacy_table_fill,
            remap_views.as_deref(),
            b5_ring_remap,
            tail_remap_env,
            tail_ring_env,
        );
        if r.conflict_legacy_table_fill {
            tracing::error!(
                "VICTORY_LS_STAGE=1 and legacy VICTORY_LARP_TABLE_FILL=1 are mutually exclusive; \
                 force-disabling legacy VICTORY_LARP_TABLE_FILL (never double-hooking 0x04d9efd0/0x04eec8e0)"
            );
        }
        if r.conflict_tail_remap || r.conflict_tail_ring {
            tracing::warn!(
                tail_remap = r.conflict_tail_remap,
                tail_ring = r.conflict_tail_ring,
                "VICTORY_LS_STAGE=1 auto-disables incompatible TailRemap/TailRing \
                 (VICTORY_REMAP_VIEWS/VICTORY_B5_RING_REMAP/VICTORY_TAIL_REMAP/VICTORY_TAIL_RING); \
                 table_lists uses STAGED=262144 + SINGLES=131072 layout"
            );
        }
        r
    })
}

/// S8 (`VICTORY_LS_STAGE=1`, default OFF): real larp v1.2.0 `tablefill.rs` +
/// full `descriptor/stage.rs` (`STAGED=262144`, `SINGLES=131072`) + `table_lists`
/// (`t252`/`t253`) + Group 11 hooks (`0x04d9efd0`/`0x04eec8e0`) + fixed
/// `g_desc_global_tables` (`0x0765_0d90`, `made=0x0765_118c`) pointer-array indirection.
#[inline]
pub fn ls_stage_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let r = check_ls_stage_conflicts_once();
        if r.ls_stage {
            tracing::info!(
                "VICTORY_LS_STAGE on: larp v1.2.0 tablefill + staged descriptors \
                 (STAGED=262144, SINGLES=131072, t252/t253 table_lists, hooks=0x04d9efd0/0x04eec8e0, \
                 persistent=0x07650d90[124] made=0x0765118c)"
            );
        }
        r.ls_stage
    })
}

/// S8 (`VICTORY_LS_BYTEVIEWS=1`, default OFF): larp v1.2.0 `byteviews.rs`
/// (`ID3D12Device15::TryCreateShaderResourceView` + >4 GiB null guard) and
/// `halves.rs` (16-bit float/sint buffer views -> unsigned twin descriptors in `table_lists`).
#[inline]
pub fn ls_byteviews_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_BYTEVIEWS");
        if on {
            tracing::info!(
                "VICTORY_LS_BYTEVIEWS on: ID3D12Device15 byte-offset buffer SRVs (>4 GiB safe) \
                 + 16-bit halves unsigned twin descriptors (halves.rs)"
            );
        }
        on
    })
}

/// S8 (`VICTORY_LS_PERF_FLAGS=1`, default OFF): larp v1.2.0 `perf_flags.rs`
/// 5 non-AMD GPU CPU-overhead opts (`fast_heap_tables`, `opt_copy_batch`,
/// `opt_view_mirror`, `opt_list_reuse`, `opt_release_held`) + `Sent` root-arg
/// dedup + `SPARE_STATES`/list reuse.
#[inline]
pub fn ls_perf_flags_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_PERF_FLAGS");
        if on {
            tracing::info!(
                "VICTORY_LS_PERF_FLAGS on: 5 non-AMD perf opts \
                 (fast_heap_tables, opt_copy_batch, opt_view_mirror, opt_list_reuse, opt_release_held) \
                 + Sent root-arg dedup + SPARE_STATES/IDLE reuse"
            );
        }
        on
    })
}

// ---------------------------------------------------------------------------
// S0 (`VICTORY_LS_*`): Larp-source flags & cross-crate callback bridges
// ---------------------------------------------------------------------------

/// S0.2: defer `desc_view_pool_free` (`0x04fb0580`) by 3 frames + in-flight GPU stamp.
/// Default OFF (`false`).
#[inline]
pub fn ls_slotfree_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LS_SLOTFREE"))
}

/// S0.3: elevate `made::log` periodic host-object allocation counter line from `debug!` to `info!`.
/// Default OFF (`false`; zero behavior change).
#[inline]
pub fn ls_made_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LS_MADE"))
}

// ---------------------------------------------------------------------------
// S1 (`VICTORY_LS_MEM_BASE`, `VICTORY_LS_QUEUES`): Memory Foundation flags
// ---------------------------------------------------------------------------

/// Pure parser for an optional boolean sub-flag that inherits `parent` when unset.
#[inline]
pub fn parse_ls_subflag(val: Option<&str>, parent: bool) -> bool {
    match val {
        Some(v) if !v.trim().is_empty() => parse_bool_str(v),
        _ => parent,
    }
}

/// Pure conflict check between `VICTORY_LS_QUEUES=1` and legacy queue flags
/// (`VICTORY_ASYNC_QUEUE`, `VICTORY_UPLOAD_QUEUE`).
#[inline]
pub fn ls_queues_conflicts_legacy(ls_queues: bool, legacy_async: bool, legacy_upload: bool) -> bool {
    ls_queues && (legacy_async || legacy_upload)
}

/// S1: larp memory foundation (`regions`, 128 MiB placed `heaps`, `staging` arenas,
/// `hostmem`/`cardmem`, `allocators` leases). Default OFF (`false`).
#[inline]
pub fn ls_mem_base_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_MEM_BASE");
        if on {
            tracing::info!(
                "VICTORY_LS_MEM_BASE on: larp memory foundation (regions, 128 MiB placed heaps, staging arenas, hostmem/cardmem, allocator leases)"
            );
        }
        on
    })
}

/// S1: larp second DIRECT queue (`queues.rs`, disabling legacy `VICTORY_ASYNC_QUEUE` /
/// `two_queues.rs` if set). Default OFF (`false`).
#[inline]
pub fn ls_queues_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_QUEUES");
        if on {
            tracing::info!(
                "VICTORY_LS_QUEUES on: larp second DIRECT queue (disabling legacy VICTORY_ASYNC_QUEUE if set)"
            );
        }
        on
    })
}

/// Optional S1 sub-flag (`VICTORY_LS_HEAPS=0|1`): placed 128 MiB buffer heaps (`heaps.rs`).
/// Inherits `VICTORY_LS_MEM_BASE` when unset.
#[inline]
pub fn ls_heaps_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("VICTORY_LS_HEAPS").ok();
        parse_ls_subflag(raw.as_deref(), ls_mem_base_on())
    })
}

/// Optional S1 sub-flag (`VICTORY_LS_ALLOCATORS=0|1`): thread-local command allocator leases (`allocators.rs`).
/// Inherits `VICTORY_LS_MEM_BASE` when unset.
#[inline]
pub fn ls_allocators_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("VICTORY_LS_ALLOCATORS").ok();
        parse_ls_subflag(raw.as_deref(), ls_mem_base_on())
    })
}

// ---------------------------------------------------------------------------
// S12 (`VICTORY_LS_PIPELINES=1`): Larp pipelines pre-creation, blobs cache,
// and `frame_render_phases_create` (`0x01D8_7EF0`) cross-crate callback bridge
// ---------------------------------------------------------------------------

/// S12: enable larp `created-pipelines.bin` pre-creation, per-PSO `blobs/`
/// disk cache (with NVIDIA primed-sampler safety), and non-lasting budgeted wait.
/// Default OFF (`false`).
#[inline]
pub fn ls_pipelines_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LS_PIPELINES"))
}

static LS_PIPELINES_LOGGED: AtomicBool = AtomicBool::new(false);
static LS_PHASES_WAIT_CB: AtomicUsize = AtomicUsize::new(0);
static LS_WATCHDOG_FEED_CB: AtomicUsize = AtomicUsize::new(0);
static LS_WATCHDOG_HEARTBEAT_ADDR: AtomicUsize = AtomicUsize::new(0);

/// Returns `true` exactly once per process so the `VICTORY_LS_PIPELINES on: ...`
/// startup log line is emitted a single time across `victory-loader` and `victory-gpu`.
#[inline]
pub fn take_ls_pipelines_startup_log() -> bool {
    !LS_PIPELINES_LOGGED.swap(true, Ordering::AcqRel)
}

/// Registers the `victory-gpu` callbacks for S12 (`wait_until_all_made` on
/// `frame_render_phases_create` and `feed_watchdog_at` for the title watchdog
/// heartbeat). If `victory-loader` already published the heartbeat address,
/// delivers it immediately via `feed_watchdog_cb`.
pub fn register_ls_pipelines_callbacks(wait_all_cb: fn(), feed_watchdog_cb: fn(usize)) {
    LS_PHASES_WAIT_CB.store(wait_all_cb as usize, Ordering::Release);
    LS_WATCHDOG_FEED_CB.store(feed_watchdog_cb as usize, Ordering::Release);
    let addr = LS_WATCHDOG_HEARTBEAT_ADDR.load(Ordering::Acquire);
    if addr != 0 {
        feed_watchdog_cb(addr);
    }
}

/// Called by `victory-loader` when `VICTORY_LS_PIPELINES=1` and the verified
/// watchdog heartbeat `.data` address (`base + 0x71b6338`) is writable.
pub fn publish_watchdog_heartbeat(addr: usize) {
    LS_WATCHDOG_HEARTBEAT_ADDR.store(addr, Ordering::Release);
    let p = LS_WATCHDOG_FEED_CB.load(Ordering::Acquire);
    if p != 0 && addr != 0 {
        // SAFETY: registered as `fn(usize)` via `register_ls_pipelines_callbacks`.
        let cb: fn(usize) = unsafe { std::mem::transmute(p) };
        cb(addr);
    }
}

/// Invoked from the `frame_render_phases_create` (`0x01D8_7EF0`) detour right
/// after the original function returns so the world waits until pre-created
/// pipelines are ready before entering the world.
#[inline]
pub fn notify_render_phases_created() {
    let p = LS_PHASES_WAIT_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn()` via `register_ls_pipelines_callbacks`.
        let cb: fn() = unsafe { std::mem::transmute(p) };
        cb();
    }
}

#[cfg(test)]
pub(crate) fn clear_ls_pipelines_callbacks() {
    LS_PHASES_WAIT_CB.store(0, Ordering::Release);
    LS_WATCHDOG_FEED_CB.store(0, Ordering::Release);
    LS_WATCHDOG_HEARTBEAT_ADDR.store(0, Ordering::Release);
}

// ---------------------------------------------------------------------------
// S13 (`VICTORY_LS_FIXES`): Larp CHANGELOG stability fixes
// ---------------------------------------------------------------------------

/// S13 umbrella switch: enables larp CHANGELOG stability fixes
/// (`range_allocator 0xBC0380`, `audio_mix_unlock 0x5267747`,
/// `rain_height_range 0x200E050`, XMA `#1970` decoder priority, Series S `ui_pool`).
/// Default OFF (`false`).
#[inline]
pub fn ls_fixes_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LS_FIXES"))
}

/// Optional S13 sub-switch: `VICTORY_LS_RANGE_LOCK=0` disables only the
/// `range_allocator` (`slot_ensure` `0x00BC_0380`) detour while keeping the
/// rest of `VICTORY_LS_FIXES=1` active. Default follows [`ls_fixes_on`].
#[inline]
pub fn ls_range_lock_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        ls_fixes_on() && std::env::var_os("VICTORY_LS_RANGE_LOCK").is_none_or(|v| v != "0")
    })
}

/// Pure parser for the XMA decoder thread priority (`-2..=2`):
/// explicit `VICTORY_LS_XMA_PRIORITY` overrides; otherwise `1` (`ABOVE_NORMAL`)
/// when `VICTORY_LS_FIXES=1` and `0` (`NORMAL`) when off.
#[inline]
pub fn parse_ls_xma_priority(raw: Option<&str>, fixes_on: bool) -> i32 {
    raw.and_then(|v| v.trim().parse::<i32>().ok())
        .map_or(if fixes_on { 1 } else { 0 }, |p| p.clamp(-2, 2))
}

/// Thread priority (`SetThreadPriority` value, `-2..=2`) for the XMA decoder
/// thread (`#1970`). Defaults to `0` (`NORMAL`) unless `VICTORY_LS_FIXES=1`
/// (which defaults to `1` = `THREAD_PRIORITY_ABOVE_NORMAL`) or
/// `VICTORY_LS_XMA_PRIORITY` is explicitly set.
#[inline]
pub fn ls_xma_priority() -> i32 {
    static PRIORITY: OnceLock<i32> = OnceLock::new();
    *PRIORITY.get_or_init(|| {
        let raw = std::env::var("VICTORY_LS_XMA_PRIORITY").ok();
        parse_ls_xma_priority(raw.as_deref(), ls_fixes_on())
    })
}

static LS_FIXES_LOGGED: AtomicBool = AtomicBool::new(false);

/// Returns `true` exactly once per process so the `VICTORY_LS_FIXES on: ...`
/// startup log line is emitted a single time.
#[inline]
pub fn take_ls_fixes_startup_log() -> bool {
    !LS_FIXES_LOGGED.swap(true, Ordering::AcqRel)
}

/// Packed `(set_bit | series_s_bit | native_1440p_bit)` published by `apps/victory/src/run.rs`
/// so `victory-loader::ls_fixes` coordinates `ui_pool_for_resolution` cleanly with `native_1440p`.
static LS_UI_POOL_CTX: AtomicUsize = AtomicUsize::new(0);

/// Publishes the active console profile (`series_s`) and whether `native_1440p`
/// already patched Series X `0x0247_AD4A` on the prepared image.
#[inline]
pub fn set_ls_ui_pool_context(series_s: bool, native_1440p: bool) {
    let bits = 1usize | (usize::from(series_s) << 1) | (usize::from(native_1440p) << 2);
    LS_UI_POOL_CTX.store(bits, Ordering::Release);
}

/// Returns `Some((series_s, native_1440p))` if published by the runner.
#[inline]
pub fn ls_ui_pool_context() -> Option<(bool, bool)> {
    let bits = LS_UI_POOL_CTX.load(Ordering::Acquire);
    (bits & 1 != 0).then_some(((bits & 2) != 0, (bits & 4) != 0))
}

static SLOTFREE_PUSH: AtomicUsize = AtomicUsize::new(0);
static SLOTFREE_PLACED_CB: AtomicUsize = AtomicUsize::new(0);
static SLOTFREE_DEFER_CB: AtomicUsize = AtomicUsize::new(0);
static SLOTFREE_FREEING_CB: AtomicUsize = AtomicUsize::new(0);
static SLOTFREE_FREED_CB: AtomicUsize = AtomicUsize::new(0);
static SLOTFREE_LOGGED: AtomicBool = AtomicBool::new(false);

/// Returns `true` exactly once per process so the `VICTORY_LS_SLOTFREE on: ...`
/// startup log line is emitted a single time across `victory-loader` and `victory-gpu`.
#[inline]
pub fn take_ls_slotfree_startup_log() -> bool {
    !SLOTFREE_LOGGED.swap(true, Ordering::AcqRel)
}

/// Registers the `victory-gpu` callbacks for `desc_view_pool_free` (`0x04fb0580`).
/// If the detour was already placed by `victory-loader`, delivers the trampoline
/// pointer immediately via `placed_cb`.
pub fn register_slotfree_callbacks(
    placed_cb: fn(usize),
    defer_cb: fn(u64),
    freeing_cb: fn(u64),
    freed_cb: fn(u64),
) {
    SLOTFREE_PLACED_CB.store(placed_cb as usize, Ordering::Release);
    SLOTFREE_FREEING_CB.store(freeing_cb as usize, Ordering::Release);
    SLOTFREE_FREED_CB.store(freed_cb as usize, Ordering::Release);
    SLOTFREE_DEFER_CB.store(defer_cb as usize, Ordering::Release);
    let push = SLOTFREE_PUSH.load(Ordering::Acquire);
    if push != 0 {
        placed_cb(push);
    }
}

#[cfg(test)]
pub(crate) fn clear_slotfree_callbacks() {
    SLOTFREE_DEFER_CB.store(0, Ordering::Release);
    SLOTFREE_FREEING_CB.store(0, Ordering::Release);
    SLOTFREE_FREED_CB.store(0, Ordering::Release);
    SLOTFREE_PLACED_CB.store(0, Ordering::Release);
    SLOTFREE_PUSH.store(0, Ordering::Release);
}

/// Called by `victory-loader` once the `desc_view_pool_free` detour is placed
/// with the relocated original trampoline `push`.
pub fn slotfree_placed(push: usize) {
    SLOTFREE_PUSH.store(push, Ordering::Release);
    let p = SLOTFREE_PLACED_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn(usize)` via `register_slotfree_callbacks`.
        let cb: fn(usize) = unsafe { std::mem::transmute(p) };
        cb(push);
    }
}

/// Invoked from the `desc_view_pool_free(slot)` detour on the title thread.
/// Calls `view_slot_freeing(slot)`, `slotfree::defer(slot)`, `view_slot_freed(slot)`.
/// If `victory-gpu` has not registered yet, falls back to calling the original
/// trampoline directly so no slot is ever leaked.
#[inline]
pub fn notify_view_pool_free(slot: u64) {
    let defer_p = SLOTFREE_DEFER_CB.load(Ordering::Acquire);
    if defer_p != 0 {
        let freeing_p = SLOTFREE_FREEING_CB.load(Ordering::Acquire);
        if freeing_p != 0 {
            // SAFETY: registered as `fn(u64)` via `register_slotfree_callbacks`.
            let cb: fn(u64) = unsafe { std::mem::transmute(freeing_p) };
            cb(slot);
        }
        // SAFETY: registered as `fn(u64)` via `register_slotfree_callbacks`.
        let defer_cb: fn(u64) = unsafe { std::mem::transmute(defer_p) };
        defer_cb(slot);
        let freed_p = SLOTFREE_FREED_CB.load(Ordering::Acquire);
        if freed_p != 0 {
            // SAFETY: registered as `fn(u64)` via `register_slotfree_callbacks`.
            let cb: fn(u64) = unsafe { std::mem::transmute(freed_p) };
            cb(slot);
        }
        return;
    }
    let push = SLOTFREE_PUSH.load(Ordering::Acquire);
    if push != 0 {
        // SAFETY: original `desc_view_pool_free(slot)` trampoline stored by `slotfree_placed`.
        let orig: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(push) };
        let _ = orig(slot);
    }
}

// ---------------------------------------------------------------------------
// S2 (`VICTORY_LS_FINALS`, `VICTORY_LS_BUFOBJ`, `VICTORY_LS_WCDEMAND`):
// Final buffers, buffer objects, and write-combined demand commit flags
// ---------------------------------------------------------------------------

/// Pure parser for whether a `VICTORY_FED_WC_NO_BACK` value names legacy `gbuf*` mode.
#[inline]
pub fn is_legacy_fed_wc_no_back_gbuf(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let s = v.trim().to_ascii_lowercase();
        s.starts_with("gbuf")
    })
}

/// Pure mutual-exclusion resolution between S2 flags (`VICTORY_LS_FINALS`,
/// `VICTORY_LS_BUFOBJ`, `VICTORY_LS_WCDEMAND`) and legacy buffer/VEH flags
/// (`VICTORY_LARP_BUFOBJ`, `VICTORY_FED_GBUF_VEH`, `VICTORY_FED_WC_NO_BACK=gbuf*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S2ConflictResolution {
    /// Any S2 flag that owns or tracks WC/coherent buffers is active.
    pub s2_active: bool,
    /// One or more incompatible legacy flags were set alongside S2.
    pub conflicted: bool,
    /// Effective legacy `VICTORY_LARP_BUFOBJ` / `bufobj_on` allowed.
    pub allow_legacy_bufobj: bool,
    /// Effective legacy `VICTORY_FED_WC_NO_BACK=gbuf*` allowed.
    pub allow_legacy_gbuf_no_back: bool,
    /// Effective legacy `VICTORY_FED_GBUF_VEH` allowed.
    pub allow_legacy_gbuf_veh: bool,
}

/// Pure mutual-exclusion resolver for S2 vs legacy gbuf/VEH flags.
pub fn resolve_s2_legacy_conflicts(
    ls_finals: bool,
    ls_bufobj: bool,
    ls_wcdemand: bool,
    legacy_larp_bufobj: bool,
    legacy_fed_gbuf_veh: bool,
    legacy_fed_wc_no_back: Option<&str>,
) -> S2ConflictResolution {
    let s2_active = ls_finals || ls_bufobj || ls_wcdemand;
    let legacy_gbuf_no_back = is_legacy_fed_wc_no_back_gbuf(legacy_fed_wc_no_back);
    let conflicted = s2_active && (legacy_larp_bufobj || legacy_fed_gbuf_veh || legacy_gbuf_no_back);
    S2ConflictResolution {
        s2_active,
        conflicted,
        allow_legacy_bufobj: !s2_active && legacy_larp_bufobj,
        allow_legacy_gbuf_no_back: !s2_active && legacy_gbuf_no_back,
        allow_legacy_gbuf_veh: !s2_active && legacy_fed_gbuf_veh,
    }
}

/// Checks and logs (once per process) if any S2 flag (`VICTORY_LS_FINALS`,
/// `VICTORY_LS_BUFOBJ`, `VICTORY_LS_WCDEMAND`) is enabled alongside incompatible
/// legacy flags (`VICTORY_LARP_BUFOBJ`, `VICTORY_FED_GBUF_VEH`,
/// `VICTORY_FED_WC_NO_BACK=gbuf*`). Returns `true` if S2 is active and legacy
/// gbuf/VEH flags must remain disabled.
pub fn check_s2_legacy_conflicts_once() -> bool {
    static RESULT: OnceLock<bool> = OnceLock::new();
    *RESULT.get_or_init(|| {
        let ls_finals = env_bool("VICTORY_LS_FINALS");
        let ls_bufobj = env_bool("VICTORY_LS_BUFOBJ");
        let ls_wcdemand = env_bool("VICTORY_LS_WCDEMAND");
        let legacy_larp_bufobj = env_bool("VICTORY_LARP_BUFOBJ");
        let legacy_fed_gbuf_veh = env_bool("VICTORY_FED_GBUF_VEH");
        let legacy_wc_raw = std::env::var("VICTORY_FED_WC_NO_BACK").ok();
        let res = resolve_s2_legacy_conflicts(
            ls_finals,
            ls_bufobj,
            ls_wcdemand,
            legacy_larp_bufobj,
            legacy_fed_gbuf_veh,
            legacy_wc_raw.as_deref(),
        );
        if res.conflicted {
            tracing::error!(
                ls_finals,
                ls_bufobj,
                ls_wcdemand,
                legacy_larp_bufobj,
                legacy_fed_gbuf_veh,
                legacy_fed_wc_no_back = legacy_wc_raw.as_deref().unwrap_or(""),
                "VICTORY_LS_FINALS/VICTORY_LS_BUFOBJ/VICTORY_LS_WCDEMAND conflict with legacy VICTORY_LARP_BUFOBJ / VICTORY_FED_GBUF_VEH / VICTORY_FED_WC_NO_BACK=gbuf*: disabling legacy gbuf/VEH flags cleanly"
            );
        }
        res.s2_active
    })
}

/// S2 (`VICTORY_LS_FINALS=1`, default OFF): larp `finals`/`wcheap`/`rootsize`/`fillclose`
/// buffer ownership (no per-call write-watch on final buffers).
#[inline]
pub fn ls_finals_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_FINALS");
        if on {
            let _ = check_s2_legacy_conflicts_once();
            tracing::info!(
                "VICTORY_LS_FINALS on: larp finals/wcheap/rootsize/fillclose buffer ownership (no per-call write-watch on final buffers)"
            );
        }
        on
    })
}

/// S2 (`VICTORY_LS_BUFOBJ=1`, default OFF): larp `bufobj` GPU-owned buffer lifecycle
/// (`rings`/`seen`, disabling legacy `VICTORY_LARP_BUFOBJ` / `VICTORY_FED_GBUF_VEH`).
#[inline]
pub fn ls_bufobj_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_BUFOBJ");
        if on {
            let _ = check_s2_legacy_conflicts_once();
            tracing::info!(
                "VICTORY_LS_BUFOBJ on: larp bufobj GPU-owned buffer lifecycle (rings/seen, disabling legacy LARP_BUFOBJ/FED_GBUF_VEH)"
            );
        }
        on
    })
}

/// S2 (`VICTORY_LS_WCDEMAND=1`, default OFF): larp `wcdemand` decommitted-page demand
/// commit (outside live extheap allocations, zero live-buffer `PAGE_NOACCESS`).
#[inline]
pub fn ls_wcdemand_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_WCDEMAND");
        if on {
            let _ = check_s2_legacy_conflicts_once();
            tracing::info!(
                "VICTORY_LS_WCDEMAND on: larp wcdemand decommitted-page demand commit (outside live extheap allocations, zero live-buffer PAGE_NOACCESS)"
            );
        }
        on
    })
}

/// Whether any S2 flag (`VICTORY_LS_FINALS`, `VICTORY_LS_BUFOBJ`, `VICTORY_LS_WCDEMAND`) is ON.
#[inline]
pub fn ls_s2_any_on() -> bool {
    ls_finals_on() || ls_bufobj_on() || ls_wcdemand_on()
}

/// Whether S2 buffer lifecycle hooks (`wcheap` / `bufobj`) should be active.
#[inline]
pub fn ls_s2_hooks_on() -> bool {
    ls_finals_on() || ls_bufobj_on()
}

// ---------------------------------------------------------------------------
// S4 (`VICTORY_LS_STREAMING`): Streaming Memory (pager, streamed, pieces,
// sparse reserved geometry buffers, dstorage destinations)
// ---------------------------------------------------------------------------

/// Pure mutual-exclusion resolution between S4 (`VICTORY_LS_STREAMING=1`) and
/// legacy `VICTORY_LARP_STREAM_BUDGET_MB` / `VICTORY_LARP_BUFOBJ` hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S4ConflictResolution {
    pub ls_streaming: bool,
    /// Legacy `VICTORY_LARP_STREAM_BUDGET_MB` was also set; its hook on
    /// `xmem_pager_init` (`0x01E6_C110`) must be skipped and the budget
    /// forwarded into `pager::install`.
    pub legacy_budget_forwarded: bool,
    /// Effective pool budget in bytes to hand to `pager::install` (if any).
    pub effective_budget_bytes: Option<u64>,
    /// Whether legacy `larp_hooks` may hook `xmem_pager_init` (`0x01E6_C110`).
    pub allow_legacy_pager_init_hook: bool,
}

/// Pure resolver for S4 (`VICTORY_LS_STREAMING`) + budget env vars.
pub fn resolve_s4_legacy_conflicts(
    ls_streaming: bool,
    ls_budget_mb: u32,
    legacy_budget_mb: u32,
) -> S4ConflictResolution {
    if !ls_streaming {
        return S4ConflictResolution {
            ls_streaming: false,
            legacy_budget_forwarded: false,
            effective_budget_bytes: None,
            allow_legacy_pager_init_hook: legacy_budget_mb > 0,
        };
    }
    let (effective_mb, forwarded) = if ls_budget_mb > 0 {
        (ls_budget_mb, legacy_budget_mb > 0)
    } else if legacy_budget_mb > 0 {
        (legacy_budget_mb, true)
    } else {
        (0, false)
    };
    S4ConflictResolution {
        ls_streaming: true,
        legacy_budget_forwarded: forwarded,
        effective_budget_bytes: (effective_mb > 0).then(|| u64::from(effective_mb) << 20),
        allow_legacy_pager_init_hook: false,
    }
}

/// Logs once if `VICTORY_LS_STREAMING=1` and legacy `VICTORY_LARP_STREAM_BUDGET_MB`
/// are set simultaneously so `larp_hooks` skips its conflicting `xmem_pager_init`
/// detour and S4 forwards the budget cleanly into `pager::install`.
pub fn check_s4_legacy_conflicts_once() -> S4ConflictResolution {
    static RES: OnceLock<S4ConflictResolution> = OnceLock::new();
    *RES.get_or_init(|| {
        let on = env_bool("VICTORY_LS_STREAMING");
        let ls_mb = env_u32("VICTORY_LS_STREAM_BUDGET_MB");
        let legacy_mb = env_u32("VICTORY_LARP_STREAM_BUDGET_MB");
        let res = resolve_s4_legacy_conflicts(on, ls_mb, legacy_mb);
        if res.ls_streaming && res.legacy_budget_forwarded {
            if ls_mb > 0 {
                tracing::warn!(
                    ls_stream_budget_mb = ls_mb,
                    legacy_stream_budget_mb = legacy_mb,
                    "VICTORY_LS_STREAMING=1 with both VICTORY_LS_STREAM_BUDGET_MB={ls_mb} and legacy VICTORY_LARP_STREAM_BUDGET_MB={legacy_mb}; skipping legacy xmem_pager_init hook and using VICTORY_LS_STREAM_BUDGET_MB"
                );
            } else {
                tracing::info!(
                    legacy_stream_budget_mb = legacy_mb,
                    "VICTORY_LS_STREAMING=1 with legacy VICTORY_LARP_STREAM_BUDGET_MB={legacy_mb}; skipping legacy xmem_pager_init hook and forwarding budget to layer pager"
                );
            }
        }
        res
    })
}

/// S4 (`VICTORY_LS_STREAMING=1`, default OFF): larp v1.2.0 streaming memory
/// subsystem (`pager`, `streamed`, `pieces`, `sparse`, `titleviews`,
/// `dstorage::destinations`). Strict no-op when OFF.
#[inline]
pub fn ls_streaming_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| check_s4_legacy_conflicts_once().ls_streaming)
}

/// Optional S4 sub-flag (`VICTORY_LS_PAGER=0|1`, inherits `VICTORY_LS_STREAMING`).
#[inline]
pub fn ls_pager_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("VICTORY_LS_PAGER").ok();
        parse_ls_subflag(raw.as_deref(), ls_streaming_on())
    })
}

/// Optional S4 sub-flag (`VICTORY_LS_STREAMED=0|1`, inherits `VICTORY_LS_STREAMING`).
#[inline]
pub fn ls_streamed_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("VICTORY_LS_STREAMED").ok();
        parse_ls_subflag(raw.as_deref(), ls_streaming_on())
    })
}

/// Optional S4 sub-flag (`VICTORY_LS_PIECES=0|1`, inherits `VICTORY_LS_STREAMING && VICTORY_LS_PAGER`).
#[inline]
pub fn ls_pieces_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let pager = ls_pager_on();
        let raw = std::env::var("VICTORY_LS_PIECES").ok();
        pager && parse_ls_subflag(raw.as_deref(), ls_streaming_on())
    })
}

/// Optional S4 sub-flag (`VICTORY_LS_SPARSE=0|1`, inherits `VICTORY_LS_STREAMING`).
#[inline]
pub fn ls_sparse_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("VICTORY_LS_SPARSE").ok();
        parse_ls_subflag(raw.as_deref(), ls_streaming_on())
    })
}

/// Effective stream pool budget override in bytes for S4 `pager::install`.
#[inline]
pub fn ls_stream_budget_bytes() -> Option<u64> {
    check_s4_legacy_conflicts_once().effective_budget_bytes
}

static LS_STREAMING_LOGGED: AtomicBool = AtomicBool::new(false);

/// Returns `true` exactly once per process so the `VICTORY_LS_STREAMING on: ...`
/// startup summary line is emitted a single time.
#[inline]
pub fn take_ls_streaming_startup_log() -> bool {
    !LS_STREAMING_LOGGED.swap(true, Ordering::AcqRel)
}

// ---------------------------------------------------------------------------
// S3 (`VICTORY_LS_HEAPFEED=1`): Fed graphics heap & 17+1 title announcements
// ---------------------------------------------------------------------------

/// Pure mutual-exclusion resolution between S3 (`VICTORY_LS_HEAPFEED=1`) and
/// legacy P3/graphics-heap/W6 flags (`VICTORY_FED_HEAP`,
/// `VICTORY_LARP_HEAP_EVENTS`, `VICTORY_HEAP_TWIN`, `VICTORY_W6_ENGINE_DIRTY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S3ConflictResolution {
    /// Whether `VICTORY_LS_HEAPFEED=1` is active.
    pub s3_active: bool,
    /// True if any incompatible legacy flag was also requested.
    pub conflicted: bool,
    /// Which legacy flags collided with `VICTORY_LS_HEAPFEED=1`.
    pub conflict_fed_heap: bool,
    pub conflict_larp_heap_events: bool,
    pub conflict_heap_twin: bool,
    pub conflict_w6_engine_dirty: bool,
    /// Effective permissions after conflict resolution.
    pub allow_legacy_fed_heap: bool,
    pub allow_legacy_larp_heap_events: bool,
    pub allow_legacy_heap_twin: bool,
    pub allow_legacy_w6_engine_dirty: bool,
}

/// Pure mutual-exclusion resolver for S3 (`VICTORY_LS_HEAPFEED`) vs legacy
/// P3/heap/W6 flags.
///
/// When `ls_heapfeed` is `true`, EVERY conflicting legacy flag is forced OFF so
/// Group 20 / `fed_heap` / `heap_twin` / `W6` NEVER double-hook or run
/// concurrently with `heapfeed`. When `ls_heapfeed` is `false`, all legacy
/// flags pass through 100% unchanged.
pub fn resolve_s3_legacy_conflicts(
    ls_heapfeed: bool,
    fed_heap_raw: Option<&str>,
    larp_heap_events: bool,
    heap_twin: bool,
    w6_engine_dirty: bool,
) -> S3ConflictResolution {
    let legacy_fed_heap =
        crate::fed_heap::parse_mode(fed_heap_raw) != crate::fed_heap::FedHeapMode::Off;
    let conflict_fed_heap = ls_heapfeed && legacy_fed_heap;
    let conflict_larp_heap_events = ls_heapfeed && larp_heap_events;
    let conflict_heap_twin = ls_heapfeed && heap_twin;
    let conflict_w6_engine_dirty = ls_heapfeed && w6_engine_dirty;
    let conflicted = conflict_fed_heap
        || conflict_larp_heap_events
        || conflict_heap_twin
        || conflict_w6_engine_dirty;
    S3ConflictResolution {
        s3_active: ls_heapfeed,
        conflicted,
        conflict_fed_heap,
        conflict_larp_heap_events,
        conflict_heap_twin,
        conflict_w6_engine_dirty,
        allow_legacy_fed_heap: !ls_heapfeed && legacy_fed_heap,
        allow_legacy_larp_heap_events: !ls_heapfeed && larp_heap_events,
        allow_legacy_heap_twin: !ls_heapfeed && heap_twin,
        allow_legacy_w6_engine_dirty: !ls_heapfeed && w6_engine_dirty,
    }
}

/// Formats the exact names of all legacy flags colliding with `VICTORY_LS_HEAPFEED=1`.
pub fn format_s3_conflicts(res: &S3ConflictResolution, fed_heap_raw: Option<&str>) -> Vec<String> {
    let mut names = Vec::new();
    if res.conflict_fed_heap {
        names.push(format!(
            "VICTORY_FED_HEAP={}",
            fed_heap_raw.unwrap_or("1").trim()
        ));
    }
    if res.conflict_larp_heap_events {
        names.push("VICTORY_LARP_HEAP_EVENTS=1".to_owned());
    }
    if res.conflict_heap_twin {
        names.push("VICTORY_HEAP_TWIN=1".to_owned());
    }
    if res.conflict_w6_engine_dirty {
        names.push("VICTORY_W6_ENGINE_DIRTY=1".to_owned());
    }
    names
}

static LS_HEAPFEED_LOGGED: AtomicBool = AtomicBool::new(false);

/// Returns `true` exactly once per process so the `VICTORY_LS_HEAPFEED on: ...`
/// startup log line is emitted a single time.
#[inline]
pub fn take_ls_heapfeed_startup_log() -> bool {
    !LS_HEAPFEED_LOGGED.swap(true, Ordering::AcqRel)
}

/// Checks and resolves (once per process) mutual exclusion between
/// `VICTORY_LS_HEAPFEED=1` and legacy flags (`VICTORY_FED_HEAP`,
/// `VICTORY_LARP_HEAP_EVENTS`, `VICTORY_HEAP_TWIN`, `VICTORY_W6_ENGINE_DIRTY`).
///
/// When `VICTORY_LS_HEAPFEED=1`:
/// - Calls `victory_core::fed_heap::force_disable()` so legacy `fed_heap`
///   (`mode()`) is forced `Off` even if `VICTORY_FED_HEAP` was set in env.
/// - Emits `tracing::error!` naming every conflicting flag if any were set.
/// - Returns `true` (so `heap_events_on()`, `heap_twin::asked()`, and
///   `w6_engine_dirty()` remain forced OFF).
///
/// When `VICTORY_LS_HEAPFEED=0` (unset): returns `false` and leaves all legacy
/// flags 100% untouched.
pub fn check_s3_legacy_conflicts_once() -> bool {
    static RESULT: OnceLock<bool> = OnceLock::new();
    *RESULT.get_or_init(|| {
        let ls_heapfeed = env_bool("VICTORY_LS_HEAPFEED");
        if !ls_heapfeed {
            return false;
        }
        let fed_heap_raw = std::env::var("VICTORY_FED_HEAP").ok();
        let larp_heap_events = env_bool("VICTORY_LARP_HEAP_EVENTS");
        let heap_twin = env_bool("VICTORY_HEAP_TWIN");
        let w6_engine_dirty = env_bool("VICTORY_W6_ENGINE_DIRTY");
        let res = resolve_s3_legacy_conflicts(
            ls_heapfeed,
            fed_heap_raw.as_deref(),
            larp_heap_events,
            heap_twin,
            w6_engine_dirty,
        );
        // Always force-disable legacy `VICTORY_FED_HEAP` when S3 is active so
        // no downstream caller can accidentally observe a non-Off legacy mode.
        crate::fed_heap::force_disable();
        if res.conflicted {
            let names = format_s3_conflicts(&res, fed_heap_raw.as_deref());
            tracing::error!(
                conflicts = %names.join(", "),
                "VICTORY_LS_HEAPFEED=1 conflicts with legacy flags [{}]; force-disabling all conflicting legacy flags (fed_heap, Group-20 larp_hooks, heap_twin, W6 dirty hooks)",
                names.join(", ")
            );
        }
        true
    })
}

/// S3 (`VICTORY_LS_HEAPFEED=1`, default OFF): larp v1.2.0 `heapfeed` + 17
/// `heap_events` detours + `without_unheld` (`0x0003_1890`) feeding the title's
/// graphics heap as one card buffer over the shared `COPY` queue (zero
/// `GetWriteWatch`, zero `memcpy` on submit thread, zero compare/copy-back).
#[inline]
pub fn ls_heapfeed_on() -> bool {
    check_s3_legacy_conflicts_once()
}
// ---------------------------------------------------------------------------
// S7 (`VICTORY_LS_COPYBACK=1`): Direct GPU->CPU readback buffers & objects
// ---------------------------------------------------------------------------

/// Pure mutual-exclusion resolution between S7 (`VICTORY_LS_COPYBACK=1`) and
/// legacy water/texback/gbuf copyback flags (`VICTORY_WATER_COPYBACK`,
/// `VICTORY_LARP_WATER_COPYBACK`, `VICTORY_W6_WATER_READBACK`,
/// `VICTORY_W2_TEXBACK_CADENCE`, `VICTORY_LARP_BUFOBJ`, `VICTORY_FED_GBUF_VEH`,
/// `VICTORY_FED_WC_NO_BACK=gbuf*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopybackConflictResolution {
    pub ls_copyback: bool,
    pub conflicted: bool,
    pub allow_legacy_water_copyback: bool,
    pub allow_legacy_w6_water_readback: bool,
    pub allow_legacy_w2_texback_cadence: bool,
    pub allow_legacy_gbuf_hooks: bool,
}

/// Pure mutual-exclusion resolver for S7 (`VICTORY_LS_COPYBACK=1`).
pub fn resolve_copyback_legacy_conflicts(
    ls_copyback: bool,
    legacy_water_copyback: bool,
    legacy_larp_water_copyback: bool,
    legacy_w6_water_readback: bool,
    legacy_w2_texback_cadence: u32,
    legacy_larp_bufobj: bool,
    legacy_fed_gbuf_veh: bool,
    legacy_fed_wc_no_back: Option<&str>,
) -> CopybackConflictResolution {
    let any_legacy_water = legacy_water_copyback || legacy_larp_water_copyback;
    let legacy_w2 = legacy_w2_texback_cadence > 0;
    let legacy_gbuf =
        legacy_larp_bufobj || legacy_fed_gbuf_veh || is_legacy_fed_wc_no_back_gbuf(legacy_fed_wc_no_back);
    let conflicted = ls_copyback && (any_legacy_water || legacy_w6_water_readback || legacy_w2 || legacy_gbuf);
    CopybackConflictResolution {
        ls_copyback,
        conflicted,
        allow_legacy_water_copyback: !ls_copyback && any_legacy_water,
        allow_legacy_w6_water_readback: !ls_copyback && legacy_w6_water_readback,
        allow_legacy_w2_texback_cadence: !ls_copyback && legacy_w2,
        allow_legacy_gbuf_hooks: !ls_copyback && legacy_gbuf,
    }
}

/// Checks and logs (once per process) if `VICTORY_LS_COPYBACK=1` is enabled
/// alongside incompatible legacy water-copyback / texback / gbuf flags,
/// force-disabling the legacy paths so S7 has sole clean ownership.
pub fn check_copyback_legacy_conflicts_once() -> bool {
    static RESULT: OnceLock<bool> = OnceLock::new();
    *RESULT.get_or_init(|| {
        let ls_copyback = env_bool("VICTORY_LS_COPYBACK");
        let legacy_water = env_bool("VICTORY_WATER_COPYBACK");
        let legacy_larp_water = env_bool("VICTORY_LARP_WATER_COPYBACK");
        let legacy_w6 = env_bool("VICTORY_W6_WATER_READBACK");
        let legacy_w2 = env_u32("VICTORY_W2_TEXBACK_CADENCE");
        let legacy_larp_bufobj = env_bool("VICTORY_LARP_BUFOBJ");
        let legacy_fed_gbuf_veh = env_bool("VICTORY_FED_GBUF_VEH");
        let legacy_wc_raw = std::env::var("VICTORY_FED_WC_NO_BACK").ok();
        let res = resolve_copyback_legacy_conflicts(
            ls_copyback,
            legacy_water,
            legacy_larp_water,
            legacy_w6,
            legacy_w2,
            legacy_larp_bufobj,
            legacy_fed_gbuf_veh,
            legacy_wc_raw.as_deref(),
        );
        if res.conflicted {
            tracing::error!(
                ls_copyback,
                legacy_water_copyback = legacy_water,
                legacy_larp_water_copyback = legacy_larp_water,
                legacy_w6_water_readback = legacy_w6,
                legacy_w2_texback_cadence = legacy_w2,
                legacy_larp_bufobj,
                legacy_fed_gbuf_veh,
                legacy_fed_wc_no_back = legacy_wc_raw.as_deref().unwrap_or(""),
                "VICTORY_LS_COPYBACK=1 conflicts with legacy water/texback/gbuf copyback flags; force-disabling legacy copyback hooks cleanly"
            );
        }
        res.ls_copyback
    })
}

/// S7 (`VICTORY_LS_COPYBACK=1`, default OFF): direct persistently-mapped GPU->CPU
/// readback buffers for CPU-read textures and range-tracked readback objects
/// (replaces legacy `texback` CPU tiling and readback-ring diffing).
#[inline]
pub fn ls_copyback_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = env_bool("VICTORY_LS_COPYBACK");
        if on {
            let _ = check_copyback_legacy_conflicts_once();
        }
        on
    })
}

/// Whether unified `wcheap` lifecycle hooks (`gbuf_create_resource`,
/// `gbuf_release_parts`, `tex_lock`, `tex_unlock`, `gbuf_ring_fill`) must be
/// active for either S2 (`finals`/`bufobj`) or S7 (`copyback::readbacks`).
#[inline]
pub fn ls_wcheap_hooks_needed() -> bool {
    ls_finals_on() || ls_bufobj_on() || ls_copyback_on()
}

static LS_COPYBACK_LOGGED: AtomicBool = AtomicBool::new(false);

/// Returns `true` exactly once per process so the `VICTORY_LS_COPYBACK on: ...`
/// startup log line is emitted a single time.
#[inline]
pub fn take_ls_copyback_startup_log() -> bool {
    !LS_COPYBACK_LOGGED.swap(true, Ordering::AcqRel)
}

// ---------------------------------------------------------------------------
// Cross-crate Group 11 Table-Fill callback bridge (`victory-loader` -> `victory-gpu`)
// ---------------------------------------------------------------------------

static TABLE_FILL_CB: AtomicUsize = AtomicUsize::new(0);
static TABLE_FILL_CALLS: AtomicU64 = AtomicU64::new(0);
static TABLE_FILL_LOGGED: AtomicBool = AtomicBool::new(false);
static PERSISTENT_TABLES_ADDR: AtomicUsize = AtomicUsize::new(0);
static PERSISTENT_TABLES_LEN: AtomicUsize = AtomicUsize::new(0);
static PERSISTENT_TABLES_MADE: AtomicUsize = AtomicUsize::new(0);
static PERSISTENT_TABLES_LAYOUT_AT: AtomicUsize = AtomicUsize::new(0);
static PERSISTENT_TABLES_TABLE_AT: AtomicUsize = AtomicUsize::new(0);

/// Returns `true` exactly once per process so the `VICTORY_LARP_TABLE_FILL on: ...`
/// startup log line is emitted a single time across `victory-loader` and `victory-gpu`.
#[inline]
pub fn take_table_fill_startup_log() -> bool {
    !TABLE_FILL_LOGGED.swap(true, Ordering::AcqRel)
}

/// Registers the `victory-gpu` callback invoked on the title thread right after
/// `descriptor_table_fill` (`0x04d9efd0`) or `cctx_descriptor_table_fill_impl` (`0x04eec8e0`).
pub fn register_table_fill_callback(cb: fn(u64, u64)) {
    TABLE_FILL_CB.store(cb as usize, Ordering::Release);
}

#[cfg(test)]
pub(crate) fn clear_table_fill_callback() {
    TABLE_FILL_CB.store(0, Ordering::Release);
}

/// Notifies `victory-gpu` that the title filled descriptor table `table_handle`
/// using `layout_ptr`.
#[inline]
pub fn notify_table_fill(table_handle: u64, layout_ptr: u64) {
    TABLE_FILL_CALLS.fetch_add(1, Ordering::Relaxed);
    let p = TABLE_FILL_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn(u64, u64)` via `register_table_fill_callback`.
        let cb: fn(u64, u64) = unsafe { std::mem::transmute(p) };
        cb(table_handle, layout_ptr);
    }
}

#[inline]
pub fn table_fill_hook_calls() -> u64 {
    TABLE_FILL_CALLS.load(Ordering::Relaxed)
}

/// Publishes the verified `.data` persistent table pointer array (`0x07650d90`, len `0x7c`).
pub fn register_persistent_tables(addr: usize, len: usize) {
    PERSISTENT_TABLES_ADDR.store(addr, Ordering::Release);
    PERSISTENT_TABLES_LEN.store(len, Ordering::Release);
}

/// Publishes the full larp v1.2.0 persistent table descriptor metadata:
/// `(array, count, made_flag, layout_at, table_at)`.
/// On RAGE 9 `1.0.2.1`: `array = base + 0x0765_0d90`, `count = 124`,
/// `made = base + 0x0765_118c`, `layout_at = 0x08`, `table_at = 0x10`.
pub fn register_persistent_tables_v2(
    array: usize,
    count: usize,
    made: usize,
    layout_at: usize,
    table_at: usize,
) {
    PERSISTENT_TABLES_MADE.store(made, Ordering::Release);
    PERSISTENT_TABLES_LAYOUT_AT.store(layout_at, Ordering::Release);
    PERSISTENT_TABLES_TABLE_AT.store(table_at, Ordering::Release);
    PERSISTENT_TABLES_ADDR.store(array, Ordering::Release);
    PERSISTENT_TABLES_LEN.store(count, Ordering::Release);
}

#[inline]
pub fn persistent_tables() -> Option<(usize, usize)> {
    let addr = PERSISTENT_TABLES_ADDR.load(Ordering::Acquire);
    let len = PERSISTENT_TABLES_LEN.load(Ordering::Acquire);
    (addr != 0 && len != 0).then_some((addr, len))
}

/// Returns `(array, count, made_flag, layout_at, table_at)` when published via
/// [`register_persistent_tables_v2`].
#[inline]
pub fn persistent_tables_v2() -> Option<(usize, usize, usize, usize, usize)> {
    let array = PERSISTENT_TABLES_ADDR.load(Ordering::Acquire);
    let count = PERSISTENT_TABLES_LEN.load(Ordering::Acquire);
    let made = PERSISTENT_TABLES_MADE.load(Ordering::Acquire);
    let layout_at = PERSISTENT_TABLES_LAYOUT_AT.load(Ordering::Acquire);
    let table_at = PERSISTENT_TABLES_TABLE_AT.load(Ordering::Acquire);
    (array != 0 && count != 0 && made != 0).then_some((array, count, made, layout_at, table_at))
}

// ---------------------------------------------------------------------------
// S5 (`VICTORY_LS_TEXEVENTS`, `VICTORY_LS_TEXHEAP`): Larp v1.2.0 event-driven
// texture registry, mip handles, D3D12MA texture heaps & format casting
// ---------------------------------------------------------------------------

/// Resolution outcome for S5 (`VICTORY_LS_TEXEVENTS`, `VICTORY_LS_TEXHEAP`),
/// legacy P2 (`VICTORY_TEXEVENTS` / `VICTORY_P2_TEXEVENTS`), and the `slotfree`
/// precondition guard for non-zeroed D3D12MA heaps (`VICTORY_LS_TEXHEAP`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S5TexFlagResolution {
    /// Whether `VICTORY_LS_TEXEVENTS=1` is active.
    pub ls_texevents: bool,
    /// Whether D3D12MA `texheap` was requested (explicit `VICTORY_LS_TEXHEAP=1`,
    /// or inherited from `VICTORY_LS_TEXEVENTS=1` when `VICTORY_LS_TEXHEAP` is unset).
    pub ls_texheap_requested: bool,
    /// Whether D3D12MA `texheap` is actually allowed to activate (`ls_texheap_requested`
    /// AND `VICTORY_LS_SLOTFREE=1`).
    pub ls_texheap_effective: bool,
    /// True when `VICTORY_LS_TEXHEAP` was requested without `VICTORY_LS_SLOTFREE=1`.
    pub slotfree_precondition_missing: bool,
    /// True when `VICTORY_LS_TEXEVENTS=1` collided with legacy
    /// `VICTORY_TEXEVENTS=1` or `VICTORY_P2_TEXEVENTS=1`.
    pub conflicted_legacy_texevents: bool,
    /// Whether legacy P2 (`VICTORY_TEXEVENTS` / `VICTORY_P2_TEXEVENTS`) is allowed.
    pub allow_legacy_texevents: bool,
}

/// Pure resolver for S5 (`VICTORY_LS_TEXEVENTS`, `VICTORY_LS_TEXHEAP`) vs
/// legacy P2 (`VICTORY_TEXEVENTS` / `VICTORY_P2_TEXEVENTS`) and S0 (`VICTORY_LS_SLOTFREE`).
pub fn resolve_s5_tex_flags(
    ls_texevents: bool,
    ls_texheap_raw: Option<&str>,
    ls_slotfree: bool,
    legacy_primary: Option<&str>,
    legacy_alias: Option<&str>,
) -> S5TexFlagResolution {
    let legacy_requested = match legacy_primary {
        Some(v) => parse_bool_str(v),
        None => legacy_alias.is_some_and(parse_bool_str),
    };
    let ls_texheap_requested = parse_ls_subflag(ls_texheap_raw, ls_texevents);
    let slotfree_precondition_missing = ls_texheap_requested && !ls_slotfree;
    let ls_texheap_effective = ls_texheap_requested && ls_slotfree;
    let conflicted_legacy_texevents = ls_texevents && legacy_requested;
    S5TexFlagResolution {
        ls_texevents,
        ls_texheap_requested,
        ls_texheap_effective,
        slotfree_precondition_missing,
        conflicted_legacy_texevents,
        allow_legacy_texevents: !ls_texevents && legacy_requested,
    }
}

/// Resolves and logs (once) any conflict between `VICTORY_LS_TEXEVENTS=1` and
/// legacy `VICTORY_TEXEVENTS`/`VICTORY_P2_TEXEVENTS`, and enforces the
/// `VICTORY_LS_SLOTFREE=1` precondition for non-zeroed D3D12MA heaps (`VICTORY_LS_TEXHEAP`).
pub fn check_s5_tex_flags_once() -> S5TexFlagResolution {
    static RESOLVED: OnceLock<S5TexFlagResolution> = OnceLock::new();
    *RESOLVED.get_or_init(|| {
        let ls_texevents = env_bool("VICTORY_LS_TEXEVENTS");
        let ls_texheap_raw = std::env::var("VICTORY_LS_TEXHEAP").ok();
        let ls_slotfree = ls_slotfree_on();
        let legacy_primary = std::env::var("VICTORY_TEXEVENTS").ok();
        let legacy_alias = std::env::var("VICTORY_P2_TEXEVENTS").ok();
        let res = resolve_s5_tex_flags(
            ls_texevents,
            ls_texheap_raw.as_deref(),
            ls_slotfree,
            legacy_primary.as_deref(),
            legacy_alias.as_deref(),
        );
        if res.conflicted_legacy_texevents {
            tracing::error!(
                ls_texevents = res.ls_texevents,
                legacy_primary = legacy_primary.as_deref().unwrap_or("<unset>"),
                legacy_alias = legacy_alias.as_deref().unwrap_or("<unset>"),
                "VICTORY_LS_TEXEVENTS=1 conflicts with legacy VICTORY_TEXEVENTS / VICTORY_P2_TEXEVENTS; force-disabling legacy P2 texevents cleanly (zero double-hooking on tex_lock/tex_unlock)"
            );
        }
        if res.slotfree_precondition_missing {
            tracing::error!(
                ls_texevents = res.ls_texevents,
                ls_texheap_raw = ls_texheap_raw.as_deref().unwrap_or("<inherited>"),
                ls_slotfree,
                "VICTORY_LS_TEXHEAP requested without VICTORY_LS_SLOTFREE=1: D3D12MA allocates non-zeroed heaps and requires slotfree to prevent stale views from aliasing recycled memory; keeping texheap gated OFF (enable VICTORY_LS_SLOTFREE=1 to activate D3D12MA heaps)"
            );
        }
        res
    })
}

/// S5 (`VICTORY_LS_TEXEVENTS=1`, default OFF): full larp v1.2.0 event-driven
/// texture registry, mip streaming handles, Bink writeback & format casting.
#[inline]
pub fn ls_texevents_on() -> bool {
    check_s5_tex_flags_once().ls_texevents
}

/// S5 (`VICTORY_LS_TEXHEAP=1`, default OFF; inherits `VICTORY_LS_TEXEVENTS`
/// when unset unless `VICTORY_LS_TEXHEAP=0`): D3D12MA 64 MiB + 4 KiB placed
/// texture heaps. Requires `VICTORY_LS_SLOTFREE=1` (non-zeroed heap safety).
#[inline]
pub fn ls_texheap_on() -> bool {
    check_s5_tex_flags_once().ls_texheap_effective
}

/// Optional S5 cap (`VICTORY_LS_KEPT_MIPS_MB=<n>`): explicit ceiling in MiB
/// for `mips::Store` kept textures (port of `LARP_KEPT_MIPS_MB`).
#[inline]
pub fn ls_kept_mips_mb() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("VICTORY_LS_KEPT_MIPS_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
    })
}

/// Optional S5 diagnostics check (`VICTORY_LS_KEPT_CHECK=1`, default OFF):
/// compares BLAKE3 hashes on `mips::Store` hits (port of `LARP_KEPT_CHECK`).
#[inline]
pub fn ls_kept_check_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LS_KEPT_CHECK"))
}

static LS_TEXEVENTS_LOGGED: AtomicBool = AtomicBool::new(false);
static LS_TEXHEAP_LOGGED: AtomicBool = AtomicBool::new(false);

/// Returns `true` exactly once per process so the `VICTORY_LS_TEXEVENTS on: ...`
/// startup line is logged once.
#[inline]
pub fn take_ls_texevents_startup_log() -> bool {
    !LS_TEXEVENTS_LOGGED.swap(true, Ordering::AcqRel)
}

/// Returns `true` exactly once per process so the `VICTORY_LS_TEXHEAP on: ...`
/// startup line is logged once.
#[inline]
pub fn take_ls_texheap_startup_log() -> bool {
    !LS_TEXHEAP_LOGGED.swap(true, Ordering::AcqRel)
}

// ---------------------------------------------------------------------------
// P2: Event-driven texture uploads (`VICTORY_TEXEVENTS=1`, alias `VICTORY_P2_TEXEVENTS=1`)
// ---------------------------------------------------------------------------

/// Primary opt-in switch for event-driven texture uploads (`VICTORY_TEXEVENTS=1`, default OFF).
/// Also accepts `VICTORY_P2_TEXEVENTS=1` when `VICTORY_TEXEVENTS` is unset.
/// Force-disabled when S5 `VICTORY_LS_TEXEVENTS=1` is active (zero double-hooking on `tex_lock`/`tex_unlock`).
#[inline]
pub fn texevents_on() -> bool {
    check_s5_tex_flags_once().allow_legacy_texevents
}

/// Alias for [`texevents_on`].
#[inline]
pub fn p2_texevents_on() -> bool {
    texevents_on()
}

/// Optional sub-flag (`VICTORY_TEXEVENTS_TAKEOVER=1`, alias `VICTORY_P2_TEXEVENTS_TAKEOVER=1`,
/// default OFF): when enabled, the first CPU write-lock of a `HOST_WRITTEN` texture transfers
/// ownership to CPU lock-writes instead of leaving it out by design.
#[inline]
pub fn texevents_takeover_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env_bool_with_alias("VICTORY_TEXEVENTS_TAKEOVER", "VICTORY_P2_TEXEVENTS_TAKEOVER")
    })
}

/// Lock mode values carried in `LockInfo+0x3c` and TLS `TEX_UNLOCK_MODE`.
pub const TEX_LOCK_MODE_RAW: u8 = 0;
pub const TEX_LOCK_MODE_READ: u8 = 1;
pub const TEX_LOCK_MODE_WRITE: u8 = 2;

thread_local! {
    /// Set around `orig_tex_unlock` on the calling thread:
    /// `0` = outside `tex_unlock` (raw `ID3D12Resource::Unmap`), `1` = READ lock, `2` = WRITE lock.
    static TEX_UNLOCK_MODE: Cell<u8> = const { Cell::new(TEX_LOCK_MODE_RAW) };
}

/// RAII guard restoring the thread-local [`TEX_UNLOCK_MODE`] slot on drop (safe across nesting
/// and unwinds).
pub struct TexUnlockModeGuard {
    prev: u8,
}

impl Drop for TexUnlockModeGuard {
    #[inline]
    fn drop(&mut self) {
        TEX_UNLOCK_MODE.with(|slot| slot.set(self.prev));
    }
}

/// Enters a `tex_unlock` lock-mode scope on the current thread until the returned guard drops.
#[inline]
pub fn enter_tex_unlock_mode(mode: u8) -> TexUnlockModeGuard {
    let prev = TEX_UNLOCK_MODE.with(|slot| slot.replace(mode));
    TexUnlockModeGuard { prev }
}

/// Returns the active `tex_unlock` lock mode on the current thread (`0` raw, `1` read, `2` write).
#[inline]
pub fn current_tex_unlock_mode() -> u8 {
    TEX_UNLOCK_MODE.with(Cell::get)
}

/// Decoded `LockInfo` + `Gbuf` payload forwarded from `victory-loader` (`tex_lock`/`tex_unlock`)
/// to `victory-gpu::texevents`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TexLockEvent {
    pub resource: usize,       // LockInfo+0x10 (ID3D12Resource* / victory Resource*, 0 if non-Map)
    pub locked_ptr: usize,     // LockInfo+0x00
    pub locked_len: u32,       // LockInfo+0x18
    pub row_pitch: u32,        // LockInfo+0x08
    pub slice_pitch: u32,      // LockInfo+0x0c
    pub range_begin: u64,      // LockInfo+0x20
    pub range_end: u64,        // LockInfo+0x28
    pub gbuf: usize,           // LockInfo+0x30
    pub gbuf_va: usize,        // *(gbuf+0x18) when gbuf is valid, else 0
    pub subresource: u32,      // LockInfo+0x38
    pub lock_mode: u8,         // LockInfo+0x3c (1=READ, 2=WRITE)
    pub is_texture_lock: bool, // (gbuf.flags_10 & 0x1F80) == 0x0980
}

static TEX_LOCK_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static TEX_UNLOCK_HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static TEX_LOCK_DONE_CB: AtomicUsize = AtomicUsize::new(0);
static TEX_UNLOCK_PRE_CB: AtomicUsize = AtomicUsize::new(0);
static TEX_LOCK_CALLS: AtomicU64 = AtomicU64::new(0);
static TEX_UNLOCK_CALLS: AtomicU64 = AtomicU64::new(0);
static TEX_UNLOCK_WITH_MAP: AtomicU64 = AtomicU64::new(0);
static TEX_UNLOCK_NO_MAP: AtomicU64 = AtomicU64::new(0);

pub fn set_tex_hooks_active(tex_lock: bool, tex_unlock: bool) {
    TEX_LOCK_HOOK_ACTIVE.store(tex_lock, Ordering::Release);
    TEX_UNLOCK_HOOK_ACTIVE.store(tex_unlock, Ordering::Release);
}

#[inline]
pub fn tex_lock_hook_active() -> bool {
    TEX_LOCK_HOOK_ACTIVE.load(Ordering::Acquire)
}

#[inline]
pub fn tex_unlock_hook_active() -> bool {
    TEX_UNLOCK_HOOK_ACTIVE.load(Ordering::Acquire)
}

pub fn register_tex_event_callbacks(
    on_tex_lock_done: fn(&TexLockEvent),
    on_tex_unlock_pre: fn(&TexLockEvent),
) {
    TEX_LOCK_DONE_CB.store(on_tex_lock_done as usize, Ordering::Release);
    TEX_UNLOCK_PRE_CB.store(on_tex_unlock_pre as usize, Ordering::Release);
}

#[inline]
pub fn note_tex_lock_call() {
    TEX_LOCK_CALLS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub fn note_tex_unlock_call(has_map_resource: bool) {
    TEX_UNLOCK_CALLS.fetch_add(1, Ordering::Relaxed);
    if has_map_resource {
        TEX_UNLOCK_WITH_MAP.fetch_add(1, Ordering::Relaxed);
    } else {
        TEX_UNLOCK_NO_MAP.fetch_add(1, Ordering::Relaxed);
    }
}

/// Returns `(tex_lock_calls, tex_unlock_calls, tex_unlock_with_map, tex_unlock_no_map)`.
#[inline]
pub fn tex_hook_counts() -> (u64, u64, u64, u64) {
    (
        TEX_LOCK_CALLS.load(Ordering::Relaxed),
        TEX_UNLOCK_CALLS.load(Ordering::Relaxed),
        TEX_UNLOCK_WITH_MAP.load(Ordering::Relaxed),
        TEX_UNLOCK_NO_MAP.load(Ordering::Relaxed),
    )
}

#[inline]
pub fn notify_tex_lock_done(ev: &TexLockEvent) {
    let p = TEX_LOCK_DONE_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn(&TexLockEvent)` via `register_tex_event_callbacks`.
        let cb: fn(&TexLockEvent) = unsafe { std::mem::transmute(p) };
        cb(ev);
    }
}

#[inline]
pub fn notify_tex_unlock_pre(ev: &TexLockEvent) {
    let p = TEX_UNLOCK_PRE_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn(&TexLockEvent)` via `register_tex_event_callbacks`.
        let cb: fn(&TexLockEvent) = unsafe { std::mem::transmute(p) };
        cb(ev);
    }
}

// ---------------------------------------------------------------------------
// Cross-crate Reflex hook callback bridge (`victory-loader` -> `victory-gpu`)
// ---------------------------------------------------------------------------

static REFLEX_SIM_START_CB: AtomicUsize = AtomicUsize::new(0);
static REFLEX_SIM_END_CB: AtomicUsize = AtomicUsize::new(0);
static REFLEX_POST_TOKEN_CB: AtomicUsize = AtomicUsize::new(0);
static REFLEX_SIM_CALLS: AtomicU64 = AtomicU64::new(0);
static REFLEX_POST_TOKEN_CALLS: AtomicU64 = AtomicU64::new(0);

pub fn register_reflex_callbacks(
    on_sim_start: fn(),
    on_sim_end: fn(),
    on_post_token: fn(u64),
) {
    REFLEX_SIM_START_CB.store(on_sim_start as usize, Ordering::Release);
    REFLEX_SIM_END_CB.store(on_sim_end as usize, Ordering::Release);
    REFLEX_POST_TOKEN_CB.store(on_post_token as usize, Ordering::Release);
}

#[inline]
pub fn notify_reflex_sim_start() {
    REFLEX_SIM_CALLS.fetch_add(1, Ordering::Relaxed);
    let p = REFLEX_SIM_START_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn()` via `register_reflex_callbacks`.
        let cb: fn() = unsafe { std::mem::transmute(p) };
        cb();
    }
}

#[inline]
pub fn notify_reflex_sim_end() {
    let p = REFLEX_SIM_END_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn()` via `register_reflex_callbacks`.
        let cb: fn() = unsafe { std::mem::transmute(p) };
        cb();
    }
}

#[inline]
pub fn notify_reflex_post_token(arg: u64) {
    REFLEX_POST_TOKEN_CALLS.fetch_add(1, Ordering::Relaxed);
    let p = REFLEX_POST_TOKEN_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn(u64)` via `register_reflex_callbacks`.
        let cb: fn(u64) = unsafe { std::mem::transmute(p) };
        cb(arg);
    }
}

#[inline]
pub fn reflex_hook_counts() -> (u64, u64) {
    (
        REFLEX_SIM_CALLS.load(Ordering::Relaxed),
        REFLEX_POST_TOKEN_CALLS.load(Ordering::Relaxed),
    )
}

// ---------------------------------------------------------------------------
// Cross-crate Water / Readback / Streamed-Buffer callback bridge (Groups 5/8/17/18)
// ---------------------------------------------------------------------------

static WATER_COPYBACK_MARK_CB: AtomicUsize = AtomicUsize::new(0);
static BUF_WRITE_MARK_CB: AtomicUsize = AtomicUsize::new(0);
static BUF_RELEASE_CB: AtomicUsize = AtomicUsize::new(0);
static LARP_STREAM_BUDGET_APPLIED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static IN_SUBMIT_HARVEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// RAII guard marking the current thread as inside pre-submit harvesting (`harvest_before_submit`).
/// While active, producer-direct staging (`on_producer_buf_write`) falls back to `DIRTY_WORDS`
/// so harvest never takes `fed.state.lock()` or hides sending-thread `memcpy` inside `sync_ms.h`.
pub struct SubmitHarvestGuard {
    prev: bool,
}

impl Drop for SubmitHarvestGuard {
    fn drop(&mut self) {
        IN_SUBMIT_HARVEST.with(|c| c.set(self.prev));
    }
}

#[inline]
pub fn enter_submit_harvest() -> SubmitHarvestGuard {
    let prev = IN_SUBMIT_HARVEST.with(|c| c.replace(true));
    SubmitHarvestGuard { prev }
}

#[inline]
pub fn in_submit_harvest() -> bool {
    IN_SUBMIT_HARVEST.with(|c| c.get())
}

pub fn register_gpu_mem_callbacks(
    on_buf_write: fn(usize, usize, u8) -> bool,
    on_buf_release: fn(usize, usize),
    on_water_copyback: fn(usize, usize),
) {
    BUF_WRITE_MARK_CB.store(on_buf_write as usize, Ordering::Release);
    BUF_RELEASE_CB.store(on_buf_release as usize, Ordering::Release);
    WATER_COPYBACK_MARK_CB.store(on_water_copyback as usize, Ordering::Release);
}

/// Announces a CPU write to any GPU-read buffer (`kind` matches `larp.exe` Group 20 / 5 / 8 / 17).
/// If the registered `on_buf_write` callback already handled band subtraction and per-fragment
/// staging / fallback marking (`true`), skips marking `DIRTY_WORDS` here so zero duplicate
/// `memcpy` or double marking occurs.
#[inline]
pub fn notify_buf_write(addr: usize, len: usize, kind: u8) {
    if addr == 0 || len == 0 {
        return;
    }
    let p = BUF_WRITE_MARK_CB.load(Ordering::Acquire);
    let handled = if p != 0 {
        // SAFETY: registered as `fn(usize, usize, u8) -> bool`.
        let cb: fn(usize, usize, u8) -> bool = unsafe { std::mem::transmute(p) };
        cb(addr, len, kind)
    } else {
        false
    };
    if !handled && crate::fed_heap::is_enabled() {
        crate::fed_heap::mark_range_excluding_bands(addr, len);
    }
}

#[inline]
pub fn notify_buf_release(addr: usize, len: usize) {
    if addr == 0 {
        return;
    }
    let p = BUF_RELEASE_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn(usize, usize)`.
        let cb: fn(usize, usize) = unsafe { std::mem::transmute(p) };
        cb(addr, len);
    }
}

#[inline]
pub fn notify_water_copyback(addr: usize, len: usize) {
    if addr == 0 {
        return;
    }
    let p = WATER_COPYBACK_MARK_CB.load(Ordering::Acquire);
    if p != 0 {
        // SAFETY: registered as `fn(usize, usize)`.
        let cb: fn(usize, usize) = unsafe { std::mem::transmute(p) };
        cb(addr, len);
    }
}

pub fn set_stream_budget_applied() {
    LARP_STREAM_BUDGET_APPLIED.store(true, Ordering::Release);
}

pub fn stream_budget_applied() -> bool {
    LARP_STREAM_BUDGET_APPLIED.load(Ordering::Acquire)
}

/// Whether Group-17 `gbuf_create_resource` + Group-5 `gbuf_release` hooks should install
/// (`VICTORY_LARP_BUFOBJ=1`, `VICTORY_FED_WC_NO_BACK=gbuf|gbuf_nowin`, or `VICTORY_LARP_HEAP_EVENTS=1`).
#[inline]
pub fn bufobj_on() -> bool {
    if check_s2_legacy_conflicts_once() || check_copyback_legacy_conflicts_once() {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        env_bool("VICTORY_LARP_BUFOBJ")
            || heap_events_on()
            || std::env::var("VICTORY_FED_WC_NO_BACK").ok().is_some_and(|v| {
                let s = v.trim();
                s.eq_ignore_ascii_case("gbuf") || s.eq_ignore_ascii_case("gbuf_nowin")
            })
    })
}

/// Optional Group-20 ablation: skip installing `xmem_cache_writeback_range` (`0x04e4b670`).
#[inline]
pub fn g20_no_wb() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LARP_G20_NO_WB"))
}

/// Optional Group-20 ablation: skip installing `enqueue_lists`/`enqueue_batch` (`k2` full-chunk emits,
/// letting `GetWriteWatch` on `reg2` upload exact 4 KiB dirty pages instead of full chunks).
#[inline]
pub fn g20_no_enq() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_bool("VICTORY_LARP_G20_NO_ENQ"))
}

// ---------------------------------------------------------------------------
// Group-20 per-kind byte telemetry (`k0..k7`)
// ---------------------------------------------------------------------------

static G20_KIND_BYTES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

#[inline]
pub fn note_g20_emit(kind: u8, len: usize) {
    let idx = (kind as usize).min(7);
    G20_KIND_BYTES[idx].fetch_add(len as u64, Ordering::Relaxed);
}

pub fn take_g20_kind_bytes() -> [u64; 8] {
    let mut out = [0u64; 8];
    for (dst, src) in out.iter_mut().zip(G20_KIND_BYTES.iter()) {
        *dst = src.swap(0, Ordering::Relaxed);
    }
    out
}

// ---------------------------------------------------------------------------
// Group-17 `gbuf_create_resource` registry (`(flags & 0x1F80) == 0x980` readback tracking)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GbufKind {
    Unknown,
    GpuOnly,
    Readback0x980,
}

#[derive(Default)]
struct GbufRegistry {
    /// O(log N) sorted table of ONLY GPU-owned non-CPU-read buffers (`va -> end`).
    /// Typically ~3,900 entries (2.4% of all creates), avoiding O(N) scans over 150k+ readbacks.
    gpu_only: BTreeMap<u64, u64>,
    /// VAs that were ever promoted back to CPU-readback by the VEH demand-copyback handler.
    veh_promoted: HashSet<u64>,
}

static GBUF_REG: OnceLock<RwLock<GbufRegistry>> = OnceLock::new();
static GBUF_EPOCH: AtomicU64 = AtomicU64::new(1);
static STAT_GBUF_REG_GPU: AtomicU64 = AtomicU64::new(0);
static STAT_GBUF_REG_RB: AtomicU64 = AtomicU64::new(0);
static STAT_GBUF_SKIP: AtomicU64 = AtomicU64::new(0);
static STAT_GBUF_KEEP_RB: AtomicU64 = AtomicU64::new(0);
static STAT_GBUF_KEEP_OVL: AtomicU64 = AtomicU64::new(0);
static STAT_GBUF_KEEP_UNK: AtomicU64 = AtomicU64::new(0);

fn gbuf_reg() -> &'static RwLock<GbufRegistry> {
    GBUF_REG.get_or_init(|| RwLock::new(GbufRegistry::default()))
}

pub fn register_gbuf(va: u64, len: u64, is_readback: bool) {
    if va == 0 || len == 0 {
        return;
    }
    let end = va.saturating_add(len);
    if is_readback {
        STAT_GBUF_REG_RB.fetch_add(1, Ordering::Relaxed);
        // Fast read-lock check: only take write lock & bump epoch if an overlapping `gpu_only` entry exists.
        {
            let reg = gbuf_reg().read().unwrap_or_else(|e| e.into_inner());
            let overlaps = reg
                .gpu_only
                .range(..end)
                .next_back()
                .is_some_and(|(_, &g_end)| g_end > va);
            if !overlaps {
                return;
            }
        }
        let mut reg = gbuf_reg().write().unwrap_or_else(|e| e.into_inner());
        let to_drop: Vec<u64> = reg
            .gpu_only
            .range(..end)
            .rev()
            .take_while(|&(_, &g_end)| g_end > va)
            .map(|(&k, _)| k)
            .collect();
        if !to_drop.is_empty() {
            for k in to_drop {
                reg.gpu_only.remove(&k);
            }
            GBUF_EPOCH.fetch_add(1, Ordering::Release);
        }
        return;
    }

    let mut reg = gbuf_reg().write().unwrap_or_else(|e| e.into_inner());
    if reg.veh_promoted.contains(&va) {
        STAT_GBUF_REG_RB.fetch_add(1, Ordering::Relaxed);
        return;
    }
    STAT_GBUF_REG_GPU.fetch_add(1, Ordering::Relaxed);
    reg.gpu_only.insert(va, end);
    GBUF_EPOCH.fetch_add(1, Ordering::Release);
}

pub fn unregister_gbuf(va: u64) {
    if va == 0 {
        return;
    }
    {
        let reg = gbuf_reg().read().unwrap_or_else(|e| e.into_inner());
        if !reg.gpu_only.contains_key(&va) {
            return;
        }
    }
    let mut reg = gbuf_reg().write().unwrap_or_else(|e| e.into_inner());
    if reg.gpu_only.remove(&va).is_some() {
        GBUF_EPOCH.fetch_add(1, Ordering::Release);
    }
}

/// Called by the VEH demand-copyback fault handler on first CPU touch of an armed GPU-only buffer.
/// Removes any containing `gpu_only` entry, remembers its base VA in `veh_promoted`, and bumps
/// `GBUF_EPOCH` so `Shadow::wc_no_back_gbuf_ok` immediately restores normal `copy_back`.
pub fn promote_gbuf_to_readback(fault_va: u64) -> Option<(u64, u64)> {
    let mut reg = gbuf_reg().write().unwrap_or_else(|e| e.into_inner());
    let found = reg
        .gpu_only
        .range(..=fault_va)
        .next_back()
        .and_then(|(&lo, &hi)| (fault_va < hi).then_some((lo, hi)));
    if let Some((lo, hi)) = found {
        reg.gpu_only.remove(&lo);
        reg.veh_promoted.insert(lo);
        GBUF_EPOCH.fetch_add(1, Ordering::Release);
        Some((lo, hi))
    } else {
        None
    }
}

#[inline]
pub fn gbuf_epoch() -> u64 {
    GBUF_EPOCH.load(Ordering::Acquire)
}

/// O(log N) classification of `[start, start + len)` against the active GPU-only buffer table.
pub fn classify_gbuf(start: u64, len: u64) -> GbufKind {
    if len == 0 {
        return GbufKind::Unknown;
    }
    let end = start.saturating_add(len);
    let reg = gbuf_reg().read().unwrap_or_else(|e| e.into_inner());
    if let Some((&_lo, &hi)) = reg.gpu_only.range(..=start).next_back()
        && end <= hi
    {
        return GbufKind::GpuOnly;
    }
    GbufKind::Readback0x980
}

#[inline]
pub fn note_gbuf_skip() {
    STAT_GBUF_SKIP.fetch_add(1, Ordering::Relaxed);
}
#[inline]
pub fn note_gbuf_keep_rb() {
    STAT_GBUF_KEEP_RB.fetch_add(1, Ordering::Relaxed);
}
#[inline]
pub fn note_gbuf_keep_ovl() {
    STAT_GBUF_KEEP_OVL.fetch_add(1, Ordering::Relaxed);
}
#[inline]
pub fn note_gbuf_keep_unk() {
    STAT_GBUF_KEEP_UNK.fetch_add(1, Ordering::Relaxed);
}

pub fn take_gbuf_stats() -> [u64; 6] {
    [
        STAT_GBUF_REG_GPU.load(Ordering::Relaxed),
        STAT_GBUF_REG_RB.load(Ordering::Relaxed),
        STAT_GBUF_SKIP.swap(0, Ordering::Relaxed),
        STAT_GBUF_KEEP_RB.swap(0, Ordering::Relaxed),
        STAT_GBUF_KEEP_OVL.swap(0, Ordering::Relaxed),
        STAT_GBUF_KEEP_UNK.swap(0, Ordering::Relaxed),
    ]
}

// ---------------------------------------------------------------------------
// S16-B: Lock-free audio APU heap byte counter (`victory-hle::modules::audio` -> `victory-gpu::host::panel`)
// ---------------------------------------------------------------------------

static AUDIO_HEAP_BYTES: AtomicU64 = AtomicU64::new(0);

/// Publishes the current total bytes allocated on the emulated Xbox APU audio heap.
#[inline]
pub fn set_audio_heap_bytes(bytes: u64) {
    AUDIO_HEAP_BYTES.store(bytes, Ordering::Relaxed);
}

/// Reads the current total bytes allocated on the emulated Xbox APU audio heap.
#[inline]
pub fn audio_heap_bytes() -> u64 {
    AUDIO_HEAP_BYTES.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gbuf_registry_classifies_gpu_only_readback_and_release() {
        let base = 0x7000_0000_0000u64;
        register_gbuf(base, 0x10000, false);
        assert_eq!(classify_gbuf(base, 0x10000), GbufKind::GpuOnly);
        assert_eq!(classify_gbuf(base + 0x1000, 0x2000), GbufKind::GpuOnly);
        assert_eq!(classify_gbuf(base + 0x20000, 0x1000), GbufKind::Readback0x980);

        // Readback created over GPU-only evicts it.
        register_gbuf(base + 0x4000, 0x1000, true);
        assert_eq!(classify_gbuf(base, 0x10000), GbufKind::Readback0x980);

        // Re-registering as GPU-only works, and VEH promotion permanently demotes it.
        let base2 = 0x7000_1000_0000u64;
        register_gbuf(base2, 0x10000, false);
        assert_eq!(classify_gbuf(base2, 0x10000), GbufKind::GpuOnly);
        assert_eq!(promote_gbuf_to_readback(base2 + 0x2000), Some((base2, base2 + 0x10000)));
        assert_eq!(classify_gbuf(base2, 0x10000), GbufKind::Readback0x980);
        // Subsequent re-create at the VEH-promoted VA stays Readback0x980.
        register_gbuf(base2, 0x10000, false);
        assert_eq!(classify_gbuf(base2, 0x10000), GbufKind::Readback0x980);
    }

    #[test]
    fn texevents_flag_primary_overrides_alias_and_defaults_off() {
        assert!(!parse_bool_with_alias(None, None));
        assert!(parse_bool_with_alias(Some("1"), None));
        assert!(parse_bool_with_alias(Some("true"), Some("0")));
        assert!(!parse_bool_with_alias(Some("0"), Some("1")));
        assert!(parse_bool_with_alias(None, Some("1")));
        assert!(parse_bool_with_alias(None, Some("ON")));
        assert!(!parse_bool_with_alias(None, Some("0")));
    }

    #[test]
    fn tex_unlock_mode_guard_restores_nested_and_on_unwind() {
        assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_RAW);
        {
            let _g1 = enter_tex_unlock_mode(TEX_LOCK_MODE_WRITE);
            assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_WRITE);
            {
                let _g2 = enter_tex_unlock_mode(TEX_LOCK_MODE_READ);
                assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_READ);
            }
            assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_WRITE);
        }
        assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_RAW);

        let panicked = std::panic::catch_unwind(|| {
            let _g = enter_tex_unlock_mode(TEX_LOCK_MODE_READ);
            assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_READ);
            panic!("simulated unwind");
        });
        assert!(panicked.is_err());
        assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_RAW);
    }

    #[test]
    fn tex_event_callbacks_and_hook_status_round_trip() {
        use std::sync::atomic::AtomicU32;
        static SEEN_LOCK_SUB: AtomicU32 = AtomicU32::new(u32::MAX);
        static SEEN_UNLOCK_MODE: AtomicU32 = AtomicU32::new(u32::MAX);

        fn on_lock(ev: &TexLockEvent) {
            SEEN_LOCK_SUB.store(ev.subresource, Ordering::Release);
        }
        fn on_unlock(ev: &TexLockEvent) {
            SEEN_UNLOCK_MODE.store(u32::from(ev.lock_mode), Ordering::Release);
        }

        register_tex_event_callbacks(on_lock, on_unlock);
        let ev = TexLockEvent {
            resource: 0x1234,
            subresource: 7,
            lock_mode: TEX_LOCK_MODE_WRITE,
            is_texture_lock: true,
            ..TexLockEvent::default()
        };
        notify_tex_lock_done(&ev);
        notify_tex_unlock_pre(&ev);
        assert_eq!(SEEN_LOCK_SUB.load(Ordering::Acquire), 7);
        assert_eq!(SEEN_UNLOCK_MODE.load(Ordering::Acquire), u32::from(TEX_LOCK_MODE_WRITE));

        set_tex_hooks_active(true, true);
        assert!(tex_lock_hook_active());
        assert!(tex_unlock_hook_active());
        set_tex_hooks_active(false, false);
        assert!(!tex_lock_hook_active());
        assert!(!tex_unlock_hook_active());
    }

    #[test]
    fn recording_threads_flag_parsing_primary_and_legacy_fallback() {
        assert_eq!(parse_recording_threads(None, None), 0);
        assert_eq!(parse_recording_threads(Some(""), Some("")), 0);
        assert_eq!(parse_recording_threads(Some("   "), None), 0);

        for valid in 5..=8u32 {
            let s = valid.to_string();
            assert_eq!(parse_recording_threads(Some(&s), None), valid);
        }
        assert_eq!(parse_recording_threads(Some("0"), None), 0);
        assert_eq!(parse_recording_threads(Some("4"), None), 0);
        assert_eq!(parse_recording_threads(Some("9"), None), 0);
        assert_eq!(parse_recording_threads(Some("off"), None), 0);

        assert_eq!(parse_recording_threads(None, Some("6")), 6);
        assert_eq!(parse_recording_threads(Some(""), Some("7")), 7);
        assert_eq!(parse_recording_threads(Some("  "), Some("8")), 8);
        assert_eq!(parse_recording_threads(None, Some("4")), 0);

        assert_eq!(parse_recording_threads(Some("6"), Some("8")), 6);
        assert_eq!(parse_recording_threads(Some("0"), Some("8")), 0);
        assert_eq!(parse_recording_threads(Some("off"), Some("7")), 0);
        assert_eq!(parse_recording_threads(Some(" 8 "), Some("5")), 8);
    }

    #[test]
    fn table_fill_defaults_off_and_bridge_dispatches() {
        if std::env::var_os("VICTORY_LARP_TABLE_FILL").is_none() {
            assert!(!table_fill_on());
        }

        static LAST_HANDLE: AtomicU64 = AtomicU64::new(0);
        static LAST_LAYOUT: AtomicU64 = AtomicU64::new(0);
        fn sink(handle: u64, layout: u64) {
            LAST_HANDLE.store(handle, Ordering::Relaxed);
            LAST_LAYOUT.store(layout, Ordering::Relaxed);
        }

        let before = table_fill_hook_calls();
        register_table_fill_callback(sink);
        notify_table_fill(0x1234_5600, 0x7ff0_0000_0040);
        assert_eq!(LAST_HANDLE.load(Ordering::Relaxed), 0x1234_5600);
        assert_eq!(LAST_LAYOUT.load(Ordering::Relaxed), 0x7ff0_0000_0040);
        assert!(table_fill_hook_calls() > before);
        clear_table_fill_callback();

        register_persistent_tables(0x14765_0d90, 0x7c);
        assert_eq!(persistent_tables(), Some((0x14765_0d90, 0x7c)));
        register_persistent_tables(0, 0);
        assert_eq!(persistent_tables(), None);
    }

    #[test]
    fn ls_slotfree_and_made_default_off_and_bridge_dispatches() {
        if std::env::var_os("VICTORY_LS_SLOTFREE").is_none() {
            assert!(!ls_slotfree_on());
        }
        if std::env::var_os("VICTORY_LS_MADE").is_none() {
            assert!(!ls_made_on());
        }

        static SEEN_PUSH: AtomicUsize = AtomicUsize::new(0);
        static SEEN_ORDER: AtomicU64 = AtomicU64::new(0);
        fn on_placed(push: usize) {
            SEEN_PUSH.store(push, Ordering::Relaxed);
        }
        fn on_freeing(slot: u64) {
            assert_eq!(slot, 0x1000_2040);
            SEEN_ORDER.store(1, Ordering::Relaxed);
        }
        fn on_defer(slot: u64) {
            assert_eq!(slot, 0x1000_2040);
            assert_eq!(SEEN_ORDER.load(Ordering::Relaxed), 1);
            SEEN_ORDER.store(2, Ordering::Relaxed);
        }
        fn on_freed(slot: u64) {
            assert_eq!(slot, 0x1000_2040);
            assert_eq!(SEEN_ORDER.load(Ordering::Relaxed), 2);
            SEEN_ORDER.store(3, Ordering::Relaxed);
        }

        clear_slotfree_callbacks();
        // Placed before registration: must be delivered on register_slotfree_callbacks.
        slotfree_placed(0x7ff7_1234_0000);
        register_slotfree_callbacks(on_placed, on_defer, on_freeing, on_freed);
        assert_eq!(SEEN_PUSH.load(Ordering::Relaxed), 0x7ff7_1234_0000);

        notify_view_pool_free(0x1000_2040);
        assert_eq!(SEEN_ORDER.load(Ordering::Relaxed), 3);
        clear_slotfree_callbacks();
    }

    #[test]
    fn ls_subrender_flag_parsing_and_conflict_guard() {
        // Default OFF when unset, 0, off, or out-of-range.
        assert_eq!(parse_ls_subrender(None), 0);
        assert_eq!(parse_ls_subrender(Some("")), 0);
        assert_eq!(parse_ls_subrender(Some("0")), 0);
        assert_eq!(parse_ls_subrender(Some("off")), 0);
        assert_eq!(parse_ls_subrender(Some("4")), 0);
        assert_eq!(parse_ls_subrender(Some("9")), 0);
        for valid in 5..=8u32 {
            assert_eq!(parse_ls_subrender(Some(&valid.to_string())), valid);
        }
        assert_eq!(parse_ls_subrender(Some(" 8 ")), 8);

        // When VICTORY_LS_SUBRENDER is OFF, legacy VICTORY_REC_THREADS still works as fallback.
        assert_eq!(resolve_subrender_flags(None, Some("8"), None), (0, 8, false));
        assert_eq!(resolve_subrender_flags(Some("0"), None, Some("7")), (0, 7, false));

        // When VICTORY_LS_SUBRENDER is ON and legacy is unset, no conflict and legacy stays 0.
        assert_eq!(resolve_subrender_flags(Some("8"), None, None), (8, 0, false));
        assert_eq!(resolve_subrender_flags(Some("5"), Some("0"), None), (5, 0, false));

        // Mutual-exclusion guard: BOTH set -> conflict flagged and legacy forcibly disabled!
        assert_eq!(resolve_subrender_flags(Some("8"), Some("8"), None), (8, 0, true));
        assert_eq!(resolve_subrender_flags(Some("6"), None, Some("7")), (6, 0, true));
        assert_eq!(resolve_subrender_flags(Some("5"), Some("6"), None), (5, 0, true));

        if std::env::var_os("VICTORY_LS_SUBRENDER").is_none() {
            assert_eq!(ls_subrender_workers(), 0);
        }
    }

    #[test]
    fn ls_mem_base_and_queues_default_off_and_conflict_guard() {
        if std::env::var_os("VICTORY_LS_MEM_BASE").is_none() {
            assert!(!ls_mem_base_on());
            if std::env::var_os("VICTORY_LS_HEAPS").is_none() {
                assert!(!ls_heaps_on());
            }
            if std::env::var_os("VICTORY_LS_ALLOCATORS").is_none() {
                assert!(!ls_allocators_on());
            }
        }
        if std::env::var_os("VICTORY_LS_QUEUES").is_none() {
            assert!(!ls_queues_on());
        }

        // Sub-flag inheritance and explicit override.
        assert!(!parse_ls_subflag(None, false));
        assert!(parse_ls_subflag(None, true));
        assert!(parse_ls_subflag(Some("  "), true));
        assert!(!parse_ls_subflag(Some("0"), true));
        assert!(parse_ls_subflag(Some("1"), false));
        assert!(parse_ls_subflag(Some("on"), false));

        // Conflict guard against legacy VICTORY_ASYNC_QUEUE / VICTORY_UPLOAD_QUEUE.
        assert!(!ls_queues_conflicts_legacy(false, true, true));
        assert!(!ls_queues_conflicts_legacy(true, false, false));
        assert!(ls_queues_conflicts_legacy(true, true, false));
        assert!(ls_queues_conflicts_legacy(true, false, true));
        assert!(ls_queues_conflicts_legacy(true, true, true));
    }

    #[test]
    fn ls_pipelines_defaults_off_and_bridge_dispatches() {
        if std::env::var_os("VICTORY_LS_PIPELINES").is_none() {
            assert!(!ls_pipelines_on());
        }

        static WAITED: AtomicU64 = AtomicU64::new(0);
        static SEEN_HEARTBEAT: AtomicUsize = AtomicUsize::new(0);
        fn on_wait() {
            WAITED.fetch_add(1, Ordering::Relaxed);
        }
        fn on_feed(addr: usize) {
            SEEN_HEARTBEAT.store(addr, Ordering::Relaxed);
        }

        clear_ls_pipelines_callbacks();
        // Heartbeat published before GPU registration must be delivered on register.
        publish_watchdog_heartbeat(0x7ff7_071b_6338);
        register_ls_pipelines_callbacks(on_wait, on_feed);
        assert_eq!(SEEN_HEARTBEAT.load(Ordering::Relaxed), 0x7ff7_071b_6338);

        let before = WAITED.load(Ordering::Relaxed);
        notify_render_phases_created();
        assert_eq!(WAITED.load(Ordering::Relaxed), before + 1);
        clear_ls_pipelines_callbacks();
    }

    #[test]
    fn ls_fixes_defaults_off_and_xma_priority_tracks_flag() {
        if std::env::var_os("VICTORY_LS_FIXES").is_none() {
            assert!(!ls_fixes_on());
            assert!(!ls_range_lock_on());
        }
        assert_eq!(parse_ls_xma_priority(None, false), 0);
        assert_eq!(parse_ls_xma_priority(None, true), 1);
        assert_eq!(parse_ls_xma_priority(Some("0"), true), 0);
        assert_eq!(parse_ls_xma_priority(Some("2"), false), 2);
        assert_eq!(parse_ls_xma_priority(Some("99"), true), 2);
        assert_eq!(parse_ls_xma_priority(Some("-5"), true), -2);
        assert_eq!(parse_ls_xma_priority(Some("bogus"), true), 1);
        assert_eq!(parse_ls_xma_priority(Some("bogus"), false), 0);

        set_ls_ui_pool_context(true, false);
        assert_eq!(ls_ui_pool_context(), Some((true, false)));
        set_ls_ui_pool_context(false, true);
        assert_eq!(ls_ui_pool_context(), Some((false, true)));
        LS_UI_POOL_CTX.store(0, Ordering::Release);
        assert_eq!(ls_ui_pool_context(), None);
    }
    #[test]
    fn ls_s2_flags_default_off_and_conflict_guard() {
        if std::env::var_os("VICTORY_LS_FINALS").is_none() {
            assert!(!ls_finals_on());
        }
        if std::env::var_os("VICTORY_LS_BUFOBJ").is_none() {
            assert!(!ls_bufobj_on());
        }
        if std::env::var_os("VICTORY_LS_WCDEMAND").is_none() {
            assert!(!ls_wcdemand_on());
        }

        // Legacy gbuf* parser.
        assert!(!is_legacy_fed_wc_no_back_gbuf(None));
        assert!(!is_legacy_fed_wc_no_back_gbuf(Some("")));
        assert!(!is_legacy_fed_wc_no_back_gbuf(Some("0")));
        assert!(!is_legacy_fed_wc_no_back_gbuf(Some("1")));
        assert!(is_legacy_fed_wc_no_back_gbuf(Some("gbuf")));
        assert!(is_legacy_fed_wc_no_back_gbuf(Some("gbuf_nowin")));
        assert!(is_legacy_fed_wc_no_back_gbuf(Some(" GBUF_NOWIN ")));

        // All S2 OFF: legacy flags preserved without conflict.
        let r = resolve_s2_legacy_conflicts(false, false, false, true, true, Some("gbuf_nowin"));
        assert!(!r.s2_active);
        assert!(!r.conflicted);
        assert!(r.allow_legacy_bufobj);
        assert!(r.allow_legacy_gbuf_no_back);
        assert!(r.allow_legacy_gbuf_veh);

        // S2 ON with no legacy flags: no conflict, legacy disabled.
        let r = resolve_s2_legacy_conflicts(true, true, true, false, false, None);
        assert!(r.s2_active);
        assert!(!r.conflicted);
        assert!(!r.allow_legacy_bufobj);
        assert!(!r.allow_legacy_gbuf_no_back);
        assert!(!r.allow_legacy_gbuf_veh);

        // VICTORY_LS_BUFOBJ=1 + VICTORY_LARP_BUFOBJ=1 -> conflicted & legacy disabled.
        let r = resolve_s2_legacy_conflicts(false, true, false, true, false, None);
        assert!(r.s2_active && r.conflicted);
        assert!(!r.allow_legacy_bufobj && !r.allow_legacy_gbuf_no_back && !r.allow_legacy_gbuf_veh);

        // VICTORY_LS_BUFOBJ=1 + VICTORY_FED_GBUF_VEH=1 -> conflicted & legacy disabled.
        let r = resolve_s2_legacy_conflicts(false, true, false, false, true, None);
        assert!(r.s2_active && r.conflicted);
        assert!(!r.allow_legacy_gbuf_veh);

        // VICTORY_LS_WCDEMAND=1 + VICTORY_FED_WC_NO_BACK=gbuf -> conflicted & legacy disabled.
        let r = resolve_s2_legacy_conflicts(false, false, true, false, false, Some("gbuf"));
        assert!(r.s2_active && r.conflicted);
        assert!(!r.allow_legacy_gbuf_no_back);

        // VICTORY_LS_FINALS=1 + VICTORY_FED_WC_NO_BACK=gbuf_nowin -> conflicted & legacy disabled.
        let r = resolve_s2_legacy_conflicts(true, false, false, false, false, Some("gbuf_nowin"));
        assert!(r.s2_active && r.conflicted);
        assert!(!r.allow_legacy_gbuf_no_back);
    }

    #[test]
    fn ls_heapfeed_defaults_off_and_conflict_guard() {
        if std::env::var_os("VICTORY_LS_HEAPFEED").is_none() {
            assert!(!ls_heapfeed_on());
        }

        // S3 OFF: all legacy P3/W6/heap_twin flags pass through untouched with zero conflict.
        let r = resolve_s3_legacy_conflicts(false, Some("live"), true, true, true);
        assert!(!r.s3_active);
        assert!(!r.conflicted);
        assert!(!r.conflict_fed_heap);
        assert!(!r.conflict_larp_heap_events);
        assert!(!r.conflict_heap_twin);
        assert!(!r.conflict_w6_engine_dirty);
        assert!(r.allow_legacy_fed_heap);
        assert!(r.allow_legacy_larp_heap_events);
        assert!(r.allow_legacy_heap_twin);
        assert!(r.allow_legacy_w6_engine_dirty);
        assert!(format_s3_conflicts(&r, Some("live")).is_empty());

        // S3 ON with no legacy flags: active, no conflict, all legacy disallowed.
        let r = resolve_s3_legacy_conflicts(true, None, false, false, false);
        assert!(r.s3_active);
        assert!(!r.conflicted);
        assert!(!r.allow_legacy_fed_heap);
        assert!(!r.allow_legacy_larp_heap_events);
        assert!(!r.allow_legacy_heap_twin);
        assert!(!r.allow_legacy_w6_engine_dirty);
        assert!(format_s3_conflicts(&r, None).is_empty());

        // S3 ON with VICTORY_FED_HEAP=0 / off: not a conflict.
        let r = resolve_s3_legacy_conflicts(true, Some("0"), false, false, false);
        assert!(r.s3_active && !r.conflicted);

        // S3 ON + each legacy flag individually -> detected and force-disabled.
        let r = resolve_s3_legacy_conflicts(true, Some("live"), false, false, false);
        assert!(r.conflicted && r.conflict_fed_heap && !r.allow_legacy_fed_heap);
        assert_eq!(format_s3_conflicts(&r, Some("live")), vec!["VICTORY_FED_HEAP=live"]);

        let r = resolve_s3_legacy_conflicts(true, None, true, false, false);
        assert!(r.conflicted && r.conflict_larp_heap_events && !r.allow_legacy_larp_heap_events);
        assert_eq!(format_s3_conflicts(&r, None), vec!["VICTORY_LARP_HEAP_EVENTS=1"]);

        let r = resolve_s3_legacy_conflicts(true, None, false, true, false);
        assert!(r.conflicted && r.conflict_heap_twin && !r.allow_legacy_heap_twin);
        assert_eq!(format_s3_conflicts(&r, None), vec!["VICTORY_HEAP_TWIN=1"]);

        let r = resolve_s3_legacy_conflicts(true, None, false, false, true);
        assert!(r.conflicted && r.conflict_w6_engine_dirty && !r.allow_legacy_w6_engine_dirty);
        assert_eq!(format_s3_conflicts(&r, None), vec!["VICTORY_W6_ENGINE_DIRTY=1"]);

        // S3 ON + all 4 legacy flags simultaneously -> all 4 named & force-disabled.
        let r = resolve_s3_legacy_conflicts(true, Some("verify"), true, true, true);
        assert!(r.conflicted);
        assert!(!r.allow_legacy_fed_heap);
        assert!(!r.allow_legacy_larp_heap_events);
        assert!(!r.allow_legacy_heap_twin);
        assert!(!r.allow_legacy_w6_engine_dirty);
        assert_eq!(
            format_s3_conflicts(&r, Some("verify")),
            vec![
                "VICTORY_FED_HEAP=verify",
                "VICTORY_LARP_HEAP_EVENTS=1",
                "VICTORY_HEAP_TWIN=1",
                "VICTORY_W6_ENGINE_DIRTY=1",
            ]
        );
    }

    #[test]
    fn ls_copyback_default_off_and_conflict_guard() {
        if std::env::var_os("VICTORY_LS_COPYBACK").is_none() {
            assert!(!ls_copyback_on());
        }

        // S7 OFF: legacy flags preserved without conflict.
        let r = resolve_copyback_legacy_conflicts(false, true, true, true, 2, true, true, Some("gbuf"));
        assert!(!r.ls_copyback);
        assert!(!r.conflicted);
        assert!(r.allow_legacy_water_copyback);
        assert!(r.allow_legacy_w6_water_readback);
        assert!(r.allow_legacy_w2_texback_cadence);
        assert!(r.allow_legacy_gbuf_hooks);

        // S7 ON with no legacy flags: no conflict, legacy disabled.
        let r = resolve_copyback_legacy_conflicts(true, false, false, false, 0, false, false, None);
        assert!(r.ls_copyback);
        assert!(!r.conflicted);
        assert!(!r.allow_legacy_water_copyback);
        assert!(!r.allow_legacy_w6_water_readback);
        assert!(!r.allow_legacy_w2_texback_cadence);
        assert!(!r.allow_legacy_gbuf_hooks);

        // S7 ON + VICTORY_WATER_COPYBACK=1 -> conflicted, legacy force-disabled.
        let r = resolve_copyback_legacy_conflicts(true, true, false, false, 0, false, false, None);
        assert!(r.ls_copyback && r.conflicted);
        assert!(!r.allow_legacy_water_copyback);

        // S7 ON + VICTORY_LARP_WATER_COPYBACK=1 -> conflicted, legacy force-disabled.
        let r = resolve_copyback_legacy_conflicts(true, false, true, false, 0, false, false, None);
        assert!(r.ls_copyback && r.conflicted);
        assert!(!r.allow_legacy_water_copyback);

        // S7 ON + VICTORY_W6_WATER_READBACK=1 -> conflicted, legacy force-disabled.
        let r = resolve_copyback_legacy_conflicts(true, false, false, true, 0, false, false, None);
        assert!(r.ls_copyback && r.conflicted);
        assert!(!r.allow_legacy_w6_water_readback);

        // S7 ON + VICTORY_W2_TEXBACK_CADENCE=2 -> conflicted, legacy force-disabled.
        let r = resolve_copyback_legacy_conflicts(true, false, false, false, 2, false, false, None);
        assert!(r.ls_copyback && r.conflicted);
        assert!(!r.allow_legacy_w2_texback_cadence);

        // S7 ON + VICTORY_FED_WC_NO_BACK=gbuf -> conflicted, legacy force-disabled.
        let r = resolve_copyback_legacy_conflicts(true, false, false, false, 0, false, false, Some("gbuf"));
        assert!(r.ls_copyback && r.conflicted);
        assert!(!r.allow_legacy_gbuf_hooks);
    }

    #[test]
    fn ls_streaming_default_off_and_budget_conflict_resolution() {
        if std::env::var_os("VICTORY_LS_STREAMING").is_none() {
            assert!(!ls_streaming_on());
            assert!(!ls_pager_on());
            assert!(!ls_streamed_on());
            assert!(!ls_pieces_on());
            assert!(!ls_sparse_on());
            assert_eq!(ls_stream_budget_bytes(), None);
        }

        // S4 OFF: legacy budget hook stays allowed, no S4 budget override.
        let r = resolve_s4_legacy_conflicts(false, 0, 2500);
        assert!(!r.ls_streaming);
        assert!(!r.legacy_budget_forwarded);
        assert_eq!(r.effective_budget_bytes, None);
        assert!(r.allow_legacy_pager_init_hook);

        // S4 ON, no budget env: auto budget (None), legacy pager hook blocked.
        let r = resolve_s4_legacy_conflicts(true, 0, 0);
        assert!(r.ls_streaming);
        assert!(!r.legacy_budget_forwarded);
        assert_eq!(r.effective_budget_bytes, None);
        assert!(!r.allow_legacy_pager_init_hook);

        // S4 ON + legacy VICTORY_LARP_STREAM_BUDGET_MB=2500 -> forwarded cleanly, legacy hook blocked.
        let r = resolve_s4_legacy_conflicts(true, 0, 2500);
        assert!(r.ls_streaming);
        assert!(r.legacy_budget_forwarded);
        assert_eq!(r.effective_budget_bytes, Some(2500u64 << 20));
        assert!(!r.allow_legacy_pager_init_hook);

        // S4 ON + both VICTORY_LS_STREAM_BUDGET_MB=3000 and legacy 2500 -> LS wins, legacy hook blocked.
        let r = resolve_s4_legacy_conflicts(true, 3000, 2500);
        assert!(r.ls_streaming);
        assert!(r.legacy_budget_forwarded);
        assert_eq!(r.effective_budget_bytes, Some(3000u64 << 20));
        assert!(!r.allow_legacy_pager_init_hook);
    }

    #[test]
    fn ls_stage_byteviews_perf_flags_default_off_and_conflict_guards() {
        if std::env::var_os("VICTORY_LS_STAGE").is_none() {
            assert!(!ls_stage_on());
        }
        if std::env::var_os("VICTORY_LS_BYTEVIEWS").is_none() {
            assert!(!ls_byteviews_on());
        }
        if std::env::var_os("VICTORY_LS_PERF_FLAGS").is_none() {
            assert!(!ls_perf_flags_on());
        }

        // S8 OFF: legacy VICTORY_LARP_TABLE_FILL and TailRemap/TailRing stay untouched.
        let r = resolve_ls_stage_conflicts(false, true, Some("1"), true, true, true);
        assert!(!r.ls_stage);
        assert!(!r.conflict_legacy_table_fill);
        assert!(!r.conflict_tail_remap);
        assert!(!r.conflict_tail_ring);
        assert!(r.allow_legacy_table_fill);
        assert!(r.allow_tail_remap);

        // S8 ON with no legacy flags: no conflict, legacy & TailRemap disabled.
        let r = resolve_ls_stage_conflicts(true, false, None, false, false, false);
        assert!(r.ls_stage);
        assert!(!r.conflict_legacy_table_fill);
        assert!(!r.conflict_tail_remap);
        assert!(!r.conflict_tail_ring);
        assert!(!r.allow_legacy_table_fill);
        assert!(!r.allow_tail_remap);

        // S8 ON + legacy VICTORY_LARP_TABLE_FILL=1 -> conflicted, legacy force-disabled.
        let r = resolve_ls_stage_conflicts(true, true, Some("0"), false, false, false);
        assert!(r.ls_stage);
        assert!(r.conflict_legacy_table_fill);
        assert!(!r.conflict_tail_remap);
        assert!(!r.conflict_tail_ring);
        assert!(!r.allow_legacy_table_fill);
        assert!(!r.allow_tail_remap);

        // S8 ON + TailRemap / TailRing -> conflicted, auto-disabled.
        let r = resolve_ls_stage_conflicts(true, false, Some("1"), false, false, false);
        assert!(r.ls_stage && r.conflict_tail_remap && !r.allow_tail_remap);

        let r = resolve_ls_stage_conflicts(true, false, None, true, false, false);
        assert!(r.ls_stage && r.conflict_tail_ring && !r.allow_tail_remap);

        let r = resolve_ls_stage_conflicts(true, true, Some("tail"), false, true, true);
        assert!(r.ls_stage);
        assert!(r.conflict_legacy_table_fill);
        assert!(r.conflict_tail_remap);
        assert!(r.conflict_tail_ring);
        assert!(!r.allow_legacy_table_fill);
        assert!(!r.allow_tail_remap);
    }

    #[test]
    fn ls_stage_persistent_tables_v2_roundtrip() {
        register_persistent_tables_v2(0x1_4765_0d90, 124, 0x1_4765_118c, 8, 0x10);
        assert_eq!(
            persistent_tables_v2(),
            Some((0x1_4765_0d90, 124, 0x1_4765_118c, 8, 0x10))
        );
        assert_eq!(persistent_tables(), Some((0x1_4765_0d90, 124)));
        register_persistent_tables_v2(0, 0, 0, 0, 0);
        assert_eq!(persistent_tables_v2(), None);
        assert_eq!(persistent_tables(), None);
    }

    #[test]
    fn audio_heap_bytes_atomic_roundtrip() {
        let prev = audio_heap_bytes();
        set_audio_heap_bytes(48 << 20);
        assert_eq!(audio_heap_bytes(), 48 << 20);
        set_audio_heap_bytes(0);
        assert_eq!(audio_heap_bytes(), 0);
        set_audio_heap_bytes(prev);
    }

    #[test]
    fn ls_tex_flags_default_off_conflict_and_slotfree_guard() {
        if std::env::var_os("VICTORY_LS_TEXEVENTS").is_none()
            && std::env::var_os("VICTORY_LS_TEXHEAP").is_none()
        {
            assert!(!ls_texevents_on());
            assert!(!ls_texheap_on());
        }

        // 1. Everything unset -> all OFF.
        let r = resolve_s5_tex_flags(false, None, false, None, None);
        assert!(!r.ls_texevents);
        assert!(!r.ls_texheap_requested);
        assert!(!r.ls_texheap_effective);
        assert!(!r.slotfree_precondition_missing);
        assert!(!r.conflicted_legacy_texevents);
        assert!(!r.allow_legacy_texevents);

        // 2. S5 OFF + legacy VICTORY_TEXEVENTS=1 -> legacy allowed 100% unchanged.
        let r = resolve_s5_tex_flags(false, None, false, Some("1"), None);
        assert!(!r.ls_texevents);
        assert!(!r.conflicted_legacy_texevents);
        assert!(r.allow_legacy_texevents);

        // 3. S5 OFF + legacy VICTORY_P2_TEXEVENTS=1 -> legacy allowed 100% unchanged.
        let r = resolve_s5_tex_flags(false, None, false, None, Some("1"));
        assert!(!r.ls_texevents);
        assert!(!r.conflicted_legacy_texevents);
        assert!(r.allow_legacy_texevents);

        // 4. VICTORY_LS_TEXEVENTS=1 + legacy VICTORY_TEXEVENTS=1 -> conflict, legacy force-disabled.
        let r = resolve_s5_tex_flags(true, None, true, Some("1"), None);
        assert!(r.ls_texevents);
        assert!(r.conflicted_legacy_texevents);
        assert!(!r.allow_legacy_texevents);
        assert!(r.ls_texheap_requested);
        assert!(r.ls_texheap_effective);
        assert!(!r.slotfree_precondition_missing);

        // 5. VICTORY_LS_TEXEVENTS=1 + legacy VICTORY_P2_TEXEVENTS=1 -> conflict, legacy force-disabled.
        let r = resolve_s5_tex_flags(true, Some("0"), true, None, Some("1"));
        assert!(r.ls_texevents);
        assert!(r.conflicted_legacy_texevents);
        assert!(!r.allow_legacy_texevents);
        // Explicit VICTORY_LS_TEXHEAP=0 overrides inheritance.
        assert!(!r.ls_texheap_requested);
        assert!(!r.ls_texheap_effective);

        // 6. VICTORY_LS_TEXHEAP=1 without VICTORY_LS_SLOTFREE=1 -> precondition guard gates texheap OFF.
        let r = resolve_s5_tex_flags(false, Some("1"), false, None, None);
        assert!(!r.ls_texevents);
        assert!(r.ls_texheap_requested);
        assert!(!r.ls_texheap_effective);
        assert!(r.slotfree_precondition_missing);

        // 7. VICTORY_LS_TEXEVENTS=1 without VICTORY_LS_SLOTFREE=1 -> texevents ON, inherited texheap gated OFF.
        let r = resolve_s5_tex_flags(true, None, false, None, None);
        assert!(r.ls_texevents);
        assert!(r.ls_texheap_requested);
        assert!(!r.ls_texheap_effective);
        assert!(r.slotfree_precondition_missing);

        // 8. Standalone VICTORY_LS_TEXHEAP=1 with VICTORY_LS_SLOTFREE=1 -> texheap ON.
        let r = resolve_s5_tex_flags(false, Some("1"), true, None, None);
        assert!(!r.ls_texevents);
        assert!(r.ls_texheap_requested);
        assert!(r.ls_texheap_effective);
        assert!(!r.slotfree_precondition_missing);
    }

    static SPIKE_ATTR_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn spike_attr_accumulates_and_resets_per_frame() {
        let _guard = SPIKE_ATTR_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = spike_attr::take_frame();
        spike_attr::add_present_wait_us(4_200);
        spike_attr::add_prep_us(1250);
        spike_attr::add_gpu_wait_us(8400);
        spike_attr::add_heaps_wait_us(310);
        spike_attr::add_pipe_wait_us(10_000);
        spike_attr::add_pipe_wait_us(25_000);
        spike_attr::add_bvh_us(7_100);
        spike_attr::add_hdd_read_us(42_000);
        spike_attr::add_hdd_lock_us(3_500);
        spike_attr::add_bcpack_evictions(4);
        spike_attr::add_sweep_submit_us(900);
        spike_attr::add_sweep_work_us(1_500);
        spike_attr::add_dsq_wait_us(12_300);
        spike_attr::add_dsq_wait_us(4_700);
        spike_attr::add_dsq_lock_us(850);

        let snap = spike_attr::take_frame();
        assert_eq!(snap.present_wait_us, 4_200);
        assert_eq!(snap.prep_us, 1250);
        assert_eq!(snap.gpu_wait_us, 8400);
        assert_eq!(snap.heaps_wait_us, 310);
        assert_eq!(snap.pipe_wait_us, 35_000);
        assert_eq!(snap.pipe_wait_max_us, 25_000);
        assert_eq!(snap.pipe_waits, 2);
        assert_eq!(snap.bvh_us, 7_100);
        assert_eq!(snap.bvh_calls, 1);
        assert_eq!(snap.hdd_read_us, 42_000);
        assert_eq!(snap.hdd_reads, 1);
        assert_eq!(snap.hdd_lock_us, 3_500);
        assert_eq!(snap.bcpack_evicts, 4);
        assert_eq!(snap.sweep_submit_us, 900);
        assert_eq!(snap.sweep_work_us, 1_500);
        assert_eq!(snap.dsq_wait_us, 17_000);
        assert_eq!(snap.dsq_wait_count, 2);
        assert_eq!(snap.dsq_lock_us, 850);
        assert_eq!(snap.top_reads, [None; spike_attr::TOP_FILE_READS_CAP]);

        let empty = spike_attr::take_frame();
        assert_eq!(empty.present_wait_us, 0);
        assert_eq!(empty.prep_us, 0);
        assert_eq!(empty.pipe_wait_max_us, 0);
        assert_eq!(empty.pipe_waits, 0);
        assert_eq!(empty.hdd_reads, 0);
        assert_eq!(empty.bcpack_evicts, 0);
        assert_eq!(empty.dsq_wait_us, 0);
        assert_eq!(empty.dsq_wait_count, 0);
        assert_eq!(empty.dsq_lock_us, 0);
        assert_eq!(empty.top_reads, [None; spike_attr::TOP_FILE_READS_CAP]);
    }

    #[test]
    fn spike_attr_top_reads_tracks_top3_sorted_and_resets() {
        let _guard = SPIKE_ATTR_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = spike_attr::take_frame();

        // Below 500 us threshold is rejected on the fast path.
        assert!(!spike_attr::would_record_file_read(0));
        assert!(!spike_attr::would_record_file_read(499));
        assert!(spike_attr::would_record_file_read(500));
        spike_attr::record_file_read(r"G:\.\data\pack\fast.rpf", 4096, 499);
        assert_eq!(spike_attr::take_frame().top_reads, [None; 3]);

        // Insert 5 reads across varying durations (including sync ReadFile) and verify top-3 descending.
        spike_attr::record_file_read(r"G:\.\data\pack\story001.rpf", 131_072, 12_500);
        spike_attr::record_file_read(r"G:\.\data\ttdb\vehicles\ttdb_vehicles.ttpf", 524_288, 68_400);
        spike_attr::record_sync_file_read(r"\\?\D:\Games\GTA6\x64\fxdb\shaders.fxdb", 262_144, 41_200);
        // Now 3 slots are filled with floor = 12_500 us: faster or equal reads skip the lock.
        assert!(!spike_attr::would_record_file_read(12_500));
        assert!(spike_attr::would_record_file_read(12_501));
        spike_attr::record_file_read(r"G:\.\data\pack\ignored.rpf", 65_536, 10_000);
        // Slower read displaces the 3rd slot (12_500 us) and raises floor to 25_000 us.
        spike_attr::record_file_read(r"G:\data\levels\city.rpf", 1_048_576, 25_000);
        assert!(!spike_attr::would_record_file_read(25_000));
        assert!(spike_attr::would_record_file_read(25_001));

        let snap = spike_attr::take_frame();
        let r0 = snap.top_reads[0].expect("slot 0");
        let r1 = snap.top_reads[1].expect("slot 1");
        let r2 = snap.top_reads[2].expect("slot 2");

        assert_eq!(r0.path(), "ttdb/vehicles/ttdb_vehicles.ttpf");
        assert_eq!(r0.bytes, 524_288);
        assert_eq!(r0.us, 68_400);
        assert!(!r0.is_sync_readfile);

        assert_eq!(r1.path(), "fxdb/shaders.fxdb");
        assert_eq!(r1.bytes, 262_144);
        assert_eq!(r1.us, 41_200);
        assert!(r1.is_sync_readfile);

        assert_eq!(r2.path(), "levels/city.rpf");
        assert_eq!(r2.bytes, 1_048_576);
        assert_eq!(r2.us, 25_000);
        assert!(!r2.is_sync_readfile);

        assert_eq!(
            spike_attr::format_top_reads_suffix(&snap.top_reads),
            " | top_io=[ttdb/vehicles/ttdb_vehicles.ttpf(524288B,68.4ms), rf:fxdb/shaders.fxdb(262144B,41.2ms), levels/city.rpf(1048576B,25.0ms)]"
        );

        // After take_frame(), threshold and slots reset cleanly.
        assert!(spike_attr::would_record_file_read(500));
        let empty = spike_attr::take_frame();
        assert_eq!(empty.top_reads, [None; 3]);
        assert_eq!(spike_attr::format_top_reads_suffix(&empty.top_reads), "");

        // Next frame accepts a 600 us read again.
        spike_attr::record_file_read(r"G:\data\pack\next.rpf", 8192, 600);
        let next = spike_attr::take_frame();
        assert_eq!(next.top_reads[0].expect("next slot 0").path(), "pack/next.rpf");
        assert!(next.top_reads[1].is_none());
    }

    #[test]
    fn spike_attr_compact_file_path_cases() {
        let compact = |raw: &str| {
            let mut buf = [0u8; spike_attr::SLOW_FILE_PATH_CAP];
            let len = spike_attr::compact_file_path_into(raw, &mut buf) as usize;
            std::str::from_utf8(&buf[..len]).unwrap().to_owned()
        };

        assert_eq!(
            compact(r"G:\.\data\ttdb\vehicles\ttdb_vehicles.ttpf"),
            "ttdb/vehicles/ttdb_vehicles.ttpf"
        );
        assert_eq!(
            compact(r"\\?\D:\Games\GTA6\data\pack\story000.rpf"),
            "pack/story000.rpf"
        );
        assert_eq!(
            compact(r"\\?\UNC\server\share\data\audio\sfx.awc"),
            "audio/sfx.awc"
        );
        assert_eq!(
            compact(r"\\?\D:\Games\GTA6\x64\fxdb\shaders.fxdb"),
            "fxdb/shaders.fxdb"
        );
        assert_eq!(compact(r"D:\shaders.fxdb"), "shaders.fxdb");
        assert_eq!(compact("ReadFile"), "ReadFile");
        assert_eq!(compact(""), "");

        // Deep path after `data` exceeding 96 bytes drops leading components to fit.
        let deep = format!(
            r"G:\data\{}\{}\{}",
            "dir_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "sub_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "target_file_name_cccccccccccccccccc.rpf"
        );
        let compacted_deep = compact(&deep);
        assert!(compacted_deep.len() <= spike_attr::SLOW_FILE_PATH_CAP);
        assert!(compacted_deep.ends_with("target_file_name_cccccccccccccccccc.rpf"));

        // Over-long single UTF-8 filename truncates on a valid char boundary with `..` prefix.
        let utf8_name = format!(r"G:\data\{}.rpf", "ф".repeat(60));
        let compacted_utf8 = compact(&utf8_name);
        assert!(compacted_utf8.len() <= spike_attr::SLOW_FILE_PATH_CAP);
        assert!(compacted_utf8.starts_with(".."));
        assert!(compacted_utf8.ends_with(".rpf"));
    }
}

/// Lightweight per-frame `>100 ms` frame-spike attribution bus.
///
/// Separates frame-critical host waits (`present_wait_us`, `prep_us`,
/// `gpu_wait_us`, `heaps_wait_us`, `pipe_wait_max_us`) from multi-thread
/// background async counters (`hdd_read_us`, `hdd_lock_us`, `bvh_us`,
/// `bcpack_evicts`, `sweep_work_us`) and DirectStorage queue waits
/// (`dsq_wait_us`, `dsq_wait_count`, `dsq_lock_us`), plus the top-3 slowest
/// file read requests (`top_reads`), drained once per presented frame in
/// `victory-gpu::host::Meter::frame` and logged only when `dt >= 100 ms`.
pub mod spike_attr {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    pub const TOP_FILE_READS_CAP: usize = 3;
    pub const SLOW_FILE_PATH_CAP: usize = 96;
    pub const SLOW_FILE_READ_THRESHOLD_US: u64 = 500;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub struct SlowFileRead {
        pub path_buf: [u8; SLOW_FILE_PATH_CAP],
        pub path_len: u8,
        pub bytes: u64,
        pub us: u64,
        pub is_sync_readfile: bool,
    }

    impl Default for SlowFileRead {
        fn default() -> Self {
            Self {
                path_buf: [0u8; SLOW_FILE_PATH_CAP],
                path_len: 0,
                bytes: 0,
                us: 0,
                is_sync_readfile: false,
            }
        }
    }

    impl std::fmt::Debug for SlowFileRead {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("SlowFileRead")
                .field("path", &self.path())
                .field("bytes", &self.bytes)
                .field("us", &self.us)
                .field("is_sync_readfile", &self.is_sync_readfile)
                .finish()
        }
    }

    impl SlowFileRead {
        pub fn new(raw_path: &str, bytes: u64, us: u64, is_sync_readfile: bool) -> Self {
            let mut path_buf = [0u8; SLOW_FILE_PATH_CAP];
            let path_len = compact_file_path_into(raw_path, &mut path_buf);
            Self {
                path_buf,
                path_len,
                bytes,
                us,
                is_sync_readfile,
            }
        }

        #[inline]
        pub fn path(&self) -> &str {
            let len = (self.path_len as usize).min(SLOW_FILE_PATH_CAP);
            std::str::from_utf8(&self.path_buf[..len]).unwrap_or("")
        }
    }

    struct TopFileReads {
        entries: [Option<SlowFileRead>; TOP_FILE_READS_CAP],
        count: usize,
    }

    impl TopFileReads {
        const fn new() -> Self {
            Self {
                entries: [None; TOP_FILE_READS_CAP],
                count: 0,
            }
        }
    }

    static PRESENT_WAIT_US: AtomicU64 = AtomicU64::new(0);
    static PREP_US: AtomicU64 = AtomicU64::new(0);
    static GPU_WAIT_US: AtomicU64 = AtomicU64::new(0);
    static HEAPS_WAIT_US: AtomicU64 = AtomicU64::new(0);
    static PIPE_WAIT_US: AtomicU64 = AtomicU64::new(0);
    static PIPE_WAIT_MAX_US: AtomicU64 = AtomicU64::new(0);
    static PIPE_WAITS: AtomicU64 = AtomicU64::new(0);
    static BVH_US: AtomicU64 = AtomicU64::new(0);
    static BVH_CALLS: AtomicU64 = AtomicU64::new(0);
    static HDD_READ_US: AtomicU64 = AtomicU64::new(0);
    static HDD_READS: AtomicU64 = AtomicU64::new(0);
    static HDD_LOCK_US: AtomicU64 = AtomicU64::new(0);
    static BCPACK_EVICTS: AtomicU64 = AtomicU64::new(0);
    static SWEEP_SUBMIT_US: AtomicU64 = AtomicU64::new(0);
    static SWEEP_WORK_US: AtomicU64 = AtomicU64::new(0);
    static DSQ_WAIT_US: AtomicU64 = AtomicU64::new(0);
    static DSQ_WAIT_COUNT: AtomicU64 = AtomicU64::new(0);
    static DSQ_LOCK_US: AtomicU64 = AtomicU64::new(0);
    static MIN_TOP3_US: AtomicU64 = AtomicU64::new(SLOW_FILE_READ_THRESHOLD_US - 1);
    static TOP_READS_DIRTY: AtomicBool = AtomicBool::new(false);
    static TOP_READS: Mutex<TopFileReads> = Mutex::new(TopFileReads::new());

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct FrameSpikeAttr {
        pub present_wait_us: u64,
        pub prep_us: u64,
        pub gpu_wait_us: u64,
        pub heaps_wait_us: u64,
        pub pipe_wait_us: u64,
        pub pipe_wait_max_us: u64,
        pub pipe_waits: u64,
        pub bvh_us: u64,
        pub bvh_calls: u64,
        pub hdd_read_us: u64,
        pub hdd_reads: u64,
        pub hdd_lock_us: u64,
        pub bcpack_evicts: u64,
        pub sweep_submit_us: u64,
        pub sweep_work_us: u64,
        pub dsq_wait_us: u64,
        pub dsq_wait_count: u64,
        pub dsq_lock_us: u64,
        pub top_reads: [Option<SlowFileRead>; TOP_FILE_READS_CAP],
    }

    fn strip_win32_device_prefix(raw: &str) -> &str {
        raw.strip_prefix(r"\\?\UNC\")
            .or_else(|| raw.strip_prefix(r"\\?\unc\"))
            .or_else(|| raw.strip_prefix(r"\\?\"))
            .or_else(|| raw.strip_prefix(r"\\.\"))
            .unwrap_or(raw)
    }

    fn is_drive_segment(seg: &str) -> bool {
        let b = seg.as_bytes();
        b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic()
    }

    fn write_truncated_tail(s: &str, out: &mut [u8; SLOW_FILE_PATH_CAP]) -> u8 {
        if s.len() <= SLOW_FILE_PATH_CAP {
            let n = s.len();
            out[..n].copy_from_slice(s.as_bytes());
            return n as u8;
        }
        const PREFIX: &[u8] = b"..";
        let max_tail = SLOW_FILE_PATH_CAP - PREFIX.len();
        let mut start = s.len() - max_tail;
        while start < s.len() && !s.is_char_boundary(start) {
            start += 1;
        }
        let tail = &s.as_bytes()[start..];
        out[..PREFIX.len()].copy_from_slice(PREFIX);
        out[PREFIX.len()..PREFIX.len() + tail.len()].copy_from_slice(tail);
        (PREFIX.len() + tail.len()) as u8
    }

    /// Normalizes a Win32/title path into a compact UTF-8 tail inside `out` (<= 96 bytes).
    /// Strips `\\?\` / `\\?\UNC\` / `\\.\` prefixes and `.` segments, keeps everything after
    /// the last `data` directory segment when present (otherwise up to the last 2 non-drive
    /// components), and drops leading segments or truncates on a UTF-8 char boundary if needed.
    pub fn compact_file_path_into(raw: &str, out: &mut [u8; SLOW_FILE_PATH_CAP]) -> u8 {
        let trimmed = strip_win32_device_prefix(raw.trim());
        if trimmed.is_empty() {
            return 0;
        }

        let mut total = 0usize;
        let mut has_drive = false;
        let mut last_data_idx: Option<usize> = None;
        for (idx, seg) in trimmed
            .split(['\\', '/'])
            .filter(|s| !s.is_empty() && *s != ".")
            .enumerate()
        {
            if idx == 0 && is_drive_segment(seg) {
                has_drive = true;
            }
            if seg.eq_ignore_ascii_case("data") {
                last_data_idx = Some(idx);
            }
            total += 1;
        }

        if total == 0 {
            return write_truncated_tail(trimmed, out);
        }

        let mut start_idx = match last_data_idx {
            Some(di) if di + 1 < total => di + 1,
            _ => {
                let first_non_drive = usize::from(has_drive);
                if first_non_drive >= total {
                    0
                } else {
                    total.saturating_sub(2).max(first_non_drive)
                }
            }
        };

        loop {
            let mut joined_len = 0usize;
            for (i, seg) in trimmed
                .split(['\\', '/'])
                .filter(|s| !s.is_empty() && *s != ".")
                .skip(start_idx)
                .enumerate()
            {
                if i > 0 {
                    joined_len += 1;
                }
                joined_len += seg.len();
            }
            if joined_len <= SLOW_FILE_PATH_CAP || start_idx + 1 >= total {
                break;
            }
            start_idx += 1;
        }

        let mut cursor = 0usize;
        for (i, seg) in trimmed
            .split(['\\', '/'])
            .filter(|s| !s.is_empty() && *s != ".")
            .skip(start_idx)
            .enumerate()
        {
            if start_idx + 1 == total && seg.len() > SLOW_FILE_PATH_CAP {
                return write_truncated_tail(seg, out);
            }
            if i > 0 {
                if cursor >= SLOW_FILE_PATH_CAP {
                    break;
                }
                out[cursor] = b'/';
                cursor += 1;
            }
            let n = seg.len().min(SLOW_FILE_PATH_CAP - cursor);
            out[cursor..cursor + n].copy_from_slice(&seg.as_bytes()[..n]);
            cursor += n;
        }
        cursor as u8
    }

    /// Lock-free fast check: true when a read of `us` microseconds beats the
    /// current top-3 floor (or meets `SLOW_FILE_READ_THRESHOLD_US` while fewer
    /// than 3 reads are recorded for this frame).
    #[inline]
    pub fn would_record_file_read(us: u64) -> bool {
        us > MIN_TOP3_US.load(Ordering::Relaxed)
    }

    fn record_file_read_inner(path: &str, bytes: u64, us: u64, is_sync_readfile: bool) {
        if !would_record_file_read(us) {
            return;
        }
        let mut top = TOP_READS.lock().unwrap_or_else(|e| e.into_inner());
        if us < SLOW_FILE_READ_THRESHOLD_US {
            return;
        }
        if top.count == TOP_FILE_READS_CAP {
            let min_us = top.entries[TOP_FILE_READS_CAP - 1].map_or(0, |e| e.us);
            if us <= min_us {
                return;
            }
        }
        let entry = SlowFileRead::new(path, bytes, us, is_sync_readfile);
        let mut pos = top.count;
        for i in 0..top.count {
            if top.entries[i].is_none_or(|e| us > e.us) {
                pos = i;
                break;
            }
        }
        if pos >= TOP_FILE_READS_CAP {
            return;
        }
        let new_count = (top.count + 1).min(TOP_FILE_READS_CAP);
        let mut i = new_count - 1;
        while i > pos {
            top.entries[i] = top.entries[i - 1];
            i -= 1;
        }
        top.entries[pos] = Some(entry);
        top.count = new_count;
        if top.count == TOP_FILE_READS_CAP {
            let floor = top.entries[TOP_FILE_READS_CAP - 1]
                .map_or(SLOW_FILE_READ_THRESHOLD_US - 1, |e| e.us);
            MIN_TOP3_US.store(floor, Ordering::Release);
        }
        TOP_READS_DIRTY.store(true, Ordering::Release);
    }

    #[inline]
    pub fn record_file_read(path: &str, bytes: u64, us: u64) {
        if would_record_file_read(us) {
            record_file_read_inner(path, bytes, us, false);
        }
    }

    #[inline]
    pub fn record_sync_file_read(path: &str, bytes: u64, us: u64) {
        if would_record_file_read(us) {
            record_file_read_inner(path, bytes, us, true);
        }
    }

    /// Formats non-empty `top_reads` for the `[SPIKE]` diagnostic line:
    /// ` | top_io=[path(bytesB,ms), ...]` (empty string when no slow reads occurred).
    pub fn format_top_reads_suffix(
        top_reads: &[Option<SlowFileRead>; TOP_FILE_READS_CAP],
    ) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for entry in top_reads.iter().flatten() {
            if out.is_empty() {
                out.push_str(" | top_io=[");
            } else {
                out.push_str(", ");
            }
            if entry.is_sync_readfile {
                out.push_str("rf:");
            }
            let ms = entry.us as f64 / 1000.0;
            let _ = write!(out, "{}({}B,{ms:.1}ms)", entry.path(), entry.bytes);
        }
        if !out.is_empty() {
            out.push(']');
        }
        out
    }

    fn take_top_reads() -> [Option<SlowFileRead>; TOP_FILE_READS_CAP] {
        if !TOP_READS_DIRTY.load(Ordering::Acquire) {
            return [None; TOP_FILE_READS_CAP];
        }
        let mut top = TOP_READS.lock().unwrap_or_else(|e| e.into_inner());
        let entries = top.entries;
        top.entries = [None; TOP_FILE_READS_CAP];
        top.count = 0;
        MIN_TOP3_US.store(SLOW_FILE_READ_THRESHOLD_US - 1, Ordering::Release);
        TOP_READS_DIRTY.store(false, Ordering::Release);
        entries
    }

    #[inline]
    pub fn add_present_wait_us(us: u64) {
        if us > 0 {
            PRESENT_WAIT_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_prep_us(us: u64) {
        if us > 0 {
            PREP_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_gpu_wait_us(us: u64) {
        if us > 0 {
            GPU_WAIT_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_heaps_wait_us(us: u64) {
        if us > 0 {
            HEAPS_WAIT_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_pipe_wait_us(us: u64) {
        PIPE_WAITS.fetch_add(1, Ordering::Relaxed);
        if us > 0 {
            PIPE_WAIT_US.fetch_add(us, Ordering::Relaxed);
            PIPE_WAIT_MAX_US.fetch_max(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_bvh_us(us: u64) {
        BVH_CALLS.fetch_add(1, Ordering::Relaxed);
        if us > 0 {
            BVH_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_hdd_read_us(us: u64) {
        HDD_READS.fetch_add(1, Ordering::Relaxed);
        if us > 0 {
            HDD_READ_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_hdd_lock_us(us: u64) {
        if us > 0 {
            HDD_LOCK_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_bcpack_evictions(count: u64) {
        if count > 0 {
            BCPACK_EVICTS.fetch_add(count, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_sweep_submit_us(us: u64) {
        if us > 0 {
            SWEEP_SUBMIT_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_sweep_work_us(us: u64) {
        if us > 0 {
            SWEEP_WORK_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_dsq_wait_us(us: u64) {
        DSQ_WAIT_COUNT.fetch_add(1, Ordering::Relaxed);
        if us > 0 {
            DSQ_WAIT_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn add_dsq_lock_us(us: u64) {
        if us > 0 {
            DSQ_LOCK_US.fetch_add(us, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn take_frame() -> FrameSpikeAttr {
        FrameSpikeAttr {
            present_wait_us: PRESENT_WAIT_US.swap(0, Ordering::Relaxed),
            prep_us: PREP_US.swap(0, Ordering::Relaxed),
            gpu_wait_us: GPU_WAIT_US.swap(0, Ordering::Relaxed),
            heaps_wait_us: HEAPS_WAIT_US.swap(0, Ordering::Relaxed),
            pipe_wait_us: PIPE_WAIT_US.swap(0, Ordering::Relaxed),
            pipe_wait_max_us: PIPE_WAIT_MAX_US.swap(0, Ordering::Relaxed),
            pipe_waits: PIPE_WAITS.swap(0, Ordering::Relaxed),
            bvh_us: BVH_US.swap(0, Ordering::Relaxed),
            bvh_calls: BVH_CALLS.swap(0, Ordering::Relaxed),
            hdd_read_us: HDD_READ_US.swap(0, Ordering::Relaxed),
            hdd_reads: HDD_READS.swap(0, Ordering::Relaxed),
            hdd_lock_us: HDD_LOCK_US.swap(0, Ordering::Relaxed),
            bcpack_evicts: BCPACK_EVICTS.swap(0, Ordering::Relaxed),
            sweep_submit_us: SWEEP_SUBMIT_US.swap(0, Ordering::Relaxed),
            sweep_work_us: SWEEP_WORK_US.swap(0, Ordering::Relaxed),
            dsq_wait_us: DSQ_WAIT_US.swap(0, Ordering::Relaxed),
            dsq_wait_count: DSQ_WAIT_COUNT.swap(0, Ordering::Relaxed),
            dsq_lock_us: DSQ_LOCK_US.swap(0, Ordering::Relaxed),
            top_reads: take_top_reads(),
        }
    }
}

/// Lock-free world-space camera pose bridge (`victory-gpu` velocity pass -> `victory-loader`
/// near-camera `CVehicle` deletion/demotion diagnostics).
///
/// Coordinates are RAGE 9 world-space meters (row 3 of `invView`) and unit-length camera forward.
pub mod camera_pose {
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

    static NEEDED: AtomicBool = AtomicBool::new(false);
    static WRITING: AtomicBool = AtomicBool::new(false);
    static SEQ: AtomicU64 = AtomicU64::new(0);
    static POS_X: AtomicU32 = AtomicU32::new(0);
    static POS_Y: AtomicU32 = AtomicU32::new(0);
    static POS_Z: AtomicU32 = AtomicU32::new(0);
    static FWD_X: AtomicU32 = AtomicU32::new(0);
    static FWD_Y: AtomicU32 = AtomicU32::new(0);
    static FWD_Z: AtomicU32 = AtomicU32::new(0);

    #[inline]
    pub fn request() {
        NEEDED.store(true, Ordering::Relaxed);
    }

    #[inline]
    pub fn needed() -> bool {
        NEEDED.load(Ordering::Relaxed)
    }

    /// Publishes a finite world-space camera `(position, forward)` sample via a seqlock.
    /// Wait-free under concurrent subrender recording threads: if another writer is mid-store,
    /// skips this duplicate sample rather than tearing or blocking.
    pub fn store(pos: [f32; 3], fwd: [f32; 3]) {
        if !pos.iter().all(|v| v.is_finite()) || !fwd.iter().all(|v| v.is_finite()) {
            return;
        }
        if WRITING
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        // Odd sequence number marks an in-progress write; even (>0) marks a consistent snapshot.
        let s0 = SEQ.load(Ordering::Relaxed);
        let odd = (s0 & !1).wrapping_add(1);
        SEQ.store(odd, Ordering::Release);
        POS_X.store(pos[0].to_bits(), Ordering::Relaxed);
        POS_Y.store(pos[1].to_bits(), Ordering::Relaxed);
        POS_Z.store(pos[2].to_bits(), Ordering::Relaxed);
        FWD_X.store(fwd[0].to_bits(), Ordering::Relaxed);
        FWD_Y.store(fwd[1].to_bits(), Ordering::Relaxed);
        FWD_Z.store(fwd[2].to_bits(), Ordering::Relaxed);
        SEQ.store(odd.wrapping_add(1), Ordering::Release);
        WRITING.store(false, Ordering::Release);
    }

    /// Reads the latest consistent `(position, forward)` snapshot, or `None` if never written.
    pub fn load() -> Option<([f32; 3], [f32; 3])> {
        for _ in 0..8 {
            let s1 = SEQ.load(Ordering::Acquire);
            if s1 == 0 || (s1 & 1) != 0 {
                std::hint::spin_loop();
                continue;
            }
            let pos = [
                f32::from_bits(POS_X.load(Ordering::Relaxed)),
                f32::from_bits(POS_Y.load(Ordering::Relaxed)),
                f32::from_bits(POS_Z.load(Ordering::Relaxed)),
            ];
            let fwd = [
                f32::from_bits(FWD_X.load(Ordering::Relaxed)),
                f32::from_bits(FWD_Y.load(Ordering::Relaxed)),
                f32::from_bits(FWD_Z.load(Ordering::Relaxed)),
            ];
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = SEQ.load(Ordering::Acquire);
            if s1 == s2 && pos.iter().all(|v| v.is_finite()) && fwd.iter().all(|v| v.is_finite()) {
                return Some((pos, fwd));
            }
        }
        None
    }
}

#[cfg(test)]
mod camera_pose_tests {
    use super::camera_pose;

    #[test]
    fn camera_pose_roundtrip_and_non_finite_rejection() {
        camera_pose::request();
        assert!(camera_pose::needed());
        let p = [123.5, -456.25, 18.75];
        let f = [0.6, 0.8, 0.0];
        camera_pose::store(p, f);
        assert_eq!(camera_pose::load(), Some((p, f)));

        // Non-finite samples must be ignored without corrupting the last valid pose.
        camera_pose::store([f32::NAN, 0.0, 0.0], f);
        camera_pose::store(p, [f32::INFINITY, 0.0, 0.0]);
        assert_eq!(camera_pose::load(), Some((p, f)));
    }
}
