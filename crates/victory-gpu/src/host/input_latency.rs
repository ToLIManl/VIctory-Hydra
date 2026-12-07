//! Swap-chain waitable frame latency control (`VICTORY_MAX_FRAME_LATENCY`) and
//! hardware QPC / D3D12-fence / DXGI-scanout input-latency telemetry.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicI64, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Dxgi::{DXGI_FRAME_STATISTICS, IDXGISwapChain3};

/// Maximum clamp ceiling for `VICTORY_MAX_FRAME_LATENCY` (`IDXGISwapChain2::SetMaximumFrameLatency`
/// accepts `1..=16` in DXGI).
pub(super) const MAX_LATENCY_LIMIT: u32 = 16;

/// Parses `VICTORY_MAX_FRAME_LATENCY`:
/// - `None`, empty, `"0"`, or invalid -> `None` (waitable swap chain disabled, stock behavior);
/// - `1..` -> `Some(n.clamp(1, 16))`.
pub(super) fn parse_max_frame_latency(raw: Option<&str>) -> Option<u32> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed: u32 = trimmed.parse().ok()?;
    if parsed == 0 {
        None
    } else {
        Some(parsed.clamp(1, MAX_LATENCY_LIMIT))
    }
}

/// Configured `VICTORY_MAX_FRAME_LATENCY` (`None` by default when unset or `0`).
pub(super) fn max_frame_latency() -> Option<u32> {
    static VALUE: OnceLock<Option<u32>> = OnceLock::new();
    *VALUE.get_or_init(|| {
        parse_max_frame_latency(std::env::var("VICTORY_MAX_FRAME_LATENCY").ok().as_deref())
    })
}

/// Monotonic hardware `QueryPerformanceCounter` ticks.
#[inline]
pub(crate) fn qpc_ticks() -> i64 {
    let mut ticks = 0i64;
    // SAFETY: valid stack out-pointer; guaranteed infallible on Win10+.
    unsafe {
        windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut ticks);
    }
    ticks
}

/// Hardware `QueryPerformanceFrequency` ticks per second.
#[inline]
pub(crate) fn qpc_freq() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut freq = 0i64;
        // SAFETY: valid stack out-pointer; guaranteed infallible on Win10+.
        unsafe {
            windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut freq);
        }
        freq.max(1)
    })
}

/// Converts a QPC interval `[start, end]` into milliseconds if plausible (`0..=5000 ms`).
#[inline]
pub(super) fn qpc_delta_ms(start: i64, end: i64, freq: i64) -> Option<f64> {
    if freq <= 0 || start <= 0 || end < start {
        return None;
    }
    let ms = ((end - start) as f64) * 1000.0 / (freq as f64);
    (ms.is_finite() && ms <= 5_000.0).then_some(ms)
}

/// Converts a QPC interval `[start, end]` into microseconds (`0` if empty/invalid).
#[inline]
pub(super) fn qpc_delta_us(start: i64, end: i64, freq: i64) -> u64 {
    if freq <= 0 || start <= 0 || end <= start {
        return 0;
    }
    (((end - start) as u128) * 1_000_000 / (freq as u128)) as u64
}

/// Computes `(mean, p95)` over `samples` (sorting `samples` in place).
pub(super) fn mean_and_p95(samples: &mut [f64]) -> (f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let sum: f64 = samples.iter().copied().sum();
    let mean = sum / (samples.len() as f64);
    samples.sort_unstable_by(f64::total_cmp);
    let idx = (((samples.len() - 1) as f64) * 0.95).round() as usize;
    let p95 = samples[idx.min(samples.len() - 1)];
    (mean, p95)
}

struct PendingFlight {
    flight: AtomicU64,
    qpc_title: AtomicI64,
}

const PENDING_SLOTS: usize = 32;
static PENDING_FLIGHTS: [PendingFlight; PENDING_SLOTS] = [const {
    PendingFlight {
        flight: AtomicU64::new(0),
        qpc_title: AtomicI64::new(0),
    }
}; PENDING_SLOTS];

