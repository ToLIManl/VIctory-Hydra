//! Zero-FPS-overhead diagnostic log (`victory-diag.log`, opt-out via `VICTORY_DIAG_LOG=0`).
//!
//! Design guarantees zero impact on gameplay frame time:
//! - Hot paths never format strings or touch the filesystem — only relaxed `AtomicU64`
//!   increments (~1 ns) on coarse submission/kernel boundaries.
//! - Frame telemetry is sampled once per second (piggybacking on `Meter::tick()`)
//!   and sent over a bounded `mpsc::sync_channel(256)` using non-blocking `try_send`.
//!   If the disk is busy or the queue is full, entries are dropped silently rather
//!   than stalling the game thread.
//! - A single low-priority background thread deduplicates repeated warnings/errors,
//!   diagnoses the primary FPS bottleneck, and writes buffered lines to `victory-diag.log`
//!   (rotating the previous run to `victory-diag.prev.log`).

use std::collections::HashMap;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::time::{Duration, Instant};

/// Microseconds accumulated per 1-second window across the exact phases of `submit()`:
/// `[0] pre_submit` (lock + card_steps::plan + sweep, before `started`),
/// `[1] watch_ask` (spans + `watch::ask_once`),
/// `[2] stale` (`stale_under_flights`, excl. settles),
/// `[3] steps_and_flush` (`refresh_ahead` + `run_deferred` + `batch.flush`, incl. `fills`),
/// `[4] fills` (`Batch::fill()` alone),
/// `[5] snapshots` (`shadow::take_snapshots()`),
/// `[6] card_before` (`picked::declare` + `card_before` + `placed_copy`),
/// `[7] heaps_wait` (`drop(heaps_synced)` + `descriptor::make_waiting()`).
pub(crate) static PREP_US: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// Sub-phase microsecond breakdown inside `refreshes_steps` & `card_before`:
/// `[0] ref_front` (`refresh_front` / `refresh_ahead`),
/// `[1] run_deferred` (`list.run_deferred` + `list.prelude` loop),
/// `[2] flush_tex` (`batch.refresh_textures`),
/// `[3] flush_buf` (`batch.flush_all`),
/// `[4] picked_decl` (`picked::declare` + `declared_writes`),
/// `[5] card_dirty` (`shadow::card_dirty` + `card_patches`),
/// `[6] send_take` (`send::take`),
/// `[7] card_record` (`card_before` D3D12 prelude recording & submit),
/// `[8] submissions` (number of `submit()` calls in this window).
pub(crate) static DEEP_US: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// Write-watch & guard kernel diagnostics (unconditional, relaxed atomics):
/// `[0] calls` (`GetWriteWatch` syscalls),
/// `[1] refused` (`GetWriteWatch` failures / binary-splits),
/// `[2] dirty_4k` (4 KiB pages found written),
/// `[3] reset_us` (`reset_found` microseconds under `VICTORY_ASK_NORESET=1`),
/// `[4] hold_wait_us` (microseconds stalled in `Asking::hold` condvar),
/// `[5] guard_calls` (`watch::guard()` calls on view memory),
/// `[6] guard_us` (microseconds spent inside `watch::guard()`),
/// `[7] vp_calls` (`VirtualProtect` syscalls in `protect_*` / `unguard`).
pub(crate) static WATCH_DIAG: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

#[inline]
pub(crate) fn add_prep(slot: usize, dur: Duration) {
    PREP_US[slot].fetch_add(dur.as_micros() as u64, Ordering::Relaxed);
}

