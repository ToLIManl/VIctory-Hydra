//! Lock-free `Ordering::Relaxed` telemetry hub feeding the S16 F3 performance
//! panel (`host::panel`) and the 1 Hz `[PANEL]` structured log summary.
//!
//! Design rules:
//! - Every hot-path counter is a plain `AtomicU64` / `AtomicU32` using `Relaxed`
//!   ordering: zero locks, zero heap allocations, and zero GPU waits.
//! - Already-merged modules (`host::Meter`, `cardmeter`, `input_latency`,
//!   `slotfree`, `made`, `texevents`, `fed_heap`, `diag_log`) publish their
//!   numbers here directly.
//! - Upcoming waves (S2/S3/S4/S5: `heapfeed`, `texevents` full port, `finals`,
//!   `streaming_queue`, `THIN` timing) only need 1-line calls to the `add_*` /
//!   `set_*` hooks below when merged.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

#[inline]
fn store_f32(slot: &AtomicU32, v: f64) {
    let f = if v.is_finite() { v as f32 } else { 0.0 };
    slot.store(f.to_bits(), Relaxed);
}

#[inline]
fn load_f32(slot: &AtomicU32) -> f64 {
    let f = f32::from_bits(slot.load(Relaxed));
    if f.is_finite() { f64::from(f) } else { 0.0 }
}

// ---------------------------------------------------------------------------
// 1 Hz Meter snapshot (published once per second by `host::Meter::frame`)
// ---------------------------------------------------------------------------

static METER_FPS: AtomicU32 = AtomicU32::new(0);
static METER_FRAME_MS: AtomicU32 = AtomicU32::new(0);
static METER_PREP_MS: AtomicU32 = AtomicU32::new(0);
static METER_GPU_WAIT_MS: AtomicU32 = AtomicU32::new(0);
static METER_GPU_BUSY_PCT: AtomicU32 = AtomicU32::new(0);
static METER_GPU_IDLE_MS: AtomicU32 = AtomicU32::new(0);
static METER_COPY_MS: AtomicU32 = AtomicU32::new(0);
static METER_COPY_MB: AtomicU32 = AtomicU32::new(0);
static METER_TEX_MS: AtomicU32 = AtomicU32::new(0);
static METER_TEX_MB: AtomicU32 = AtomicU32::new(0);
static METER_BACK_MS: AtomicU32 = AtomicU32::new(0);
static METER_BACK_MB: AtomicU32 = AtomicU32::new(0);
static METER_DRAWS: AtomicU32 = AtomicU32::new(0);
static METER_DROPPED: AtomicU32 = AtomicU32::new(0);
static METER_DROPPED_INDIRECT: AtomicU32 = AtomicU32::new(0);
static METER_FRAMES_TOTAL: AtomicU64 = AtomicU64::new(0);
static METER_SEQ: AtomicU64 = AtomicU64::new(0);

/// Published once per second from `host::Meter::frame`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MeterSnapshot {
    pub fps: f64,
    pub frame_ms: f64,
    pub prep_ms: f64,
    pub gpu_wait_ms: f64,
    pub gpu_busy_pct: f64,
    pub gpu_idle_ms: f64,
    pub copy_ms: f64,
    pub copy_mb: f64,
    pub texture_ms: f64,
    pub texture_mb: f64,
    pub copy_back_ms: f64,
    pub copy_back_mb: f64,
    pub draws: f64,
    pub dropped_no_pso: f64,
    pub dropped_indirect: f64,
    pub seq: u64,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_meter(
    frames_in_window: u64,
    fps: f64,
    frame_ms: f64,
    prep_ms: f64,
    gpu_wait_ms: f64,
    gpu_busy_pct: f64,
    copy_ms: f64,
    copy_mb: f64,
    texture_ms: f64,
    texture_mb: f64,
    copy_back_ms: f64,
    copy_back_mb: f64,
    draws: f64,
    dropped_no_pso: f64,
    dropped_indirect: f64,
) {
    let busy = gpu_busy_pct.clamp(0.0, 100.0);
    let idle_ms = (frame_ms * (1.0 - busy / 100.0)).max(0.0);
    store_f32(&METER_FPS, fps);
    store_f32(&METER_FRAME_MS, frame_ms);
    store_f32(&METER_PREP_MS, prep_ms);
    store_f32(&METER_GPU_WAIT_MS, gpu_wait_ms);
    store_f32(&METER_GPU_BUSY_PCT, busy);
    store_f32(&METER_GPU_IDLE_MS, idle_ms);
    store_f32(&METER_COPY_MS, copy_ms);
    store_f32(&METER_COPY_MB, copy_mb);
    store_f32(&METER_TEX_MS, texture_ms);
    store_f32(&METER_TEX_MB, texture_mb);
    store_f32(&METER_BACK_MS, copy_back_ms);
    store_f32(&METER_BACK_MB, copy_back_mb);
    store_f32(&METER_DRAWS, draws);
    store_f32(&METER_DROPPED, dropped_no_pso);
    store_f32(&METER_DROPPED_INDIRECT, dropped_indirect);
    METER_FRAMES_TOTAL.fetch_add(frames_in_window, Relaxed);
    METER_SEQ.fetch_add(1, Relaxed);
}