const GPU_RING_LEN: usize = 1024;
static GPU_DONE_US: [AtomicU32; GPU_RING_LEN] = [const { AtomicU32::new(0) }; GPU_RING_LEN];
static GPU_DONE_WRITE: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn push_gpu_done_qpc(qpc_title: i64, qpc_done: i64) {
    let us = qpc_delta_us(qpc_title, qpc_done, qpc_freq());
    if us == 0 || us > 5_000_000 {
        return;
    }
    let clamped = us.min(u32::MAX as u64) as u32;
    let idx = GPU_DONE_WRITE.fetch_add(1, Ordering::Relaxed) & (GPU_RING_LEN - 1);
    GPU_DONE_US[idx].store(clamped, Ordering::Relaxed);
}

/// Records the D3D12 submission number `flown` of a presented frame's copy/prepare list.
/// When `flown == 0` (synchronous `Host::execute` already waited on the fence) or
/// `finished_now >= flown`, records `title_to_gpu_done` immediately.
pub(super) fn note_present_flight(frame: u64, flown: u64, qpc_title: i64, finished_now: u64) {
    if qpc_title <= 0 {
        return;
    }
    if flown == 0 || finished_now >= flown {
        push_gpu_done_qpc(qpc_title, qpc_ticks());
        return;
    }
    let slot = &PENDING_FLIGHTS[(frame as usize) & (PENDING_SLOTS - 1)];
    slot.flight.store(0, Ordering::Release);
    slot.qpc_title.store(qpc_title, Ordering::Relaxed);
    slot.flight.store(flown, Ordering::Release);
    // Guard against the relay thread advancing `FINISHED` while we were publishing `flown`.
    let latest = super::FINISHED.load(Ordering::Acquire);
    if latest >= flown {
        note_gpu_landed(latest);
    }
}

#[inline]
fn retire_gpu_landed(finished: u64) -> bool {
    if finished == 0 {
        return false;
    }
    let mut now_qpc = 0i64;
    let mut retired_any = false;
    for slot in &PENDING_FLIGHTS {
        let f = slot.flight.load(Ordering::Acquire);
        if f != 0 && f <= finished {
            let qpc_title = slot.qpc_title.load(Ordering::Relaxed);
            if slot
                .flight
                .compare_exchange(f, 0, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                if now_qpc == 0 {
                    now_qpc = qpc_ticks();
                }
                push_gpu_done_qpc(qpc_title, now_qpc);
                retired_any = true;
            }
        }
    }
    retired_any
}

/// Called whenever the host's D3D12 fence reaches `finished` (`relay`, `settle`, `execute`).
/// Lazily stamps `QueryPerformanceCounter` only when a presented frame's flight actually landed.
#[inline]
pub(super) fn note_gpu_landed(finished: u64) {
    if retire_gpu_landed(finished) {
        #[cfg(windows)]
        crate::queue::notify_gpu_present_landed();
    }
}

/// Number of presented frames whose D3D12 submission has been handed to the host queue
/// (`note_present_flight`) and has not yet retired on the GPU (`flight > FINISHED`).
#[inline]
pub(crate) fn in_flight_presents() -> usize {
    let finished = super::FINISHED.load(Ordering::Acquire);
    let _ = retire_gpu_landed(finished);
    PENDING_FLIGHTS
        .iter()
        .filter(|s| {
            let f = s.flight.load(Ordering::Acquire);
            f != 0 && f > finished
        })
        .count()
}