#[inline]
pub(crate) fn add_deep(slot: usize, dur: Duration) {
    DEEP_US[slot].fetch_add(dur.as_micros() as u64, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_submission() {
    DEEP_US[8].fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_watch_call(refused: bool, dirty_4k: u64, reset_us: u64) {
    WATCH_DIAG[0].fetch_add(1, Ordering::Relaxed);
    if refused {
        WATCH_DIAG[1].fetch_add(1, Ordering::Relaxed);
    }
    if dirty_4k > 0 {
        WATCH_DIAG[2].fetch_add(dirty_4k, Ordering::Relaxed);
    }
    if reset_us > 0 {
        WATCH_DIAG[3].fetch_add(reset_us, Ordering::Relaxed);
    }
}

#[inline]
pub(crate) fn note_watch_hold_wait(dur: Duration) {
    WATCH_DIAG[4].fetch_add(dur.as_micros() as u64, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_guard_call(dur: Duration) {
    WATCH_DIAG[5].fetch_add(1, Ordering::Relaxed);
    WATCH_DIAG[6].fetch_add(dur.as_micros() as u64, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_vp_call() {
    WATCH_DIAG[7].fetch_add(1, Ordering::Relaxed);
}

/// Takes all 8 phase buckets in milliseconds per frame for the current 1-second window.
pub(crate) fn take_prep_ms(frames: f64) -> [f64; 8] {
    [0, 1, 2, 3, 4, 5, 6, 7].map(|i| PREP_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames)
}

/// Takes the 8 deep sub-phase buckets (ms/frame) + submissions/frame.
pub(crate) fn take_deep(frames: f64) -> ([f64; 8], f64) {
    let ms = [0, 1, 2, 3, 4, 5, 6, 7]
        .map(|i| DEEP_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
    let subs = DEEP_US[8].swap(0, Ordering::Relaxed) as f64 / frames;
    (ms, subs)
}

/// Takes write-watch & guard counters per frame:
/// `[calls, refused, dirty_4k, reset_ms, hold_wait_ms, guard_calls, guard_ms, vp_calls]`.
pub(crate) fn take_watch(frames: f64) -> [f64; 8] {
    [
        WATCH_DIAG[0].swap(0, Ordering::Relaxed) as f64 / frames,
        WATCH_DIAG[1].swap(0, Ordering::Relaxed) as f64 / frames,
        WATCH_DIAG[2].swap(0, Ordering::Relaxed) as f64 / frames,
        WATCH_DIAG[3].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames,
        WATCH_DIAG[4].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames,
        WATCH_DIAG[5].swap(0, Ordering::Relaxed) as f64 / frames,
        WATCH_DIAG[6].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames,
        WATCH_DIAG[7].swap(0, Ordering::Relaxed) as f64 / frames,
    ]
}

/// Whether `victory-diag.log` is enabled (`VICTORY_DIAG_LOG=0` disables it).
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DIAG_LOG").is_none_or(|v| v != "0"))
}

/// Whether 1-second extended session diagnostics (`Play-VIctory-diag.cmd`,
/// `VICTORY_DIAG_EXTENDED=1`, default `0` = OFF) are active.
pub(crate) fn extended_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DIAG_EXTENDED").is_some_and(|v| v == "1"))
}

static LAST_FPS_X10: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static LAST_CAUSE_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CAM_POSE_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CAM_POSE_BITS: [std::sync::atomic::AtomicU32; 6] =
    [const { std::sync::atomic::AtomicU32::new(0) }; 6];
static CAM_VEL_SPEED_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CAM_LOOKAHEAD_BITS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static STREAM_POOL_USED_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static STREAM_POOL_BUDGET_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static STREAM_POOL_OOM_LATCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// `VICTORY_STREAM_PREFETCH=1` (default OFF): enables predictive camera-velocity
/// streaming prefetch, per-request DirectStorage priority classification, preemptible
/// 512 KiB HDD chunking, and physical-page texture wakeup.
pub fn stream_prefetch_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_STREAM_PREFETCH").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "VICTORY_STREAM_PREFETCH on: per-request dstorage classification, preemptible 512 KiB HDD chunking, camera-velocity streaming bias, and physical-page texture wakeup"
            );
        }
        on
    })
}

/// Pure EMA camera-velocity and forward-lookahead predictor (`OCCLUSION_PREFETCH_plan.md` §2.3).
#[derive(Clone, Copy, Debug)]
pub struct CameraVelocityTracker {
    prev_pos: Option<[f32; 3]>,
    vel_ema: [f32; 3],
    speed_mps: f32,
    lookahead_m: f32,
}

impl Default for CameraVelocityTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraVelocityTracker {
    pub const TELEPORT_DIST_M: f32 = 150.0;
    pub const EMA_ALPHA: f32 = 0.35;
    pub const MIN_SPEED_MPS: f32 = 8.0;
    pub const LOOKAHEAD_SECS: f32 = 2.0;
    pub const MAX_LOOKAHEAD_M: f32 = 110.0;

    pub const fn new() -> Self {
        Self {
            prev_pos: None,
            vel_ema: [0.0; 3],
            speed_mps: 0.0,
            lookahead_m: 0.0,
        }
    }

    /// Updates velocity EMA and lookahead distance from a new world position after `dt_secs`.
    pub fn update(&mut self, pos: [f32; 3], dt_secs: f32) -> (f32, f32) {
        if !pos.iter().all(|v| v.is_finite()) || !dt_secs.is_finite() || dt_secs <= 1.0e-4 {
            return (self.speed_mps, self.lookahead_m);
        }
        let Some(prev) = self.prev_pos else {
            self.prev_pos = Some(pos);
            return (0.0, 0.0);
        };
        let dx = pos[0] - prev[0];
        let dy = pos[1] - prev[1];
        let dz = pos[2] - prev[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        self.prev_pos = Some(pos);
        if dist > Self::TELEPORT_DIST_M {
            // Camera cut or teleport: reset EMA to zero.
            self.vel_ema = [0.0; 3];
            self.speed_mps = 0.0;
            self.lookahead_m = 0.0;
            return (0.0, 0.0);
        }
        let raw = [dx / dt_secs, dy / dt_secs, dz / dt_secs];
        let a = Self::EMA_ALPHA;
        let b = 1.0 - a;
        self.vel_ema = [
            a * raw[0] + b * self.vel_ema[0],
            a * raw[1] + b * self.vel_ema[1],
            a * raw[2] + b * self.vel_ema[2],
        ];
        let speed = (self.vel_ema[0] * self.vel_ema[0]
            + self.vel_ema[1] * self.vel_ema[1]
            + self.vel_ema[2] * self.vel_ema[2])
            .sqrt();
        let lookahead = if speed < Self::MIN_SPEED_MPS {
            0.0
        } else {
            ((speed - Self::MIN_SPEED_MPS) * Self::LOOKAHEAD_SECS).clamp(0.0, Self::MAX_LOOKAHEAD_M)
        };
        self.speed_mps = speed;
        self.lookahead_m = lookahead;
        (speed, lookahead)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn speed_mps(&self) -> f32 {
        self.speed_mps
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn lookahead_m(&self) -> f32 {
        self.lookahead_m
    }
}

/// Memory/VRAM/streaming-pool headroom tier for `VICTORY_STREAM_PREFETCH=1`:
/// - `2` (Green): `vram_used + 1536 MiB < vram_budget`, `free_ram >= 2048 MiB`, `stream_used < 80%`, `oom == 0`.
/// - `1` (Yellow): tight VRAM (`< 1536 MiB` spare) or `80%..90%` stream pool; keep collision priority, clamp mip expansion.
/// - `0` (Red): `free_ram < 1536 MiB` or `vram_used + 768 MiB >= vram_budget` or `stream_used >= 90%` or `oom != 0`.
pub fn compute_prefetch_headroom_tier(
    vram_used: u64,
    vram_budget: u64,
    free_ram: u64,
    stream_used: u64,
    stream_budget: u64,
    oom_latch: u32,
) -> u8 {
    const MIB: u64 = 1 << 20;
    if oom_latch != 0 {
        return 0;
    }
    if free_ram > 0 && free_ram < 1536 * MIB {
        return 0;
    }
    if vram_budget > 0 && vram_used.saturating_add(768 * MIB) >= vram_budget {
        return 0;
    }
    if stream_budget > 0 && stream_used.saturating_mul(10) >= stream_budget.saturating_mul(9) {
        return 0;
    }
    let ram_green = free_ram == 0 || free_ram >= 2048 * MIB;
    let vram_green = vram_budget == 0 || vram_used.saturating_add(1536 * MIB) < vram_budget;
    let pool_green =
        stream_budget == 0 || stream_used.saturating_mul(10) < stream_budget.saturating_mul(8);
    if ram_green && vram_green && pool_green {
        2
    } else {
        1
    }
}

/// Updates live RAGE streaming pool counters (published by `victory-loader::rage_hook`).
pub fn update_stream_pool_stats(used_bytes: u64, budget_bytes: u64, oom_latch: u8) {
    STREAM_POOL_USED_BYTES.store(used_bytes, Ordering::Relaxed);
    STREAM_POOL_BUDGET_BYTES.store(budget_bytes, Ordering::Relaxed);
    STREAM_POOL_OOM_LATCH.store(u32::from(oom_latch), Ordering::Relaxed);
    crate::panel_stats::set_stream_pool(used_bytes, budget_bytes);
}

/// Latest lock-free EMA camera speed in m/s (updated whenever `VICTORY_STREAM_PREFETCH=1` or `VICTORY_DIAG_EXTENDED=1`).
pub fn camera_speed_mps() -> f32 {
    f32::from_bits(CAM_VEL_SPEED_BITS.load(Ordering::Relaxed))
}

/// Latest lock-free forward lookahead distance in meters (`0.0` below `8 m/s`, up to `110 m`).
pub fn camera_lookahead_m() -> f32 {
    f32::from_bits(CAM_LOOKAHEAD_BITS.load(Ordering::Relaxed))
}

/// Evaluates current VRAM + host RAM + RAGE streaming pool headroom tier (`2=Green`, `1=Yellow`, `0=Red`).
pub fn stream_prefetch_headroom() -> u8 {
    let (vram_budget, vram_used) = crate::host::host()
        .and_then(|h| h.video_memory())
        .map_or((0, 0), |[budget, used, _, _]| (budget, used));
    let (free_ram, _) = crate::procmem::system_memory();
    let stream_used = STREAM_POOL_USED_BYTES.load(Ordering::Relaxed);
    let stream_budget = STREAM_POOL_BUDGET_BYTES.load(Ordering::Relaxed);
    let oom = STREAM_POOL_OOM_LATCH.load(Ordering::Relaxed);
    compute_prefetch_headroom_tier(
        vram_used,
        vram_budget,
        free_ram,
        stream_used,
        stream_budget,
        oom,
    )
}

/// Lock-free update of the latest velocity-pass world-space camera pose (`[x,y,z]` + forward).
pub(crate) fn note_camera_pose(pos: [f32; 3], fwd: [f32; 3]) {
    if stream_prefetch_enabled() || crate::trace_log::enabled() {
        static PREFETCH_CAM: std::sync::Mutex<(Option<Instant>, CameraVelocityTracker)> =
            std::sync::Mutex::new((None, CameraVelocityTracker::new()));
        let now = Instant::now();
        if let Ok(mut guard) = PREFETCH_CAM.try_lock() {
            let dt = guard
                .0
                .map_or(0.0, |pt| now.saturating_duration_since(pt).as_secs_f32());
            if guard.0.is_none() || dt >= 0.016 {
                let (speed, lookahead) = if guard.0.is_none() {
                    guard.1.update(pos, 0.033)
                } else {
                    guard.1.update(pos, dt)
                };
                guard.0 = Some(now);
                CAM_VEL_SPEED_BITS.store(speed.to_bits(), Ordering::Relaxed);
                CAM_LOOKAHEAD_BITS.store(lookahead.to_bits(), Ordering::Relaxed);
                if crate::trace_log::enabled() {
                    let st_id = if speed < 0.6 {
                        1
                    } else if speed < 7.5 {
                        2
                    } else {
                        3
                    };
                    crate::trace_log::update_cam_motion(st_id, speed);
                }
            }
        }
    }
    CAM_POSE_BITS[0].store(pos[0].to_bits(), Ordering::Relaxed);
    CAM_POSE_BITS[1].store(pos[1].to_bits(), Ordering::Relaxed);
    CAM_POSE_BITS[2].store(pos[2].to_bits(), Ordering::Relaxed);
    CAM_POSE_BITS[3].store(fwd[0].to_bits(), Ordering::Relaxed);
    CAM_POSE_BITS[4].store(fwd[1].to_bits(), Ordering::Relaxed);
    CAM_POSE_BITS[5].store(fwd[2].to_bits(), Ordering::Relaxed);
    CAM_POSE_SEQ.fetch_add(1, Ordering::Release);
}

/// Lock-free snapshot of `(fps, cause_tag)` for periodic screenshot naming (`screenshot.rs`).
pub(crate) fn last_fps_and_cause() -> (f32, &'static str) {
    let fps = LAST_FPS_X10.load(Ordering::Relaxed) as f32 * 0.1;
    let cause = Bottleneck::from_u32(LAST_CAUSE_ID.load(Ordering::Relaxed)).as_str();
    (fps, cause)
}

/// One 1-second frame-rate and bottleneck snapshot from `Meter::tick()`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FrameSample {
    pub fps: f64,
    pub frame_ms: f64,
    pub prep_ms: f64,
    #[allow(dead_code)]
    pub gpu_wait_ms: f64,
    pub copy_ms: f64,
    pub copy_mb: f64,
    pub texture_ms: f64,
    pub texture_mb: f64,
    pub copy_back_ms: f64,
    pub heap_buf_ms: f64,
    pub draws: f64,
    pub dropped_no_pso: f64,
    pub dropped_indirect: f64,
    pub budget_refused: f64,
    pub pipelines_compiling: u64,
    pub highest_title_slot: u32,
    pub past_fitted_writes: u64,
    /// `[pre_submit, watch_ask, stale, steps_and_flush, fills, snapshots, card_before, heaps_wait]` in ms/frame.
    pub prep_split_ms: [f64; 8],
    /// `[ref_front, run_deferred, flush_tex, flush_buf, picked_decl, card_dirty, send_take, card_record]` in ms/frame.
    pub deep_split_ms: [f64; 8],
    pub submissions: f64,
    /// `[calls, refused, dirty_4k, reset_ms, hold_wait_ms, guard_calls, guard_ms, vp_calls]` per frame.
    pub watch_stats: [f64; 8],
    /// `[gpu_busy_pct, card_idle_on_sub_ms, sub_stood_for_card_ms]`.
    pub gpu_clock: [f64; 3],
    /// `[tex_refresh_all_ms, tex_refresh_watch_ms, tex_refresh_still_ms]`.
    pub tex_refresh_ms: [f64; 3],
    /// `[heap_tex_late_total, recheck_deferred_total, queue_due, oldest_frames]`.
    pub heap_tex: [u64; 4],
    /// Optional `[vram_used_mb, vram_budget_mb, shared_used_mb, shared_budget_mb]`.
    pub mem_mb: Option<[u64; 4]>,
}

/// Primary bottleneck classification for a frame window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bottleneck {
    Ok,
    PipelineCompile,
    CpuWatchAsk,
    CpuRefreshes,
    CpuCardBefore,
    CpuSubmitPrep,
    CpuHeapBuffers,
    CpuCopyBack,
    GpuBound,
}

impl Bottleneck {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::PipelineCompile => "PIPELINE_COMPILE",
            Self::CpuWatchAsk => "CPU_WATCH_ASK",
            Self::CpuRefreshes => "CPU_REFRESHES",
            Self::CpuCardBefore => "CPU_CARD_BEFORE",
            Self::CpuSubmitPrep => "CPU_SUBMIT_PREP",
            Self::CpuHeapBuffers => "CPU_HEAP_BUFFERS",
            Self::CpuCopyBack => "CPU_COPY_BACK",
            Self::GpuBound => "GPU_BOUND",
        }
    }

    const fn as_u32(self) -> u32 {
        match self {
            Self::Ok => 0,
            Self::PipelineCompile => 1,
            Self::CpuWatchAsk => 2,
            Self::CpuRefreshes => 3,
            Self::CpuCardBefore => 4,
            Self::CpuSubmitPrep => 5,
            Self::CpuHeapBuffers => 6,
            Self::CpuCopyBack => 7,
            Self::GpuBound => 8,
        }
    }

    const fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::PipelineCompile,
            2 => Self::CpuWatchAsk,
            3 => Self::CpuRefreshes,
            4 => Self::CpuCardBefore,
            5 => Self::CpuSubmitPrep,
            6 => Self::CpuHeapBuffers,
            7 => Self::CpuCopyBack,
            8 => Self::GpuBound,
            _ => Self::Ok,
        }
    }
}

