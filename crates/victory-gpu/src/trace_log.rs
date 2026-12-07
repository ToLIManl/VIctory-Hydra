//! Root-cause event tracer (`VICTORY_TRACE=1`, default `0` = OFF with zero overhead).
//!
//! Writes structured single-line root-cause events (`T1`, `T2`, `T3`, `T4`) into
//! `logs\<session>\trace.log` (`VICTORY_TRACE_LOG_PATH`, or `trace.log` beside
//! `VICTORY_DIAG_LOG_PATH`), paired with non-blocking SwapChain event screenshots
//! throttled to at most 1 every 500 ms.

use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static START_INSTANT: OnceLock<Instant> = OnceLock::new();
static CURRENT_FRAME: AtomicU64 = AtomicU64::new(0);
static LAST_CAM_STATE_ID: AtomicU32 = AtomicU32::new(0);
static LAST_CAM_KMH_X10: AtomicU32 = AtomicU32::new(0);
static FRAME_END_HOOKS: Mutex<Vec<fn(u64)>> = Mutex::new(Vec::new());

/// Returns `true` iff `VICTORY_TRACE=1` is set for this session.
/// Single relaxed load after first call — zero overhead in normal gameplay.
#[inline]
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_TRACE").is_some_and(|v| v == "1");
        if on {
            let _ = START_INSTANT.set(Instant::now());
            let _ = sender();
        }
        on
    })
}

/// Latest presented frame index.
#[inline]
pub fn current_frame() -> u64 {
    CURRENT_FRAME.load(Ordering::Relaxed)
}

/// Updates live camera movement label (`0`=меню, `1`=стоит, `2`=идёт, `3`=едет) and `km/h`.
#[inline]
pub fn update_cam_motion(state_id: u32, speed_mps: f32) {
    LAST_CAM_STATE_ID.store(state_id, Ordering::Relaxed);
    let kmh_x10 = (speed_mps.max(0.0) * 36.0).round() as u32;
    LAST_CAM_KMH_X10.store(kmh_x10, Ordering::Relaxed);
}

/// Returns `(cam_label, speed_kmh)`.
#[inline]
pub fn cam_state_kmh() -> (&'static str, f32) {
    let label = match LAST_CAM_STATE_ID.load(Ordering::Relaxed) {
        1 => "стоит",
        2 => "идёт",
        3 => "едет",
        _ => "меню",
    };
    let kmh = LAST_CAM_KMH_X10.load(Ordering::Relaxed) as f32 * 0.1;
    (label, kmh)
}

/// Registers a per-frame summary callback invoked on `Present` when `VICTORY_TRACE=1`.
pub fn register_frame_end_hook(hook: fn(u64)) {
    let mut list = FRAME_END_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    if !list.iter().any(|&f| std::ptr::fn_addr_eq(f, hook)) {
        list.push(hook);
    }
}

/// Called from `notify_present(frame)` on every `Present`.
#[inline]
pub(crate) fn on_present(frame: u64) {
    CURRENT_FRAME.store(frame, Ordering::Relaxed);
    if !enabled() {
        return;
    }
    let hooks: Vec<fn(u64)> = FRAME_END_HOOKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    for h in hooks {
        h(frame);
    }
}

/// Elapsed milliseconds since tracer initialization.
#[inline]
pub fn elapsed_ms() -> u64 {
    START_INSTANT
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis() as u64
}

fn trace_log_path() -> PathBuf {
    if let Some(p) = std::env::var_os("VICTORY_TRACE_LOG_PATH").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(diag) = std::env::var_os("VICTORY_DIAG_LOG_PATH").filter(|s| !s.is_empty()) {
        let dp = PathBuf::from(diag);
        if let Some(parent) = dp.parent() {
            return parent.join("trace.log");
        }
    }
    PathBuf::from("victory-trace.log")
}

fn sender() -> Option<&'static SyncSender<String>> {
    static TX: OnceLock<Option<SyncSender<String>>> = OnceLock::new();
    TX.get_or_init(|| {
        let path = trace_log_path();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = match std::fs::File::create(&path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "failed to open trace.log");
                return None;
            }
        };
        tracing::info!(path = %path.display(), "VICTORY_TRACE=1 root-cause tracer active");
        let (tx, rx) = mpsc::sync_channel::<String>(16384);
        let _ = std::thread::Builder::new()
            .name("victory-trace-log".into())
            .spawn(move || {
                let mut w = BufWriter::with_capacity(64 * 1024, file);
                let _ = writeln!(
                    w,
                    "# VIctory Root-Cause Trace Log (VICTORY_TRACE=1) — T1:null-slot | T2:stale-hash/flicker | T3:stream-freeze | T4:low-mip"
                );
                let _ = w.flush();
                while let Ok(first) = rx.recv() {
                    let _ = w.write_all(first.as_bytes());
                    while let Ok(more) = rx.try_recv() {
                        let _ = w.write_all(more.as_bytes());
                    }
                    let _ = w.flush();
                }
            });
        Some(tx)
    })
    .as_ref()
}

/// Formats and enqueues one root-cause event line into `trace.log`, optionally
/// requesting a 500ms-throttled non-blocking SwapChain screenshot.
pub fn emit(tracer: &'static str, request_shot: bool, detail: String) {
    if !enabled() {
        return;
    }
    let Some(tx) = sender() else {
        return;
    };
    let ms_total = elapsed_ms();
    let hh = ms_total / 3_600_000;
    let mm = (ms_total / 60_000) % 60;
    let ss = (ms_total / 1_000) % 60;
    let mmm = ms_total % 1_000;
    let frame = current_frame();
    let (cam, kmh) = cam_state_kmh();
    let shot = if request_shot {
        crate::screenshot::request_trace_event_shot(tracer, frame)
    } else {
        None
    };
    let line = match shot {
        Some(name) => format!(
            "[+{hh:02}:{mm:02}:{ss:02}.{mmm:03}] frame={frame} cam={cam}({kmh:.1}km/h) | {tracer} | {detail} | shot={name}\n"
        ),
        None => format!(
            "[+{hh:02}:{mm:02}:{ss:02}.{mmm:03}] frame={frame} cam={cam}({kmh:.1}km/h) | {tracer} | {detail}\n"
        ),
    };
    let _ = tx.try_send(line);
}