pub(crate) fn meter_snapshot() -> MeterSnapshot {
    MeterSnapshot {
        fps: load_f32(&METER_FPS),
        frame_ms: load_f32(&METER_FRAME_MS),
        prep_ms: load_f32(&METER_PREP_MS),
        gpu_wait_ms: load_f32(&METER_GPU_WAIT_MS),
        gpu_busy_pct: load_f32(&METER_GPU_BUSY_PCT),
        gpu_idle_ms: load_f32(&METER_GPU_IDLE_MS),
        copy_ms: load_f32(&METER_COPY_MS),
        copy_mb: load_f32(&METER_COPY_MB),
        texture_ms: load_f32(&METER_TEX_MS),
        texture_mb: load_f32(&METER_TEX_MB),
        copy_back_ms: load_f32(&METER_BACK_MS),
        copy_back_mb: load_f32(&METER_BACK_MB),
        draws: load_f32(&METER_DRAWS),
        dropped_no_pso: load_f32(&METER_DROPPED),
        dropped_indirect: load_f32(&METER_DROPPED_INDIRECT),
        seq: METER_SEQ.load(Relaxed),
    }
}

pub(crate) fn meter_frames_total() -> u64 {
    METER_FRAMES_TOTAL.load(Relaxed)
}

// ---------------------------------------------------------------------------
// GPU pass timestamps (published by `cardmeter::line` when timestamps active)
// ---------------------------------------------------------------------------

static GPU_PASS_LISTS_MS: AtomicU32 = AtomicU32::new(0);
static GPU_PASS_SYNC_MS: AtomicU32 = AtomicU32::new(0);
static GPU_PASS_CHECK_MS: AtomicU32 = AtomicU32::new(0);
static GPU_PASS_VALID: AtomicU32 = AtomicU32::new(0);

/// Number of major GPU rendering pass buckets published from `cardmeter`
/// (`Shadow`, `GBuffer`, `Light`, `Water`, `Post`, `Dlss`, `Ui`, `Other`).
pub(crate) const GPU_PASS_COUNT: usize = 8;

static GPU_PASS_BUCKET_MS: [AtomicU32; GPU_PASS_COUNT] = [const { AtomicU32::new(0) }; GPU_PASS_COUNT];
static GPU_PASS_PRELUDE_MS: AtomicU32 = AtomicU32::new(0);
static GPU_PASS_BVH_MS: AtomicU32 = AtomicU32::new(0);
static GPU_PASS_BREAKDOWN_VALID: AtomicU32 = AtomicU32::new(0);

/// Per-pass GPU durations (ms/frame) aggregated from `cardmeter` pipeline timestamps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct GpuPassBreakdown {
    /// `[Shadow, GBuffer, Light, Water, Post, Dlss, Ui, Other]` in ms/frame.
    pub passes: [f64; GPU_PASS_COUNT],
    /// State prelude (`HostList::prelude`) GPU ms/frame.
    pub prelude_ms: f64,
    /// `has_bvh` compute/draw GPU ms/frame (subset of passes, exposed for optimization).
    pub bvh_ms: f64,
}

pub(crate) fn set_gpu_pass_ms(lists_ms: f64, sync_ms: f64, check_ms: f64) {
    store_f32(&GPU_PASS_LISTS_MS, lists_ms.max(0.0));
    store_f32(&GPU_PASS_SYNC_MS, sync_ms.max(0.0));
    store_f32(&GPU_PASS_CHECK_MS, check_ms.max(0.0));
    GPU_PASS_VALID.store(1, Relaxed);
}