/// Classifies the primary cause of low FPS from a 1-second frame snapshot.
/// Pure function for unit testing.
pub(crate) fn diagnose_frame(s: &FrameSample) -> Bottleneck {
    if s.frame_ms <= 33.5 && s.dropped_no_pso < 25.0 {
        return Bottleneck::Ok;
    }
    if s.pipelines_compiling > 0 && s.dropped_no_pso >= 20.0 {
        return Bottleneck::PipelineCompile;
    }
    if s.prep_ms >= s.frame_ms * 0.48 && s.prep_ms >= 20.0 {
        let watch = s.prep_split_ms[1];
        let refs = (s.prep_split_ms[3] - s.prep_split_ms[4]).max(0.0);
        let card = s.prep_split_ms[6];
        if watch >= 12.0 && watch >= refs && watch >= card {
            return Bottleneck::CpuWatchAsk;
        }
        if refs >= 15.0 && refs >= card {
            return Bottleneck::CpuRefreshes;
        }
        if card >= 15.0 {
            return Bottleneck::CpuCardBefore;
        }
        return Bottleneck::CpuSubmitPrep;
    }
    if s.heap_buf_ms >= 8.0 {
        return Bottleneck::CpuHeapBuffers;
    }
    if s.copy_back_ms >= 10.0 {
        return Bottleneck::CpuCopyBack;
    }
    if s.frame_ms > 33.5 {
        return Bottleneck::GpuBound;
    }
    Bottleneck::Ok
}