fn drain_gpu_done_ms(out: &mut Vec<f64>) {
    out.clear();
    for slot in &GPU_DONE_US {
        let us = slot.swap(0, Ordering::Relaxed);
        if us != 0 {
            out.push(f64::from(us) / 1000.0);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PresentStamp {
    present_count: u32,
    qpc_title: i64,
    qpc_present: i64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DisplayObservation {
    pub dxgi_queued: Option<u32>,
    pub title_to_display_ms: Option<f64>,
    pub present_to_display_ms: Option<f64>,
}

/// Ring buffer of the last 32 `Present` calls `(present_count, qpc_title, qpc_present)`
/// used to pair `DXGI_FRAME_STATISTICS` scanout QPC timestamps back to their originating frame.
#[derive(Default)]
pub(super) struct PresentRing {
    entries: [Option<PresentStamp>; 32],
    next: usize,
    last_stat_present: Option<u32>,
}

impl PresentRing {
    pub(super) fn push(&mut self, present_count: u32, qpc_title: i64, qpc_present: i64) {
        self.entries[self.next & 31] = Some(PresentStamp {
            present_count,
            qpc_title,
            qpc_present,
        });
        self.next = self.next.wrapping_add(1);
    }

    fn find_stamp(&self, stat_present: u32) -> Option<PresentStamp> {
        let mut best_interp: Option<(u32, PresentStamp)> = None;
        for entry in self.entries.iter().flatten() {
            if entry.present_count == stat_present {
                return Some(*entry);
            }
            // With FSR 3 / DLSS 2x..4x FG on a native/proxy counter that steps by >1 per
            // host Present, an interpolated frame's PresentCount sits right below the
            // host Present batch's `GetLastPresentCount()`.
            let ahead = entry.present_count.wrapping_sub(stat_present);
            if (1..=4).contains(&ahead)
                && best_interp.is_none_or(|(best, _)| ahead < best)
            {
                best_interp = Some((ahead, *entry));
            }
        }
        best_interp.map(|(_, stamp)| stamp)
    }

    pub(super) fn observe_stats(
        &mut self,
        last_present: u32,
        stat_present: u32,
        sync_qpc: i64,
        qpc_now: i64,
        freq: i64,
    ) -> DisplayObservation {
        let queued_diff = last_present.wrapping_sub(stat_present);
        let dxgi_queued = (stat_present != 0 && queued_diff <= 64).then_some(queued_diff);

        if self.last_stat_present == Some(stat_present) || stat_present == 0 {
            return DisplayObservation {
                dxgi_queued,
                title_to_display_ms: None,
                present_to_display_ms: None,
            };
        }

        let Some(stamp) = self.find_stamp(stat_present) else {
            return DisplayObservation {
                dxgi_queued,
                title_to_display_ms: None,
                present_to_display_ms: None,
            };
        };

        // Reject disjoint, zero, pre-present (e.g. mid-scanout tearing stamped to prior VBlank),
        // or stale (> 1 s old) SyncQPCTime values.
        let fresh = qpc_delta_ms(sync_qpc, qpc_now, freq).is_some_and(|age_ms| age_ms <= 1_000.0);
        if !fresh || sync_qpc < stamp.qpc_present {
            return DisplayObservation {
                dxgi_queued,
                title_to_display_ms: None,
                present_to_display_ms: None,
            };
        }

        let title_to_display_ms = qpc_delta_ms(stamp.qpc_title, sync_qpc, freq);
        let present_to_display_ms = qpc_delta_ms(stamp.qpc_present, sync_qpc, freq);
        if title_to_display_ms.is_some() && present_to_display_ms.is_some() {
            self.last_stat_present = Some(stat_present);
        }
        DisplayObservation {
            dxgi_queued,
            title_to_display_ms,
            present_to_display_ms,
        }
    }
}

/// Per-reporting-window input latency accumulator owned by [`super::Meter`].
pub(super) struct Window {
    max_frame_latency: Option<u32>,
    waitable: bool,
    frames: u32,
    submit_q_sum: u64,
    gpu_flights_sum: u64,
    dxgi_q_sum: u64,
    dxgi_q_samples: u32,
    waitable_wait_us_sum: u64,
    title_to_present_ms: Vec<f64>,
    gpu_done_scratch: Vec<f64>,
    title_to_display_sum: f64,
    present_to_display_sum: f64,
    display_samples: u32,
    ring: PresentRing,
}

impl Window {
    pub(super) fn new(max_frame_latency: Option<u32>, waitable: bool) -> Self {
        Self {
            max_frame_latency,
            waitable,
            frames: 0,
            submit_q_sum: 0,
            gpu_flights_sum: 0,
            dxgi_q_sum: 0,
            dxgi_q_samples: 0,
            waitable_wait_us_sum: 0,
            title_to_present_ms: Vec::with_capacity(256),
            gpu_done_scratch: Vec::with_capacity(256),
            title_to_display_sum: 0.0,
            present_to_display_sum: 0.0,
            display_samples: 0,
            ring: PresentRing::default(),
        }
    }

    pub(super) fn observe_present(
        &mut self,
        swap_chain: &IDXGISwapChain3,
        qpc_title: i64,
        qpc_present: i64,
        waitable_wait_us: u64,
        submit_q_depth: u64,
        gpu_flights: u64,
    ) {
        let freq = qpc_freq();
        let qpc_title = if qpc_title > 0 { qpc_title } else { qpc_present };
        self.frames += 1;
        self.submit_q_sum = self.submit_q_sum.saturating_add(submit_q_depth);
        self.gpu_flights_sum = self.gpu_flights_sum.saturating_add(gpu_flights);
        self.waitable_wait_us_sum = self.waitable_wait_us_sum.saturating_add(waitable_wait_us);

        if let Some(ttp_ms) = qpc_delta_ms(qpc_title, qpc_present, freq) {
            self.title_to_present_ms.push(ttp_ms);
        }

        // SAFETY: plain DXGI counter/statistics queries on our live swap chain.
        unsafe {
            if let Ok(last_present) = swap_chain.GetLastPresentCount() {
                self.ring.push(last_present, qpc_title, qpc_present);
                let mut stats = DXGI_FRAME_STATISTICS::default();
                if swap_chain.GetFrameStatistics(&mut stats).is_ok() {
                    let qpc_now = qpc_ticks();
                    let obs = self.ring.observe_stats(
                        last_present,
                        stats.PresentCount,
                        stats.SyncQPCTime,
                        qpc_now,
                        freq,
                    );
                    if let Some(q) = obs.dxgi_queued {
                        self.dxgi_q_sum = self.dxgi_q_sum.saturating_add(u64::from(q));
                        self.dxgi_q_samples += 1;
                    }
                    if let (Some(ttd), Some(ptd)) =
                        (obs.title_to_display_ms, obs.present_to_display_ms)
                    {
                        self.title_to_display_sum += ttd;
                        self.present_to_display_sum += ptd;
                        self.display_samples += 1;
                    }
                }
            }
        }
    }

    pub(super) fn report(&mut self) {
        if self.frames == 0 {
            return;
        }
        let frames = self.frames;
        let f = f64::from(frames);
        let submit_q_depth = (self.submit_q_sum as f64) / f;
        let gpu_flights = (self.gpu_flights_sum as f64) / f;
        let dxgi_q_depth = if self.dxgi_q_samples > 0 {
            (self.dxgi_q_sum as f64) / f64::from(self.dxgi_q_samples)
        } else {
            0.0
        };
        let waitable_wait_ms = (self.waitable_wait_us_sum as f64) / 1000.0 / f;
        let (ttp_mean, ttp_p95) = mean_and_p95(&mut self.title_to_present_ms);
        drain_gpu_done_ms(&mut self.gpu_done_scratch);
        let (gpu_mean, gpu_p95) = mean_and_p95(&mut self.gpu_done_scratch);
        let (ttd_mean, ptd_mean) = if self.display_samples > 0 {
            (
                self.title_to_display_sum / f64::from(self.display_samples),
                self.present_to_display_sum / f64::from(self.display_samples),
            )
        } else {
            (0.0, 0.0)
        };
        let display_samples = self.display_samples;
        crate::panel_stats::set_input_latency(
            ttp_mean,
            gpu_mean,
            ttd_mean,
            self.max_frame_latency.unwrap_or(0),
        );

        tracing::info!(
            "input latency: max_frame_latency={} waitable={} frames={} submit_q_depth={:.2} gpu_flights={:.2} dxgi_q_depth={:.2} waitable_wait_ms={:.2} title_to_present_ms={:.2} (p95 {:.2}) title_to_gpu_done_ms={:.2} (p95 {:.2}) title_to_display_ms={:.2} present_to_display_ms={:.2} display_samples={}",
            self.max_frame_latency.unwrap_or(0),
            self.waitable,
            frames,
            submit_q_depth,
            gpu_flights,
            dxgi_q_depth,
            waitable_wait_ms,
            ttp_mean,
            ttp_p95,
            gpu_mean,
            gpu_p95,
            ttd_mean,
            ptd_mean,
            display_samples,
        );

        self.frames = 0;
        self.submit_q_sum = 0;
        self.gpu_flights_sum = 0;
        self.dxgi_q_sum = 0;
        self.dxgi_q_samples = 0;
        self.waitable_wait_us_sum = 0;
        self.title_to_present_ms.clear();
        self.title_to_display_sum = 0.0;
        self.present_to_display_sum = 0.0;
        self.display_samples = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_max_frame_latency_env_values() {
        assert_eq!(parse_max_frame_latency(None), None);
        assert_eq!(parse_max_frame_latency(Some("")), None);
        assert_eq!(parse_max_frame_latency(Some("   ")), None);
        assert_eq!(parse_max_frame_latency(Some("0")), None);
        assert_eq!(parse_max_frame_latency(Some(" 0 ")), None);
        assert_eq!(parse_max_frame_latency(Some("-1")), None);
        assert_eq!(parse_max_frame_latency(Some("off")), None);

        assert_eq!(parse_max_frame_latency(Some("1")), Some(1));
        assert_eq!(parse_max_frame_latency(Some(" 2 ")), Some(2));
        assert_eq!(parse_max_frame_latency(Some("8")), Some(8));
        assert_eq!(parse_max_frame_latency(Some("16")), Some(16));
        assert_eq!(parse_max_frame_latency(Some("32")), Some(16));
    }

    #[test]
    fn computes_mean_and_p95_quantiles() {
        assert_eq!(mean_and_p95(&mut []), (0.0, 0.0));
        assert_eq!(mean_and_p95(&mut [12.5]), (12.5, 12.5));

        let mut samples: Vec<f64> = (1..=20).map(f64::from).collect();
        samples.reverse();
        let (mean, p95) = mean_and_p95(&mut samples);
        assert!((mean - 10.5).abs() < 1e-9);
        // (19 * 0.95).round() = (18.05).round() = 18 -> value 19.0
        assert!((p95 - 19.0).abs() < 1e-9);
    }

    #[test]
    fn matches_present_ring_exact_fg_and_wraparound() {
        let freq = 10_000_000i64; // 10 MHz QPC (10_000 ticks = 1.0 ms)
        let ms = |m: i64| m * 10_000;
        let mut ring = PresentRing::default();

        // 1) Exact match (standard 1x swap chain):
        // Frame 100: title at 100ms, present at 106ms; Frame 101: title at 116ms, present at 122ms.
        ring.push(100, ms(100), ms(106));
        ring.push(101, ms(116), ms(122));

        // Frame 100 scanned out at 118ms, observed at 122.5ms while last_present = 101:
        let obs = ring.observe_stats(101, 100, ms(118), ms(122) + 5_000, freq);
        assert_eq!(obs.dxgi_queued, Some(1));
        assert!((obs.title_to_display_ms.unwrap() - 18.0).abs() < 1e-6);
        assert!((obs.present_to_display_ms.unwrap() - 12.0).abs() < 1e-6);

        // Polling again before the next VBlank returns the same PresentCount=100:
        // queue depth is still reported, but latency sample is not double-counted.
        let dup = ring.observe_stats(101, 100, ms(118), ms(123), freq);
        assert_eq!(dup.dxgi_queued, Some(1));
        assert!(dup.title_to_display_ms.is_none());

        // 2) FSR 3 / 2x FG where GetLastPresentCount jumps by +2 (101 -> 103) and
        // GetFrameStatistics samples interpolated PresentCount = 102:
        ring.push(103, ms(132), ms(138));
        let fg_obs = ring.observe_stats(103, 102, ms(145), ms(146), freq);
        assert_eq!(fg_obs.dxgi_queued, Some(1));
        assert!((fg_obs.title_to_display_ms.unwrap() - 13.0).abs() < 1e-6);
        assert!((fg_obs.present_to_display_ms.unwrap() - 7.0).abs() < 1e-6);

        // 3) Rejects pre-present SyncQPCTime (e.g. tearing stamped to preceding VBlank)
        // and stale (> 1s old) SyncQPCTime:
        ring.push(105, ms(200), ms(208));
        let pre = ring.observe_stats(105, 105, ms(205), ms(209), freq);
        assert!(pre.title_to_display_ms.is_none());
        let stale = ring.observe_stats(105, 105, ms(210), ms(1_500), freq);
        assert!(stale.title_to_display_ms.is_none());

        // 4) Handles u32 PresentCount wrap-around cleanly:
        ring.push(u32::MAX, ms(300), ms(305));
        ring.push(0, ms(316), ms(321));
        let wrap = ring.observe_stats(0, u32::MAX, ms(314), ms(322), freq);
        assert_eq!(wrap.dxgi_queued, Some(1));
        assert!((wrap.title_to_display_ms.unwrap() - 14.0).abs() < 1e-6);
    }
}