/// Returns `Some((lists_ms, sync_ms, check_ms))` when `cardmeter` has published pass timings.
pub(crate) fn gpu_pass_ms() -> Option<(f64, f64, f64)> {
    (GPU_PASS_VALID.load(Relaxed) != 0).then(|| {
        (
            load_f32(&GPU_PASS_LISTS_MS),
            load_f32(&GPU_PASS_SYNC_MS),
            load_f32(&GPU_PASS_CHECK_MS),
        )
    })
}

/// Publishes per-pass GPU durations (`Shadow..Other`) plus `prelude_ms` and `bvh_ms`.
/// Always updates `prelude_ms` and `bvh_ms`; updates the 8-bucket breakdown when `has_pass_samples`.
pub(crate) fn set_gpu_pass_breakdown(
    has_pass_samples: bool,
    passes: [f64; GPU_PASS_COUNT],
    prelude_ms: f64,
    bvh_ms: f64,
) {
    store_f32(&GPU_PASS_PRELUDE_MS, prelude_ms.max(0.0));
    store_f32(&GPU_PASS_BVH_MS, bvh_ms.max(0.0));
    if has_pass_samples {
        for (slot, val) in GPU_PASS_BUCKET_MS.iter().zip(passes) {
            store_f32(slot, val.max(0.0));
        }
        GPU_PASS_BREAKDOWN_VALID.store(1, Relaxed);
    }
}

/// Returns `(prelude_ms, bvh_ms)` from the latest 1s `cardmeter` window.
pub(crate) fn gpu_prelude_bvh_ms() -> (f64, f64) {
    (load_f32(&GPU_PASS_PRELUDE_MS), load_f32(&GPU_PASS_BVH_MS))
}

/// Returns `Some(GpuPassBreakdown)` when per-pipeline timestamps have populated the 8 pass buckets.
pub(crate) fn gpu_pass_breakdown() -> Option<GpuPassBreakdown> {
    (GPU_PASS_BREAKDOWN_VALID.load(Relaxed) != 0).then(|| {
        let mut passes = [0.0; GPU_PASS_COUNT];
        for (dst, slot) in passes.iter_mut().zip(&GPU_PASS_BUCKET_MS) {
            *dst = load_f32(slot);
        }
        GpuPassBreakdown {
            passes,
            prelude_ms: load_f32(&GPU_PASS_PRELUDE_MS),
            bvh_ms: load_f32(&GPU_PASS_BVH_MS),
        }
    })
}

#[cfg(test)]
pub(crate) fn clear_gpu_pass_breakdown() {
    GPU_PASS_BREAKDOWN_VALID.store(0, Relaxed);
    for slot in &GPU_PASS_BUCKET_MS {
        slot.store(0, Relaxed);
    }
    GPU_PASS_PRELUDE_MS.store(0, Relaxed);
    GPU_PASS_BVH_MS.store(0, Relaxed);
}

// ---------------------------------------------------------------------------
// PCIe throughput (published by `fed_heap::log_1s` via NVML if available)
// ---------------------------------------------------------------------------

static PCIE_RX_MB_S: AtomicU32 = AtomicU32::new(0);
static PCIE_TX_MB_S: AtomicU32 = AtomicU32::new(0);
static PCIE_NVML_VALID: AtomicU32 = AtomicU32::new(0);

pub(crate) fn set_pcie_mb_s(rx_mb_s: f64, tx_mb_s: f64) {
    if rx_mb_s >= 0.0 || tx_mb_s >= 0.0 {
        store_f32(&PCIE_RX_MB_S, rx_mb_s.max(0.0));
        store_f32(&PCIE_TX_MB_S, tx_mb_s.max(0.0));
        PCIE_NVML_VALID.store(1, Relaxed);
    }
}

/// Returns `Some((rx_mb_s, tx_mb_s))` when NVML PCIe throughput has been sampled.
pub(crate) fn pcie_nvml_mb_s() -> Option<(f64, f64)> {
    (PCIE_NVML_VALID.load(Relaxed) != 0).then(|| (load_f32(&PCIE_RX_MB_S), load_f32(&PCIE_TX_MB_S)))
}

// ---------------------------------------------------------------------------
// Input latency (published by `host::input_latency::Window::report`)
// ---------------------------------------------------------------------------