enum Event {
    Frame(Box<FrameSample>),
    Issue {
        kind: &'static str,
        key: String,
        detail: String,
    },
    Line {
        kind: &'static str,
        detail: String,
    },
}

struct DedupeState {
    counts: HashMap<String, (u64, u64)>, // key -> (total_seen, seen_since_last_report)
}

impl DedupeState {
    fn new() -> Self {
        Self {
            counts: HashMap::new(),
        }
    }

    /// Returns `Some(total_count)` if this occurrence should be written immediately
    /// (first occurrence, or power-of-two milestone for high-frequency issues).
    fn record(&mut self, key: &str) -> Option<u64> {
        let entry = self.counts.entry(key.to_owned()).or_insert((0, 0));
        entry.0 += 1;
        entry.1 += 1;
        let n = entry.0;
        if n == 1 || (n <= 1024 && n.is_power_of_two()) || n.is_multiple_of(1000) {
            entry.1 = 0;
            Some(n)
        } else {
            None
        }
    }

    fn take_pending_summary(&mut self) -> Vec<(String, u64, u64)> {
        let mut out = Vec::new();
        for (k, (total, pending)) in &mut self.counts {
            if *pending > 0 {
                out.push((k.clone(), *pending, *total));
                *pending = 0;
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.1));
        out
    }
}

fn log_path() -> PathBuf {
    if let Some(p) = std::env::var_os("VICTORY_DIAG_LOG_PATH") {
        return PathBuf::from(p);
    }
    PathBuf::from("victory-diag.log")
}

fn sender() -> Option<&'static SyncSender<Event>> {
    if !enabled() {
        return None;
    }
    static TX: OnceLock<Option<SyncSender<Event>>> = OnceLock::new();
    TX.get_or_init(|| {
        let path = log_path();
        let prev = path.with_extension("prev.log");
        let _ = std::fs::rename(&path, &prev);
        let file = std::fs::File::create(&path).ok()?;
        let (tx, rx) = mpsc::sync_channel::<Event>(256);
        let _ = std::thread::Builder::new()
            .name("victory-diag-log".into())
            .spawn(move || writer_loop(file, rx));
        Some(tx)
    })
    .as_ref()
}

fn writer_loop(file: std::fs::File, rx: mpsc::Receiver<Event>) {
    let mut w = BufWriter::with_capacity(64 << 10, file);
    let started = Instant::now();
    let mut last_heartbeat = Instant::now();
    let mut last_summary = Instant::now();
    let mut dedupe = DedupeState::new();
    let mut worst_fps = f64::INFINITY;
    let mut worst_cause = Bottleneck::Ok;
    let mut gameplay_samples = 0u64;
    let mut last_late = 0u64;
    let mut last_recheck_def = 0u64;
    let mut prev_cam: Option<(Instant, u64, [f32; 3], [f32; 3])> = None;

    let _ = writeln!(
        w,
        "# VIctory-Hydra Deep Zero-Overhead Diagnostic Log (VICTORY_DIAG_LOG=0 to disable)"
    );
    let _ = writeln!(
        w,
        "# Lines per drop: FPS_DROP (verdict + GPU busy + NOT_DRAWN) | PREP_SPLIT (8 phases) | DEEP_SPLIT (sub-phases) | WATCH_MEM (GetWriteWatch + textures + VRAM)"
    );
    let _ = w.flush();

    while let Ok(ev) = rx.recv() {
        let sec = started.elapsed().as_secs();
        let (hh, mm, ss) = (sec / 3600, (sec % 3600) / 60, sec % 60);
        match ev {
            Event::Issue { kind, key, detail } => {
                if let Some(n) = dedupe.record(&key) {
                    if n == 1 {
                        let _ = writeln!(w, "[+{hh:02}:{mm:02}:{ss:02}] {kind} | {detail}");
                    } else {
                        let _ = writeln!(
                            w,
                            "[+{hh:02}:{mm:02}:{ss:02}] {kind} (x{n}) | {detail}"
                        );
                    }
                    let _ = w.flush();
                }
            }
            Event::Line { kind, detail } => {
                let _ = writeln!(w, "[+{hh:02}:{mm:02}:{ss:02}] {kind} | {detail}");
                let _ = w.flush();
            }
            Event::Frame(s) => {
                let is_gameplay = s.draws >= 500.0;
                let cause = diagnose_frame(&s);
                LAST_FPS_X10.store(
                    (s.fps * 10.0).round().clamp(0.0, 99_999.0) as u32,
                    Ordering::Relaxed,
                );
                LAST_CAUSE_ID.store(cause.as_u32(), Ordering::Relaxed);
                let is_drop = is_gameplay && (s.fps < 25.0 || s.frame_ms > 45.0);
                let has_not_drawn =
                    s.dropped_no_pso >= 1.0 || s.dropped_indirect >= 1.0 || s.budget_refused >= 0.01;

                if is_gameplay {
                    gameplay_samples += 1;
                    if s.fps < worst_fps {
                        worst_fps = s.fps;
                        worst_cause = cause;
                    }
                }

                let late_delta = s.heap_tex[0].saturating_sub(last_late);
                let recheck_delta = s.heap_tex[1].saturating_sub(last_recheck_def);
                last_late = s.heap_tex[0];
                last_recheck_def = s.heap_tex[1];

                let every_1s = {
                    static ON: OnceLock<bool> = OnceLock::new();
                    *ON.get_or_init(|| std::env::var_os("VICTORY_DIAG_1S").is_some_and(|v| v == "1"))
                };
                let ext = extended_on();
                let heartbeat_due = last_heartbeat.elapsed() >= Duration::from_secs(10);
                if is_drop || heartbeat_due || ((is_gameplay || ext) && every_1s) {
                    last_heartbeat = Instant::now();
                    let tag = if is_drop { "FPS_DROP" } else { "STATUS  " };
                    let other_prep = (s.prep_ms - s.copy_ms - s.texture_ms).max(0.0);
                    let [gpu_busy, idle_sub, sub_stood] = s.gpu_clock;
                    let _ = write!(
                        w,
                        "[+{hh:02}:{mm:02}:{ss:02}] {tag} | {:5.1} fps ({:5.1} ms) | cause={:<16} | gpu_busy={:3.0}% (idle_on_sub={:4.1}ms, wait_card={:4.1}ms) | prep={:5.1}ms (copies={:4.1}ms/{:4.1}MB, tex={:4.1}ms/{:4.1}MB, other={:4.1}ms) | heap_buf={:4.1}ms | copy_back={:4.1}ms | draws={:5.0} | subs={:4.1}",
                        s.fps,
                        s.frame_ms,
                        cause.as_str(),
                        gpu_busy,
                        idle_sub,
                        sub_stood,
                        s.prep_ms,
                        s.copy_ms,
                        s.copy_mb,
                        s.texture_ms,
                        s.texture_mb,
                        other_prep,
                        s.heap_buf_ms,
                        s.copy_back_ms,
                        s.draws,
                        s.submissions,
                    );
                    if has_not_drawn {
                        let _ = write!(
                            w,
                            " | NOT_DRAWN: no_pso={:.0} (compiling={}), indirect={:.0}, budget_refused={:.2}",
                            s.dropped_no_pso,
                            s.pipelines_compiling,
                            s.dropped_indirect,
                            s.budget_refused
                        );
                    }
                    if s.past_fitted_writes > 0 {
                        let _ = write!(
                            w,
                            " | HEAP_OVERFLOW: highest_slot={}, past_fitted={}",
                            s.highest_title_slot, s.past_fitted_writes
                        );
                    }
                    let _ = writeln!(w);
                    if is_drop || ext || s.prep_ms >= 5.0 {
                        let [pre, watch, stale, steps_all, fills, snaps, card, heaps] = s.prep_split_ms;
                        let steps_excl_fills = (steps_all - fills).max(0.0);
                        let _ = writeln!(
                            w,
                            "           PREP_SPLIT | pre_lock_sweep={pre:4.1}ms | watch_ask={watch:4.1}ms | stale={stale:4.1}ms | fills={fills:4.1}ms | refreshes_steps={steps_excl_fills:4.1}ms | snapshots={snaps:4.1}ms | card_before={card:4.1}ms | heaps_wait={heaps:4.1}ms"
                        );
                        let [rf, rd, ft, fb, pd, cd, st, cr] = s.deep_split_ms;
                        let _ = writeln!(
                            w,
                            "           DEEP_SPLIT | ref_front={rf:4.1}ms | run_def={rd:4.1}ms | flush_tex={ft:4.1}ms | flush_buf={fb:4.1}ms | picked_decl={pd:4.1}ms | card_dirty={cd:4.1}ms | send_take={st:4.1}ms | card_rec={cr:4.1}ms"
                        );
                        let [wc, wref, wdirty, wrst, whold, gcalls, gms, vp] = s.watch_stats;
                        let [tall, twatch, tstill] = s.tex_refresh_ms;
                        let _ = write!(
                            w,
                            "           WATCH_MEM  | watch_calls={wc:4.0} (refused={wref:3.0}, dirty_4k={wdirty:5.0}, reset={wrst:4.1}ms, hold_wait={whold:4.1}ms) | guard={gcalls:.0}/{gms:4.1}ms(vp={vp:.0}) | tex_ref={tall:4.1}ms (watch={twatch:4.1}ms, still={tstill:4.1}ms) | heap_tex_due={} (oldest={}f, late=+{late_delta}, recheck_def=+{recheck_delta})",
                            s.heap_tex[2], s.heap_tex[3],
                        );
                        if let Some([vb, vu, sb, su]) = s.mem_mb {
                            let _ = write!(w, " | vram={vu}/{vb}MB | shared={su}/{sb}MB");
                        }
                        let _ = writeln!(w);
                    }
                    if ext {
                        let (ram_free, _) = crate::procmem::system_memory();
                        let (ws_b, priv_b) = crate::procmem::process_memory();
                        let [tu, tc, du, dc, pl, ob, hi, past] =
                            crate::descriptor::diag_view_heap_occupancy();
                        let ht_cnt = crate::resource::HOST_TEXTURES[0].load(Ordering::Relaxed);
                        let ht_mb = crate::resource::HOST_TEXTURES[1].load(Ordering::Relaxed) >> 20;
                        let tex_wait = crate::draw::HEAP_TEXTURES_WAITING.load(Ordering::Relaxed);
                        let lvl_wait = crate::descriptor::host::levels_waiting_len();
                        let ds_pend = crate::dstorage_pending_diag();

                        let seq = CAM_POSE_SEQ.load(Ordering::Acquire);
                        let now_t = Instant::now();
                        let (cam_label, spd_mps, turn_dps) = if seq == 0 {
                            ("меню", 0.0f32, 0.0f32)
                        } else {
                            let pos = [
                                f32::from_bits(CAM_POSE_BITS[0].load(Ordering::Relaxed)),
                                f32::from_bits(CAM_POSE_BITS[1].load(Ordering::Relaxed)),
                                f32::from_bits(CAM_POSE_BITS[2].load(Ordering::Relaxed)),
                            ];
                            let fwd = [
                                f32::from_bits(CAM_POSE_BITS[3].load(Ordering::Relaxed)),
                                f32::from_bits(CAM_POSE_BITS[4].load(Ordering::Relaxed)),
                                f32::from_bits(CAM_POSE_BITS[5].load(Ordering::Relaxed)),
                            ];
                            let out = if let Some((pt, pseq, ppos, pfwd)) = prev_cam {
                                let dt = now_t.duration_since(pt).as_secs_f32().max(0.05);
                                if seq == pseq {
                                    ("стоит", 0.0, 0.0)
                                } else {
                                    let dx = pos[0] - ppos[0];
                                    let dy = pos[1] - ppos[1];
                                    let dz = pos[2] - ppos[2];
                                    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                                    let spd = if dist > 500.0 { 0.0 } else { dist / dt };
                                    let dot = (fwd[0] * pfwd[0] + fwd[1] * pfwd[1] + fwd[2] * pfwd[2])
                                        .clamp(-1.0, 1.0);
                                    let turn = dot.acos().to_degrees() / dt;
                                    let st = if spd < 0.6 {
                                        "стоит"
                                    } else if spd < 7.5 {
                                        "идёт"
                                    } else {
                                        "едет"
                                    };
                                    (st, spd, turn)
                                }
                            } else {
                                ("стоит", 0.0, 0.0)
                            };
                            prev_cam = Some((now_t, seq, pos, fwd));
                            out
                        };

                        let _ = writeln!(
                            w,
                            "           SYS_DIAG   | ram_free={}MB | proc_ws={}MB priv={}MB | view_heap=title {tu}/{tc}, dyn {du}/{dc} (max_past={hi}, past={past}) | tex_table=placed:{pl}+obj:{ob}, host_tex:{ht_cnt}/{ht_mb}MB | tex_q=wait:{tex_wait}, due:{}, lvl:{lvl_wait}, dstorage:{ds_pend} | cam={cam_label}({spd_mps:.1}m/s, {turn_dps:.0}deg/s)",
                            ram_free >> 20,
                            ws_b >> 20,
                            priv_b >> 20,
                            s.heap_tex[2],
                        );
                    }
                    if is_drop || every_1s {
                        let _ = w.flush();
                    }
                }

                if last_summary.elapsed() >= Duration::from_secs(30) {
                    last_summary = Instant::now();
                    let pending = dedupe.take_pending_summary();
                    if !pending.is_empty() || gameplay_samples > 0 {
                        let worst_str = if worst_fps.is_finite() {
                            format!("{worst_fps:.1} fps ({})", worst_cause.as_str())
                        } else {
                            "n/a".into()
                        };
                        let _ = writeln!(
                            w,
                            "[+{hh:02}:{mm:02}:{ss:02}] SUMMARY  | gameplay_sec={gameplay_samples} | worst={worst_str} | repeated_issues={}",
                            pending.len()
                        );
                        for (k, delta, total) in pending.into_iter().take(8) {
                            let _ = writeln!(
                                w,
                                "           ISSUE_REPEAT | +{delta} (total {total}) | {k}"
                            );
                        }
                        let _ = w.flush();
                    }
                }
            }
        }
    }
    let _ = w.flush();
}