static LAT_TTP_MS: AtomicU32 = AtomicU32::new(0);
static LAT_GPU_DONE_MS: AtomicU32 = AtomicU32::new(0);
static LAT_TTD_MS: AtomicU32 = AtomicU32::new(0);
static LAT_MAX_FRAME: AtomicU32 = AtomicU32::new(0);
static LAT_VALID: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LatencySnapshot {
    pub valid: bool,
    pub title_to_present_ms: f64,
    pub title_to_gpu_done_ms: f64,
    pub title_to_display_ms: f64,
    pub max_frame_latency: u32,
}

pub(crate) fn set_input_latency(
    title_to_present_ms: f64,
    title_to_gpu_done_ms: f64,
    title_to_display_ms: f64,
    max_frame_latency: u32,
) {
    store_f32(&LAT_TTP_MS, title_to_present_ms.max(0.0));
    store_f32(&LAT_GPU_DONE_MS, title_to_gpu_done_ms.max(0.0));
    store_f32(&LAT_TTD_MS, title_to_display_ms.max(0.0));
    LAT_MAX_FRAME.store(max_frame_latency, Relaxed);
    LAT_VALID.store(1, Relaxed);
}

pub(crate) fn input_latency_snapshot() -> LatencySnapshot {
    LatencySnapshot {
        valid: LAT_VALID.load(Relaxed) != 0,
        title_to_present_ms: load_f32(&LAT_TTP_MS),
        title_to_gpu_done_ms: load_f32(&LAT_GPU_DONE_MS),
        title_to_display_ms: load_f32(&LAT_TTD_MS),
        max_frame_latency: LAT_MAX_FRAME.load(Relaxed),
    }
}

// ---------------------------------------------------------------------------
// Streaming pool & queue counters (`diag_log`, `dstorage`, future S5)
// ---------------------------------------------------------------------------

static STREAM_POOL_USED: AtomicU64 = AtomicU64::new(0);
static STREAM_POOL_BUDGET: AtomicU64 = AtomicU64::new(0);
static STREAM_Q_REQS: AtomicU64 = AtomicU64::new(0);
static STREAM_Q_BYTES: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn set_stream_pool(used_bytes: u64, budget_bytes: u64) {
    STREAM_POOL_USED.store(used_bytes, Relaxed);
    STREAM_POOL_BUDGET.store(budget_bytes, Relaxed);
}

#[inline]
pub(crate) fn stream_pool() -> (u64, u64) {
    (STREAM_POOL_USED.load(Relaxed), STREAM_POOL_BUDGET.load(Relaxed))
}

/// Optional streaming queue depth `(requests, bytes)` hook for S5 / DirectStorage.
#[inline]
pub(crate) fn set_streaming_queue(requests: u64, bytes: u64) {
    STREAM_Q_REQS.store(requests, Relaxed);
    STREAM_Q_BYTES.store(bytes, Relaxed);
}

#[inline]
pub(crate) fn streaming_queue() -> (u64, u64) {
    (STREAM_Q_REQS.load(Relaxed), STREAM_Q_BYTES.load(Relaxed))
}

// ---------------------------------------------------------------------------
// `VICTORY_LS_*` & THIN module counters (already-merged + S2/S3/S4/S5 hooks)
// ---------------------------------------------------------------------------

static HEAPFEED_BYTES_TOTAL: AtomicU64 = AtomicU64::new(0);
static FED_HEAP_MB_F: AtomicU32 = AtomicU32::new(0);
static TEXEVENTS_MANAGED: AtomicU64 = AtomicU64::new(0);
static TEXEVENTS_DIRTY: AtomicU64 = AtomicU64::new(0);
static FINALS_HITS_TOTAL: AtomicU64 = AtomicU64::new(0);
static SLOTFREE_WAITING: AtomicU64 = AtomicU64::new(0);
static MADE_ALLOCS_TOTAL: AtomicU64 = AtomicU64::new(0);
static THIN_US_TOTAL: AtomicU64 = AtomicU64::new(0);
static THIN_CALLS_TOTAL: AtomicU64 = AtomicU64::new(0);
static RECORD_US_TOTAL: AtomicU64 = AtomicU64::new(0);

/// S3 (`heapfeed.rs`): add uploaded bytes (cumulative monotonic counter).
#[inline]
pub(crate) fn add_heapfeed_bytes(bytes: u64) {
    HEAPFEED_BYTES_TOTAL.fetch_add(bytes, Relaxed);
}