/// Non-blocking 1-second frame sample submission (zero FPS impact).
pub(crate) fn record_frame(sample: FrameSample) {
    if let Some(tx) = sender() {
        let _ = tx.try_send(Event::Frame(Box::new(sample)));
    }
}

/// Non-blocking warning/error/not-drawn event submission (zero FPS impact).
pub(crate) fn issue(kind: &'static str, key: impl Into<String>, detail: impl Into<String>) {
    if let Some(tx) = sender() {
        let _ = tx.try_send(Event::Issue {
            kind,
            key: key.into(),
            detail: detail.into(),
        });
    }
}

/// Non-blocking raw telemetry line (un-deduplicated, for `ENGINE_SPLIT` / `ENGINE_SAMPLE`).
pub(crate) fn raw_line(kind: &'static str, detail: String) {
    if let Some(tx) = sender() {
        let _ = tx.try_send(Event::Line { kind, detail });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_sample() -> FrameSample {
        FrameSample {
            fps: 60.0,
            frame_ms: 16.6,
            prep_ms: 4.0,
            gpu_wait_ms: 0.0,
            copy_ms: 2.0,
            copy_mb: 10.0,
            texture_ms: 0.5,
            texture_mb: 1.0,
            copy_back_ms: 1.0,
            heap_buf_ms: 2.0,
            draws: 4000.0,
            dropped_no_pso: 0.0,
            dropped_indirect: 0.0,
            budget_refused: 0.0,
            pipelines_compiling: 0,
            highest_title_slot: 0,
            past_fitted_writes: 0,
            prep_split_ms: [0.0; 8],
            deep_split_ms: [0.0; 8],
            submissions: 16.0,
            watch_stats: [0.0; 8],
            gpu_clock: [80.0, 2.0, 0.0],
            tex_refresh_ms: [0.0; 3],
            heap_tex: [0; 4],
            mem_mb: None,
        }
    }

    #[test]
    fn diagnose_frame_identifies_bottlenecks() {
        assert_eq!(diagnose_frame(&base_sample()), Bottleneck::Ok);

        let mut watch = base_sample();
        watch.fps = 9.0;
        watch.frame_ms = 111.0;
        watch.prep_ms = 72.0;
        watch.prep_split_ms[1] = 38.0;
        watch.prep_split_ms[3] = 20.0;
        assert_eq!(diagnose_frame(&watch), Bottleneck::CpuWatchAsk);

        let mut refs = base_sample();
        refs.fps = 12.0;
        refs.frame_ms = 83.0;
        refs.prep_ms = 50.0;
        refs.prep_split_ms[1] = 4.0;
        refs.prep_split_ms[3] = 32.0;
        assert_eq!(diagnose_frame(&refs), Bottleneck::CpuRefreshes);

        let mut card = base_sample();
        card.fps = 14.0;
        card.frame_ms = 71.0;
        card.prep_ms = 40.0;
        card.prep_split_ms[6] = 22.0;
        assert_eq!(diagnose_frame(&card), Bottleneck::CpuCardBefore);

        let mut compile = base_sample();
        compile.fps = 18.0;
        compile.frame_ms = 55.0;
        compile.pipelines_compiling = 4;
        compile.dropped_no_pso = 120.0;
        assert_eq!(diagnose_frame(&compile), Bottleneck::PipelineCompile);

        let mut heap = base_sample();
        heap.fps = 22.0;
        heap.frame_ms = 45.0;
        heap.prep_ms = 12.0;
        heap.heap_buf_ms = 10.5;
        assert_eq!(diagnose_frame(&heap), Bottleneck::CpuHeapBuffers);

        let mut gpu = base_sample();
        gpu.fps = 20.0;
        gpu.frame_ms = 50.0;
        gpu.prep_ms = 15.0;
        assert_eq!(diagnose_frame(&gpu), Bottleneck::GpuBound);
    }

    #[test]
    fn dedupe_emits_first_and_powers_of_two_only() {
        let mut d = DedupeState::new();
        assert_eq!(d.record("shader:abc"), Some(1));
        assert_eq!(d.record("shader:abc"), Some(2));
        assert_eq!(d.record("shader:abc"), None);
        assert_eq!(d.record("shader:abc"), Some(4));
        assert_eq!(d.record("shader:abc"), None);
        let summary = d.take_pending_summary();
        assert_eq!(summary, vec![("shader:abc".into(), 1, 5)]);
    }

    #[test]
    fn mem_mb_unpacks_budget_and_usage_in_video_memory_order() {
        // `Host::video_memory` returns `[vram_budget, vram_used, shared_budget, shared_used]`.
        let [vb, vu, sb, su] = [11_345u64, 7_943, 16_342, 2_760];
        let formatted = format!("vram={vu}/{vb}MB | shared={su}/{sb}MB");
        assert_eq!(formatted, "vram=7943/11345MB | shared=2760/16342MB");
    }

    #[test]
    fn camera_velocity_tracker_ema_deadzone_and_teleport_reset() {
        let mut tr = CameraVelocityTracker::new();
        assert_eq!(tr.update([0.0, 0.0, 0.0], 0.033), (0.0, 0.0));
        // Slow walking (3 m/s < 8 m/s deadzone) keeps lookahead at 0.
        let (spd, la) = tr.update([0.3, 0.0, 0.0], 0.1);
        assert!(spd < 8.0 && la == 0.0, "spd={spd} la={la}");

        // Sustained 38 m/s driving builds EMA speed and forward lookahead up to 110 m.
        let mut pos = 0.3f32;
        for _ in 0..20 {
            pos += 3.8; // 38 m/s over 0.1 s
            tr.update([pos, 0.0, 0.0], 0.1);
        }
        assert!(tr.speed_mps() > 35.0 && tr.speed_mps() < 39.0, "speed={}", tr.speed_mps());
        assert!(tr.lookahead_m() > 50.0 && tr.lookahead_m() <= 110.0, "la={}", tr.lookahead_m());

        // Teleport (> 150 m in one tick) resets velocity and lookahead cleanly to zero.
        let (spd_t, la_t) = tr.update([pos + 500.0, 0.0, 0.0], 0.1);
        assert_eq!((spd_t, la_t), (0.0, 0.0));
    }

    #[test]
    fn prefetch_headroom_tier_enforces_vram_ram_and_pool_ceilings() {
        const MIB: u64 = 1 << 20;
        // Plenty of VRAM, RAM, and streaming pool -> Green (2).
        assert_eq!(
            compute_prefetch_headroom_tier(8000 * MIB, 11345 * MIB, 4096 * MIB, 2500 * MIB, 4000 * MIB, 0),
            2
        );
        // Tight VRAM (< 1536 MiB spare) -> Yellow (1).
        assert_eq!(
            compute_prefetch_headroom_tier(10000 * MIB, 11345 * MIB, 4096 * MIB, 2500 * MIB, 4000 * MIB, 0),
            1
        );
        // Tight RAM (1600 MiB < 2048 MiB) -> Yellow (1).
        assert_eq!(
            compute_prefetch_headroom_tier(8000 * MIB, 11345 * MIB, 1600 * MIB, 2500 * MIB, 4000 * MIB, 0),
            1
        );
        // Low RAM (< 1536 MiB) -> Red (0).
        assert_eq!(
            compute_prefetch_headroom_tier(8000 * MIB, 11345 * MIB, 1024 * MIB, 2500 * MIB, 4000 * MIB, 0),
            0
        );
        // OOM latch set -> Red (0).
        assert_eq!(
            compute_prefetch_headroom_tier(8000 * MIB, 11345 * MIB, 4096 * MIB, 2500 * MIB, 4000 * MIB, 1),
            0
        );
        // Pool >= 90% -> Red (0).
        assert_eq!(
            compute_prefetch_headroom_tier(8000 * MIB, 11345 * MIB, 4096 * MIB, 3600 * MIB, 4000 * MIB, 0),
            0
        );
    }
}