#[inline]
pub(crate) fn heapfeed_bytes_total() -> u64 {
    HEAPFEED_BYTES_TOTAL.load(Relaxed)
}

/// Existing `fed_heap::log_1s`: publish MB/frame copied by `VICTORY_FED_HEAP`.
#[inline]
pub(crate) fn set_fed_heap_mb_f(mb_per_frame: f64) {
    store_f32(&FED_HEAP_MB_F, mb_per_frame.max(0.0));
}

#[inline]
pub(crate) fn fed_heap_mb_f() -> f64 {
    load_f32(&FED_HEAP_MB_F)
}

/// `texevents.rs` (current & S5): publish managed live count and dirty count per second.
#[inline]
pub(crate) fn set_texevents(managed: u64, dirty: u64) {
    TEXEVENTS_MANAGED.store(managed, Relaxed);
    TEXEVENTS_DIRTY.store(dirty, Relaxed);
}

#[inline]
pub(crate) fn texevents_stats() -> (u64, u64) {
    (TEXEVENTS_MANAGED.load(Relaxed), TEXEVENTS_DIRTY.load(Relaxed))
}

/// S4 (`finals.rs`): add cache hit count (cumulative monotonic counter).
#[inline]
pub(crate) fn add_finals_hits(hits: u64) {
    FINALS_HITS_TOTAL.fetch_add(hits, Relaxed);
}

#[inline]
pub(crate) fn finals_hits_total() -> u64 {
    FINALS_HITS_TOTAL.load(Relaxed)
}

/// S0 (`slotfree.rs`): publish current deferred queue depth lock-free.
#[inline]
pub(crate) fn set_slotfree_waiting(waiting: u64) {
    SLOTFREE_WAITING.store(waiting, Relaxed);
}

#[inline]
pub(crate) fn slotfree_waiting() -> u64 {
    SLOTFREE_WAITING.load(Relaxed)
}

/// S0 (`made.rs`): bump cumulative host-object allocations count.
#[inline]
pub(crate) fn add_made_allocs(n: u64) {
    MADE_ALLOCS_TOTAL.fetch_add(n, Relaxed);
}

#[inline]
pub(crate) fn made_allocs_total() -> u64 {
    MADE_ALLOCS_TOTAL.load(Relaxed)
}

/// `VICTORY_THIN=1` translation timing hook (cumulative microseconds & calls).
#[inline]
pub(crate) fn add_thin(us: u64, calls: u64) {
    THIN_US_TOTAL.fetch_add(us, Relaxed);
    THIN_CALLS_TOTAL.fetch_add(calls, Relaxed);
}

#[inline]
pub(crate) fn thin_totals() -> (u64, u64) {
    (THIN_US_TOTAL.load(Relaxed), THIN_CALLS_TOTAL.load(Relaxed))
}

/// Command list recording timing hook (cumulative microseconds).
#[inline]
pub(crate) fn add_record_us(us: u64) {
    RECORD_US_TOTAL.fetch_add(us, Relaxed);
}

#[inline]
pub(crate) fn record_us_total() -> u64 {
    RECORD_US_TOTAL.load(Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_pass_breakdown_atomic_roundtrip() {
        clear_gpu_pass_breakdown();
        assert!(gpu_pass_breakdown().is_none());

        set_gpu_pass_breakdown(false, [1.0; GPU_PASS_COUNT], 0.4, 0.9);
        assert!(gpu_pass_breakdown().is_none());
        let (prel, bvh) = gpu_prelude_bvh_ms();
        assert!((prel - 0.4).abs() < 1e-4);
        assert!((bvh - 0.9).abs() < 1e-4);

        let expected = [2.1, 3.4, 4.5, 1.2, 1.8, 1.1, 0.4, 0.7];
        set_gpu_pass_breakdown(true, expected, 0.5, 1.3);
        let got = gpu_pass_breakdown().expect("breakdown active");
        for (a, b) in got.passes.iter().zip(expected.iter()) {
            assert!((a - b).abs() < 1e-4, "got={a} expected={b}");
        }
        assert!((got.prelude_ms - 0.5).abs() < 1e-4);
        assert!((got.bvh_ms - 1.3).abs() < 1e-4);
        clear_gpu_pass_breakdown();
    }
}
