//! The S16 F3 performance dashboard (`VICTORY_PANEL=1` -> `Compact`, `VICTORY_PANEL=full` ->
//! `Full`, `VICTORY_PANEL=0`/unset -> `Off`; F3 cycles `Off -> Compact -> Full -> Off`, F1
//! settings menu toggles it, F7/F8 trigger hard/soft flushes) plus the always-active 1 Hz
//! `[PANEL]` structured log summary.
//!
//! Zero-FPS-impact architecture:
//! - When `Off`: `Panel::draw` performs one `Ordering::Relaxed` atomic load and
//!   returns immediately. `Panel::frame` pushes only a 4-byte `dt_us` entry into
//!   a lock-free SPSC ring (~5 ns).
//! - When `Compact` or `Full`: a dedicated background worker thread renders the
//!   multi-color RGBA pixel surface and encodes it into the swap-chain
//!   `DXGI_FORMAT` at `<= 2 Hz` (`500 ms` interval) into a double-buffered CPU
//!   slot. The submit/present thread NEVER runs CPU text/bar rasterization — it
//!   only copies a newly published revision into the upload ring (`UPLOADS = 4`)
//!   and records a single `CopyTextureRegion`.
//! - Every 1 second (even when the on-screen panel is `Off`), the background
//!   worker emits a single-line `[PANEL]` structured summary to both `diag_log`
//!   and `tracing::info!`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F3, VK_F7, VK_F8};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::font::{colours, f16_bits, glyph, known};
use super::{Host, HostList, transition};

/// How often the on-screen panel refreshes (`<= 2 Hz`).
const EVERY: Duration = Duration::from_millis(500);
/// How often the structured `[PANEL]` log line is emitted (`1 Hz`, always active).
const LOG_EVERY: Duration = Duration::from_secs(1);
/// Minimum interval between `GetAsyncKeyState` hotkey polls on the present path.
const KEY_POLL_EVERY: Duration = Duration::from_millis(25);

/// A character's dots, and with the space beside and below it.
const GLYPH: (u32, u32) = (5, 7);
const CELL: (u32, u32) = (6, 9);
/// Legacy monochrome box constants (still used by `Notice`, `UpdateBanner`, `Advisor`, `PipelineProgress` and tests).
#[cfg(test)]
const COLUMNS: u32 = 40;
#[cfg(test)]
const LINES: u32 = 14;
const RIM: u32 = 3;

#[cfg(test)]
const GRAPHS: u32 = 4;
const GRAPH: u32 = 16;
const GRAPH_GAP: u32 = 3;

/// Upload ring depth: the card reads older slots while a new frame is copied in.
const UPLOADS: usize = 4;

/// F3 display mode: `Off -> Compact -> Full -> Off`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(super) enum PanelMode {
    Off = 0,
    Compact = 1,
    Full = 2,
}

impl PanelMode {
    pub(super) const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Compact,
            2 => Self::Full,
            _ => Self::Off,
        }
    }

    pub(super) const fn next(self) -> Self {
        match self {
            Self::Off => Self::Compact,
            Self::Compact => Self::Full,
            Self::Full => Self::Off,
        }
    }

    /// Parses the `VICTORY_PANEL` env value into the startup mode:
    /// - unset / `""` / `"0"` / `"off"` / `"false"` -> [`PanelMode::Off`]
    /// - `"1"` / `"on"` / `"true"` / `"compact"` -> [`PanelMode::Compact`]
    /// - `"full"` -> [`PanelMode::Full`]
    pub(super) fn parse_env(raw: Option<&str>) -> Self {
        let Some(v) = raw else {
            return Self::Off;
        };
        let t = v.trim();
        if t.eq_ignore_ascii_case("full") {
            Self::Full
        } else {
            let on = t == "1"
                || t.eq_ignore_ascii_case("on")
                || t.eq_ignore_ascii_case("true")
                || t.eq_ignore_ascii_case("compact");
            Self::initial(on)
        }
    }

    /// Startup mode from a boolean switch: `Compact` when `VICTORY_PANEL=1`, `Off` when `0`.
    pub(super) const fn initial(env_on: bool) -> Self {
        if env_on { Self::Compact } else { Self::Off }
    }

    pub(super) const fn is_visible(self) -> bool {
        !matches!(self, Self::Off)
    }
}

fn initial_mode() -> PanelMode {
    static INIT: OnceLock<PanelMode> = OnceLock::new();
    *INIT.get_or_init(|| {
        let raw = std::env::var("VICTORY_PANEL").ok();
        PanelMode::parse_env(raw.as_deref())
    })
}

/// Whether the panel is shown now (kept synchronized with [`mode_slot`] for
/// `host::menu` settings-menu compatibility).
pub(super) fn shown() -> &'static AtomicBool {
    static SHOWN: OnceLock<AtomicBool> = OnceLock::new();
    SHOWN.get_or_init(|| AtomicBool::new(initial_mode().is_visible()))
}

fn mode_slot() -> &'static AtomicU8 {
    static MODE: OnceLock<AtomicU8> = OnceLock::new();
    MODE.get_or_init(|| AtomicU8::new(initial_mode() as u8))
}

/// Current F3 mode, reconciling external toggles written to [`shown()`] by the F1 settings menu.
#[inline]
pub(super) fn current_mode() -> PanelMode {
    let raw = PanelMode::from_u8(mode_slot().load(Ordering::Relaxed));
    let is_shown = shown().load(Ordering::Relaxed);
    match (raw, is_shown) {
        (PanelMode::Off, true) => {
            mode_slot().store(PanelMode::Compact as u8, Ordering::Relaxed);
            PanelMode::Compact
        }
        (PanelMode::Compact | PanelMode::Full, false) => {
            mode_slot().store(PanelMode::Off as u8, Ordering::Relaxed);
            PanelMode::Off
        }
        _ => raw,
    }
}

/// Advances F3 mode (`Off -> Compact -> Full -> Off`) and keeps [`shown()`] in sync.
fn cycle_mode() -> PanelMode {
    let next = current_mode().next();
    mode_slot().store(next as u8, Ordering::Relaxed);
    shown().store(next.is_visible(), Ordering::Relaxed);
    next
}

/// Explicitly sets F3 panel mode (`"off"`, `"compact"`, `"full"`) from Hydra IPC.
pub(crate) fn set_mode_by_name(mode: &str) -> bool {
    let parsed = match mode {
        "off" | "0" => PanelMode::Off,
        "compact" | "1" => PanelMode::Compact,
        "full" | "2" => PanelMode::Full,
        _ => return false,
    };
    mode_slot().store(parsed as u8, Ordering::Relaxed);
    shown().store(parsed.is_visible(), Ordering::Relaxed);
    true
}

/// F3 was pressed since the last call, with one of our windows in front.
fn pressed() -> bool {
    static DOWN: AtomicBool = AtomicBool::new(false);
    // SAFETY: a plain query.
    let down = unsafe { GetAsyncKeyState(i32::from(VK_F3)) } < 0;
    if DOWN.swap(down, Ordering::Relaxed) || !down {
        return false;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

/// F8 or F7 was pressed since the last call, with one of our windows in
/// front: the flush it asks for (`crate::resource::ask_flush`).
fn flush_pressed() -> Option<u8> {
    static DOWN: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    let mut asked = None;
    let keys = [
        (VK_F8, crate::resource::FLUSH_SOFT),
        (VK_F7, crate::resource::FLUSH_HARD),
    ];
    for (was, (key, kind)) in DOWN.iter().zip(keys) {
        // SAFETY: a plain query.
        let down = unsafe { GetAsyncKeyState(i32::from(key)) } < 0;
        if !was.swap(down, Ordering::Relaxed) && down {
            asked = Some(kind);
        }
    }
    let kind = asked?;
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    (process == std::process::id()).then_some(kind)
}

/// A monochrome box's characters in a line, and lines (`Notice`, `UpdateBanner`, `Advisor`, `PipelineProgress`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Shape {
    columns: u32,
    lines: u32,
    graphs: u32,
}

#[cfg(test)]
const PANEL: Shape = Shape { columns: COLUMNS, lines: LINES, graphs: GRAPHS };

/// The box's size in pixels, a dot being `scale` of them each way.
const fn size(shape: Shape, scale: u32) -> (u32, u32) {
    (
        (shape.columns * CELL.0 + 2 * RIM) * scale,
        (shape.lines * CELL.1 + shape.graphs * (GRAPH + GRAPH_GAP) + 2 * RIM) * scale,
    )
}

/// Pixels to a dot for a picture that high.
fn scale(height: u32) -> u32 {
    (height / 540).max(1)
}

/// Adaptive integer scale for our S16 dashboard so `logical_h * scale <= screen_h` (min 1).
fn panel_scale(screen_h: u32, logical_h: u32) -> u32 {
    let base = (screen_h / 540).max(1);
    let max_fit = (screen_h / logical_h.max(1)).max(1);
    base.min(max_fit).max(1)
}

/// Whether a dot of the picture of `lines` and `graphs` is white.
fn lit(lines: &[String], graphs: &[Vec<f32>], shape: Shape, x: u32, y: u32) -> bool {
    let (Some(x), Some(y)) = (x.checked_sub(RIM), y.checked_sub(RIM)) else {
        return false;
    };
    if let Some(below) = y.checked_sub(shape.lines * CELL.1) {
        return graph_lit(graphs, shape, x, below);
    }
    if x % CELL.0 >= GLYPH.0 || y % CELL.1 >= GLYPH.1 || x / CELL.0 >= shape.columns {
        return false;
    }
    let Some(&c) = lines.get((y / CELL.1) as usize).and_then(|l| l.as_bytes().get((x / CELL.0) as usize)) else {
        return false;
    };
    (glyph(c.to_ascii_uppercase())[(y % CELL.1) as usize] >> (GLYPH.0 - 1 - x % CELL.0)) & 1 != 0
}

/// Whether a dot `below` the lines, `x` across, is white.
fn graph_lit(graphs: &[Vec<f32>], shape: Shape, x: u32, below: u32) -> bool {
    let (i, within) = ((below / (GRAPH + GRAPH_GAP)) as usize, below % (GRAPH + GRAPH_GAP));
    let width = shape.columns * CELL.0;
    if i >= shape.graphs as usize || within >= GRAPH || x >= width {
        return false;
    }
    if within == GRAPH - 1 {
        return x.is_multiple_of(2);
    }
    let Some(samples) = graphs.get(i) else {
        return false;
    };
    let back = (width - 1 - x) as usize;
    let Some(&value) = samples.len().checked_sub(1 + back).and_then(|k| samples.get(k)) else {
        return false;
    };
    let high = (value.clamp(0.0, 1.0) * (GRAPH - 1) as f32).round() as u32;
    within + high >= GRAPH - 1
}

/// The monochrome box as rows of `pitch` bytes (used by `Notice`, `UpdateBanner`, `Advisor`, `PipelineProgress`).
fn painted(lines: &[String], graphs: &[Vec<f32>], shape: Shape, scale: u32, colours: [&[u8]; 2], pitch: usize) -> Vec<u8> {
    let (width, height) = size(shape, scale);
    let bytes = colours[0].len();
    let mut out = vec![0; pitch * height as usize];
    for y in 0..height / scale {
        let top = pitch * (y * scale) as usize;
        for x in 0..width / scale {
            let colour = colours[usize::from(lit(lines, graphs, shape, x, y))];
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * bytes;
                out[at..at + bytes].copy_from_slice(colour);
            }
        }
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    out
}

/// The counters read for `Advisor` (kept intact).
#[derive(Clone, Copy, Default)]
struct Counters([u64; COUNTERS]);

const COUNTERS: usize = 11;

impl Counters {
    fn now() -> Counters {
        use super::{CARD_CLOCK_US, COPY_BACK, PREPARING};
        #[cfg(feature = "diagnostics")]
        let recording = crate::copystat::peek(crate::copystat::C::RecordNs);
        #[cfg(not(feature = "diagnostics"))]
        let recording = 0;
        let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
        Counters([
            super::worked(),
            get(&CARD_CLOCK_US[0]),
            get(&CARD_CLOCK_US[1]),
            get(&CARD_CLOCK_US[2]),
            get(&PREPARING[3]),
            get(&COPY_BACK[0]),
            get(&COPY_BACK[1]),
            get(&crate::shadow::CARD_STATS[0]),
            crate::draw::dropped_now(),
            recording,
            crate::draw::drawn(),
        ])
    }

    fn since(self, before: Counters, frames: f64) -> [f64; COUNTERS] {
        let mut out = [0.0; COUNTERS];
        for (i, out) in out.iter_mut().enumerate() {
            let (was, is) = (before.0[i], self.0[i]);
            *out = if is >= was { is - was } else { is } as f64 / frames;
        }
        out
    }
}

/// The process's memory in bytes: working set (resident) and private committed.
pub(super) fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

/// The PC's memory in bytes: physical free, physical total, and commit remaining.
fn pc_memory() -> (u64, u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullTotalPhys, m.ullAvailPageFile)
}

/// CPU time in 100 ns units: process (kernel+user), system idle, system total.
fn cpu_times() -> (u64, u64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (z(), z(), z(), z());
    // SAFETY: our own process; room for the answers.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    let (mut idle, mut sys_kernel, mut sys_user) = (z(), z(), z());
    // SAFETY: room for the answers.
    unsafe { GetSystemTimes(&mut idle, &mut sys_kernel, &mut sys_user) };
    (t(kernel) + t(user), t(idle), t(sys_kernel) + t(sys_user))
}

/// The game's and the PC's CPU use in percent between two [`cpu_times`]
/// `seconds` apart on `cores` logical processors.
fn cpu_percent(before: (u64, u64, u64), now: (u64, u64, u64), seconds: f64, cores: f64) -> (f64, f64) {
    let ours = now.0.saturating_sub(before.0) as f64 / 1e7;
    let game = 100.0 * ours / (seconds * cores).max(1e-9);
    let (idle, all) = (now.1.saturating_sub(before.1) as f64, now.2.saturating_sub(before.2) as f64);
    let pc = if all > 0.0 { 100.0 * (all - idle) / all } else { 0.0 };
    (game.clamp(0.0, 100.0), pc.clamp(0.0, 100.0))
}

#[cfg(test)]
#[derive(Clone, Copy, Default)]
struct Pc {
    cpu_game: f64,
    cpu_pc: f64,
    free: u64,
    total: u64,
    commit_left: u64,
}

#[cfg(test)]
fn pc_lines(pc: Pc) -> [String; 2] {
    let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
    [
        format!("CPU GAME {:.0}%  PC {:.0}%", pc.cpu_game, pc.cpu_pc),
        format!("FREE RAM {:.1}/{:.0} GB  COMMIT LEFT {:.1}", gb(pc.free), gb(pc.total), gb(pc.commit_left)),
    ]
}

#[cfg(test)]
const LEGEND: &str = "GRAPHS 2 MIN: FPS/60 CPU RAM/PC VRAM";

#[cfg(test)]
fn generated(fps: f64, reading: crate::streamline::FramegenReading) -> String {
    use crate::streamline::FramegenReading;
    match reading {
        FramegenReading::Off => "FRAME GEN OFF".to_owned(),
        FramegenReading::Dlss(None) => "FRAME GEN ON  WAITING FOR PRESENT".to_owned(),
        FramegenReading::Dlss(Some(per)) => {
            format!("FRAME GEN ON {per}X  SHOWN {:.1} FPS", fps * f64::from(per))
        }
        FramegenReading::Fsr => "FSR 3 FRAME GEN ON  TARGET 2X".to_owned(),
    }
}

#[cfg(test)]
fn upscaler(dlss: Option<(&str, Option<char>)>) -> String {
    match dlss {
        Some((mode, Some(preset))) => format!("DLSS {mode}  PRESET {preset}").to_uppercase(),
        Some((mode, None)) => format!("DLSS {mode}").to_uppercase(),
        None => "DLSS OFF  THE TITLE UPSCALES".to_owned(),
    }
}

// ============================================================================
// S16 Multi-Color Pixel Format Encoder, Frame History, Bar Math & Dashboard
// ============================================================================

/// Consistent color palette (one color = one entity across bars, legends, and blocks).
mod pal {
    pub const BG: u32 = 0x121418;
    pub const BG_HEADER: u32 = 0x181C24;
    pub const BG_TRACK: u32 = 0x202632;
    pub const BORDER: u32 = 0x2A303C;
    pub const DIVIDER: u32 = 0x252B36;
    pub const GUIDE: u32 = 0x303848;

    pub const TEXT_BRIGHT: u32 = 0xF1F5F9;
    pub const TEXT_LABEL: u32 = 0x94A3B8;
    pub const TEXT_DIM: u32 = 0x64748B;
    pub const SECTION_HDR: u32 = 0x7DD3FC;

    // Severity (used ONLY for thresholds / status badges)
    pub const OK_GREEN: u32 = 0x4ADE80;
    pub const WARN_YELLOW: u32 = 0xFACC15;
    pub const CRIT_RED: u32 = 0xF87171;

    // Consistent entity colors across VRAM, RAM, CPU, GPU bars & legends
    pub const TEXTURES: u32 = 0xFB923C;   // orange
    pub const STREAMED: u32 = 0x38BDF8;   // sky blue
    pub const GEOMETRY: u32 = 0xA78BFA;   // violet
    pub const COPIES: u32 = 0x4ADE80;     // emerald
    pub const FED_HEAP: u32 = 0xFACC15;   // amber
    pub const RAY_TRACING: u32 = 0xF43F5E;// rose
    pub const OTHER_POOL: u32 = 0x2DD4BF; // teal
    pub const HEAPS_FREE: u32 = 0x94A3B8; // light slate (FREEH)
    pub const UNACCOUNTED: u32 = 0x64748B;// slate (DRV / PC_OTH)
    pub const AUDIO: u32 = 0xF472B6;      // pink (APU audio heap)
    pub const FREE: u32 = 0x333B4A;       // muted gray

    pub const CPU_GAME: u32 = 0x38BDF8;   // sky blue
    pub const CPU_RECORD: u32 = 0xA78BFA; // violet
    pub const CPU_THIN: u32 = 0x2DD4BF;   // teal
    pub const CPU_TEX: u32 = 0x34D399;    // mint green
    pub const CPU_PREP: u32 = 0xFB923C;   // orange
    pub const CPU_COPY: u32 = 0xFACC15;   // amber
    pub const CPU_WAIT: u32 = 0xF43F5E;   // rose

    pub const GPU_BUSY: u32 = 0x4ADE80;   // emerald (TITLE / BUSY)
    pub const GPU_PRELUDE: u32 = 0xC084FC;// purple (PREL)
    pub const GPU_SYNC: u32 = 0xFB923C;   // orange
    pub const GPU_CHECK: u32 = 0xFACC15;  // amber

    // Per-pass GPU breakdown colors (consistent across bar, legend, and GPU block)
    pub const PASS_SHADOW: u32 = 0xA78BFA;  // violet
    pub const PASS_GBUFFER: u32 = 0x38BDF8; // sky blue
    pub const PASS_LIGHT: u32 = 0xFACC15;   // amber
    pub const PASS_WATER: u32 = 0x2DD4BF;   // teal
    pub const PASS_POST: u32 = 0xFB923C;    // orange
    pub const PASS_DLSS: u32 = 0x4ADE80;    // emerald
    pub const PASS_UI: u32 = 0xF472B6;      // pink
    pub const PASS_OTHER: u32 = 0x94A3B8;   // light slate
}

/// Bytes per pixel for supported swap-chain backbuffer formats.
pub(super) fn panel_bpp(format: DXGI_FORMAT) -> Option<usize> {
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM
        | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
        | DXGI_FORMAT_B8G8R8A8_UNORM
        | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB
        | DXGI_FORMAT_R10G10B10A2_UNORM => Some(4),
        DXGI_FORMAT_R16G16B16A16_FLOAT => Some(8),
        _ => None,
    }
}

/// Packs one opaque `0xRRGGBB` pixel into `format` (`RGBA8*`, `BGRA8*`, `RGB10A2`, `RGBA16F`).
pub(super) fn pack_pixel(format: DXGI_FORMAT, rgb: u32) -> Option<([u8; 8], usize)> {
    let (r, g, b) = (((rgb >> 16) & 0xFF) as u8, ((rgb >> 8) & 0xFF) as u8, (rgb & 0xFF) as u8);
    let mut out = [0u8; 8];
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => {
            out[..4].copy_from_slice(&[r, g, b, 0xFF]);
            Some((out, 4))
        }
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => {
            out[..4].copy_from_slice(&[b, g, r, 0xFF]);
            Some((out, 4))
        }
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let ten = |v: u8| (u32::from(v) * 1023 + 127) / 255;
            let word = ten(r) | (ten(g) << 10) | (ten(b) << 20) | (3 << 30);
            out[..4].copy_from_slice(&word.to_le_bytes());
            Some((out, 4))
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            for (i, v) in [r, g, b].into_iter().enumerate() {
                let half = f16_bits(f32::from(v) / 255.0);
                out[i * 2..i * 2 + 2].copy_from_slice(&half.to_le_bytes());
            }
            out[6..8].copy_from_slice(&0x3C00u16.to_le_bytes());
            Some((out, 8))
        }
        _ => None,
    }
}

/// Rolling 60-second frame-time window for 1% low, 0.1% low, longest, stutters, and sparkline.
const WINDOW_MS: f64 = 60_000.0;
const RATE_WINDOW_MS: f64 = 1_000.0;
const MAX_FRAME_SAMPLES: usize = 16_384;
const GRAPH_BARS: usize = 172;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct FrameMetrics {
    pub sample_count: usize,
    pub avg_fps: f64,
    pub avg_ms: f64,
    pub low_1pct_ms: f64,
    pub low_1pct_fps: f64,
    pub low_01pct_ms: f64,
    pub low_01pct_fps: f64,
    pub longest_ms: f64,
    pub stutters_50: u32,
    pub stutters_100: u32,
}

#[derive(Default)]
pub(super) struct FrameHistory {
    samples: VecDeque<f32>,
    total_ms: f64,
}

impl FrameHistory {
    pub(super) fn new() -> Self {
        Self {
            samples: VecDeque::with_capacity(2048),
            total_ms: 0.0,
        }
    }

    pub(super) fn push(&mut self, dt_ms: f32) {
        if !dt_ms.is_finite() || dt_ms <= 0.0 {
            return;
        }
        let clamped = dt_ms.min(10_000.0);
        self.samples.push_back(clamped);
        self.total_ms += f64::from(clamped);
        while self.samples.len() > MAX_FRAME_SAMPLES
            || (self.samples.len() > 1 && self.total_ms - f64::from(self.samples[0]) >= WINDOW_MS)
        {
            if let Some(old) = self.samples.pop_front() {
                self.total_ms = (self.total_ms - f64::from(old)).max(0.0);
            }
        }
    }

    pub(super) fn recent_bars(&self, count: usize) -> Vec<f32> {
        let len = self.samples.len();
        let skip = len.saturating_sub(count);
        self.samples.iter().skip(skip).copied().collect()
    }

    pub(super) fn metrics(&self) -> FrameMetrics {
        if self.samples.is_empty() {
            return FrameMetrics::default();
        }
        let (mut rate_n, mut rate_sum) = (0usize, 0.0f64);
        for &ms in self.samples.iter().rev() {
            if rate_sum >= RATE_WINDOW_MS && rate_n > 0 {
                break;
            }
            rate_n += 1;
            rate_sum += f64::from(ms);
        }
        let avg_ms = if rate_n > 0 { rate_sum / rate_n as f64 } else { 0.0 };
        let avg_fps = if avg_ms > 0.0 { 1000.0 / avg_ms } else { 0.0 };

        let mut sorted: Vec<f32> = Vec::with_capacity(self.samples.len());
        let mut stutters_50 = 0u32;
        let mut stutters_100 = 0u32;
        for &ms in &self.samples {
            if ms > 50.0 {
                stutters_50 += 1;
            }
            if ms > 100.0 {
                stutters_100 += 1;
            }
            sorted.push(ms);
        }
        sorted.sort_unstable_by(|a, b| b.total_cmp(a));
        let longest_ms = f64::from(sorted[0]);
        let slow_mean = |share: f64| -> f64 {
            let k = ((sorted.len() as f64 * share).ceil() as usize).clamp(1, sorted.len());
            let sum: f64 = sorted[..k].iter().map(|&v| f64::from(v)).sum();
            sum / k as f64
        };
        let low_1pct_ms = slow_mean(0.01);
        let low_01pct_ms = slow_mean(0.001);
        FrameMetrics {
            sample_count: sorted.len(),
            avg_fps,
            avg_ms,
            low_1pct_ms,
            low_1pct_fps: if low_1pct_ms > 0.0 { 1000.0 / low_1pct_ms } else { 0.0 },
            low_01pct_ms,
            low_01pct_fps: if low_01pct_ms > 0.0 { 1000.0 / low_01pct_ms } else { 0.0 },
            longest_ms,
            stutters_50,
            stutters_100,
        }
    }
}

/// A segment in a horizontal stacked breakdown bar.
#[derive(Clone, Copy, Debug)]
struct BarSeg {
    name: &'static str,
    value: f64,
    color: u32,
}

/// Allocates integer pixel widths for `segments` inside `bar_width` against `total_scale`.
/// Guarantees:
/// - Never panics on `bar_width == 0`, zero/negative/NaN/infinite inputs, or overflow.
/// - Sum of returned widths is always `<= bar_width`.
/// - When positive finite segment values sum to `>= total_scale`, sum of widths equals `bar_width`.
pub(super) fn allocate_bar_segments(bar_width: u32, total_scale: f64, values: &[f64]) -> Vec<u32> {
    let n = values.len();
    if n == 0 || bar_width == 0 || !total_scale.is_finite() || total_scale <= 0.0 {
        return vec![0; n];
    }
    let clean: Vec<f64> = values
        .iter()
        .map(|&v| if v.is_finite() && v > 0.0 { v } else { 0.0 })
        .collect();
    let sum: f64 = clean.iter().sum();
    if sum <= 0.0 {
        return vec![0; n];
    }
    let denom = total_scale.max(sum);
    let target_total = ((sum / denom) * f64::from(bar_width))
        .round()
        .clamp(0.0, f64::from(bar_width)) as u32;

    let mut widths = vec![0u32; n];
    let mut fracs: Vec<(usize, f64)> = Vec::with_capacity(n);
    let mut used = 0u32;
    for (i, &v) in clean.iter().enumerate() {
        let exact = (v / denom) * f64::from(bar_width);
        let floor_px = exact.floor().clamp(0.0, f64::from(bar_width)) as u32;
        widths[i] = floor_px;
        used = used.saturating_add(floor_px);
        fracs.push((i, exact - f64::from(floor_px)));
    }
    if used < target_total {
        let mut remain = target_total - used;
        fracs.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (i, _) in fracs {
            if remain == 0 {
                break;
            }
            if clean[i] > 0.0 {
                widths[i] += 1;
                remain -= 1;
            }
        }
    } else if used > bar_width {
        let mut excess = used - bar_width;
        for w in widths.iter_mut().rev() {
            let take = (*w).min(excess);
            *w -= take;
            excess -= take;
            if excess == 0 {
                break;
            }
        }
    }
    widths
}

/// Concise bottleneck tag (`LIMIT: ...`) with severity color.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LimitTag {
    text: String,
    color: u32,
}

fn compute_limit_tag(s: &PanelSnapshot) -> LimitTag {
    let cap = s.fps_cap;
    let capped = cap > 0.0 && s.frames.avg_fps >= cap * 0.95;
    let vram_pct = if s.vram_budget > 0 {
        s.vram_used as f64 * 100.0 / s.vram_budget as f64
    } else {
        0.0
    };
    let gpu_bound = s.gpu_busy_pct >= 85.0 || (s.frames.avg_ms > 0.0 && s.gpu_wait_ms >= s.frames.avg_ms * 0.25);

    if s.pso_compiling > 0 {
        LimitTag {
            text: format!("LIMIT: SHADERS ({})", s.pso_compiling),
            color: pal::WARN_YELLOW,
        }
    } else if vram_pct >= 97.0 {
        LimitTag {
            text: format!("LIMIT: VRAM FULL ({vram_pct:.0}%)"),
            color: pal::CRIT_RED,
        }
    } else if capped {
        LimitTag {
            text: format!("LIMIT: CAP ({cap:.0} FPS)"),
            color: pal::OK_GREEN,
        }
    } else if gpu_bound {
        LimitTag {
            text: format!("LIMIT: GPU ({:.0}%)", s.gpu_busy_pct),
            color: if vram_pct >= 90.0 { pal::WARN_YELLOW } else { pal::OK_GREEN },
        }
    } else if s.frames.avg_ms > 0.0 {
        LimitTag {
            text: format!("LIMIT: CPU (IDLE {:.0}MS)", s.gpu_idle_ms),
            color: pal::WARN_YELLOW,
        }
    } else {
        LimitTag {
            text: "LIMIT: WARMING UP".to_owned(),
            color: pal::TEXT_DIM,
        }
    }
}

/// Complete telemetry snapshot consumed by the CPU rasterizer and 1 Hz `[PANEL]` logger.
#[derive(Clone, Debug, Default)]
pub(super) struct PanelSnapshot {
    pub frames: FrameMetrics,
    pub recent_ms: Vec<f32>,
    pub fps_cap: f64,
    pub fg_multiplier: u32,
    pub fg_label: String,
    pub upscaler_label: String,
    pub rt_label: &'static str,

    // Memory (bytes)
    pub vram_used: u64,
    pub vram_kept_limit: u64,
    pub vram_budget: u64,
    pub shared_used: u64,
    pub shared_budget: u64,
    pub proc_ws: u64,
    pub proc_commit: u64,
    pub pc_free: u64,
    pub pc_total: u64,
    pub pc_commit_left: u64,

    // hostmem VRAM pools (bytes, Card place)
    pub pool_textures: u64,
    pub pool_streamed: u64,
    pub pool_geometry: u64,
    pub pool_copies: u64,
    pub pool_fed_heap: u64,
    pub pool_rt: u64,
    pub pool_bind: u64,
    pub pool_other: u64,
    pub heaps_free: u64,
    pub vram_unaccounted: u64,
    // hostmem PC pools (bytes, Pc place) + APU audio heap
    pub pc_pool_copies: u64,
    pub pc_pool_upload_rb: u64,
    pub audio_heap_bytes: u64,

    // GPU
    pub gpu_busy_pct: f64,
    pub gpu_busy_ms: f64,
    pub gpu_idle_ms: f64,
    pub gpu_wait_ms: f64,
    pub gpu_passes: Option<(f64, f64, f64)>, // (lists_ms, sync_ms, check_ms)
    pub gpu_prelude_ms: f64,
    pub gpu_pass_breakdown: Option<crate::panel_stats::GpuPassBreakdown>,
    pub upload_mb_f: f64,
    pub copy_back_mb_f: f64,
    pub pcie_mb_s: f64,
    pub pcie_is_nvml: bool,

    // CPU
    pub cpu_game_pct: f64,
    pub cpu_pc_pct: f64,
    pub prep_ms: f64,
    pub texture_ms: f64,
    pub copy_ms: f64,
    pub copy_back_ms: f64,
    pub thin_ms: f64,
    pub thin_calls: f64,
    pub thin_threads: u32,
    pub record_ms: f64,
    pub rec_threads: u32,
    pub thin_on: bool,
    pub in_flight: usize,
    pub draws: f64,

    // Streaming & PSOs
    pub pso_total: u64,
    pub pso_compiling: u64,
    pub dropped_draws: f64,
    pub stream_reqs: u64,
    pub stream_mb: f64,
    pub tex_due: u64,
    pub tex_waiting: u64,

    // Modules (`VICTORY_LS_*` & friends)
    pub ls_heapfeed_on: bool,
    pub ls_heapfeed_mb_f: f64,
    pub ls_texevents_on: bool,
    pub ls_texevents_managed: u64,
    pub ls_texevents_dirty: u64,
    pub ls_finals_on: bool,
    pub ls_finals_hits: u64,
    pub ls_slotfree_on: bool,
    pub ls_slotfree_waiting: u64,
    pub ls_made_on: bool,
    pub ls_made_allocs_f: f64,

    // Input Latency & Reflex
    pub lat_valid: bool,
    pub lat_ttp_ms: f64,
    pub lat_gpu_ms: f64,
    pub lat_disp_ms: f64,
    pub reflex_on: bool,

    // Self-cost & optional RAGE watches
    pub panel_cost_us: f64,
    pub rage_watches: Vec<String>,
}

fn fmt_gb_short(bytes: u64) -> String {
    let gb = bytes as f64 / (1u64 << 30) as f64;
    if bytes >= (1u64 << 30) {
        format!("{gb:.1}G")
    } else {
        format!("{}M", bytes >> 20)
    }
}

fn fmt_ms_short(ms: f64) -> String {
    if ms >= 99.95 {
        format!("{ms:>4.0}M")
    } else {
        format!("{ms:>4.1}M")
    }
}

/// Computes RAM category bytes `(title_copy, strm_up_rb, audio, ours, pc_oth, pc_free)`.
fn ram_category_bytes(s: &PanelSnapshot) -> (u64, u64, u64, u64, u64, u64) {
    let known_proc = s
        .pc_pool_copies
        .saturating_add(s.pc_pool_upload_rb)
        .saturating_add(s.audio_heap_bytes);
    let proc_total = s.proc_ws.max(s.proc_commit).max(known_proc);
    let title_copy = s.pc_pool_copies.min(proc_total);
    let rem1 = proc_total.saturating_sub(title_copy);
    let strm_up_rb = s.pc_pool_upload_rb.min(rem1);
    let rem2 = rem1.saturating_sub(strm_up_rb);
    let audio = s.audio_heap_bytes.min(rem2);
    let ours = rem2.saturating_sub(audio);
    let pc_used = s.pc_total.saturating_sub(s.pc_free);
    let pc_oth = pc_used.saturating_sub(proc_total);
    (title_copy, strm_up_rb, audio, ours, pc_oth, s.pc_free)
}

/// Formats the always-active 1 Hz `[PANEL]` structured log summary line.
pub(super) fn format_panel_log_line(s: &PanelSnapshot) -> String {
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    let copy_total = s.upload_mb_f + s.copy_back_mb_f;
    let mut ls_parts: Vec<String> = Vec::new();
    if s.ls_heapfeed_on {
        ls_parts.push(format!("hf={:.1}MB/f", s.ls_heapfeed_mb_f));
    }
    if s.ls_texevents_on {
        ls_parts.push(format!("te={}/{}", s.ls_texevents_managed, s.ls_texevents_dirty));
    }
    if s.ls_finals_on {
        ls_parts.push(format!("fin={}", s.ls_finals_hits));
    }
    if s.ls_slotfree_on {
        ls_parts.push(format!("sf={}w", s.ls_slotfree_waiting));
    }
    if s.ls_made_on {
        ls_parts.push(format!("made={:.1}/f", s.ls_made_allocs_f));
    }
    let ls = if ls_parts.is_empty() {
        "none".to_owned()
    } else {
        ls_parts.join(",")
    };
    let lat = if s.lat_valid {
        format!(
            "{:.1}/{:.1}/{:.1}ms(rfx={})",
            s.lat_ttp_ms,
            s.lat_gpu_ms,
            s.lat_disp_ms,
            if s.reflex_on { "on" } else { "off" }
        )
    } else {
        format!("n/a(rfx={})", if s.reflex_on { "on" } else { "off" })
    };
    let gpu_p = if let Some(bd) = s.gpu_pass_breakdown {
        format!(
            "sh:{:.1},gb:{:.1},lt:{:.1},wt:{:.1},po:{:.1},dl:{:.1},ui:{:.1},ot:{:.1},pr:{:.1},bv:{:.1}",
            bd.passes[0],
            bd.passes[1],
            bd.passes[2],
            bd.passes[3],
            bd.passes[4],
            bd.passes[5],
            bd.passes[6],
            bd.passes[7],
            bd.prelude_ms,
            bd.bvh_ms,
        )
    } else if let Some((lists, sync, check)) = s.gpu_passes {
        format!(
            "title:{:.1},prel:{:.1},sync:{:.1},chk:{:.1}",
            lists, s.gpu_prelude_ms, sync, check
        )
    } else {
        "none".to_owned()
    };
    let mut vram_items = [
        ("tex", s.pool_textures),
        ("strm", s.pool_streamed),
        ("geom", s.pool_geometry),
        ("copy", s.pool_copies),
        ("heap", s.pool_fed_heap),
        ("rt", s.pool_rt),
        ("our", s.pool_bind.saturating_add(s.pool_other)),
        ("freeh", s.heaps_free),
        ("drv", s.vram_unaccounted),
    ];
    vram_items.sort_by(|a, b| b.1.cmp(&a.1));
    let vram_parts: Vec<String> = vram_items
        .into_iter()
        .filter(|&(_, b)| b > 0)
        .map(|(k, b)| format!("{k}:{}M", b >> 20))
        .collect();
    let vram_cat = if vram_parts.is_empty() {
        "none".to_owned()
    } else {
        vram_parts.join(",")
    };
    let (rc_copy, rc_uprb, rc_aud, rc_ours, rc_pc_oth, rc_free) = ram_category_bytes(s);
    let ram_cat = format!(
        "copy:{}M,up_rb:{}M,audio:{}M,ours:{}M,pc_oth:{}M,free:{}M",
        rc_copy >> 20,
        rc_uprb >> 20,
        rc_aud >> 20,
        rc_ours >> 20,
        rc_pc_oth >> 20,
        rc_free >> 20,
    );
    format!(
        "fps={:.1} ms={:.1} low1={:.1}({:.1}ms) low01={:.1}({:.1}ms) stut50={} stut100={} \
         vram={:.2}/{:.2}/{:.2}GB ram={:.2}/{:.1}GB gpu={:.0}%({:.1}ms) gpu_p={} \
         vram_cat={} ram_cat={} copy={:.1}MB/f({:.0}MB/s) \
         prep={:.1}ms thin={:.1}ms({:.0}) pso={}/{} drop={:.1} lat={} ls={} panel={:.0}us",
        s.frames.avg_fps,
        s.frames.avg_ms,
        s.frames.low_1pct_fps,
        s.frames.low_1pct_ms,
        s.frames.low_01pct_fps,
        s.frames.low_01pct_ms,
        s.frames.stutters_50,
        s.frames.stutters_100,
        gb(s.vram_used),
        gb(s.vram_kept_limit),
        gb(s.vram_budget),
        gb(s.proc_commit),
        gb(s.pc_total),
        s.gpu_busy_pct,
        s.gpu_busy_ms,
        gpu_p,
        vram_cat,
        ram_cat,
        copy_total,
        s.pcie_mb_s,
        s.prep_ms,
        s.thin_ms,
        s.thin_calls,
        s.pso_total,
        s.pso_compiling,
        s.dropped_draws,
        lat,
        ls,
        s.panel_cost_us,
    )
}

/// Multi-color RGB pixel surface rendered on the background CPU thread.
pub(super) struct Surface {
    pub(super) w: u32,
    pub(super) h: u32,
    px: Vec<u32>,
    pub(super) missing_glyphs: u32,
}

impl Surface {
    pub(super) fn new(w: u32, h: u32) -> Self {
        Self {
            w,
            h,
            px: vec![pal::BG; (w as usize) * (h as usize)],
            missing_glyphs: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn pixel(&self, x: u32, y: u32) -> Option<u32> {
        (x < self.w && y < self.h).then(|| self.px[y as usize * self.w as usize + x as usize])
    }

    #[inline]
    fn dot(&mut self, x: i32, y: i32, c: u32) {
        if x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h {
            self.px[y as usize * self.w as usize + x as usize] = c;
        }
    }

    fn fill(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w as i32);
        let y1 = (y + h).min(self.h as i32);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        for yy in y0..y1 {
            let row = yy as usize * self.w as usize;
            self.px[row + x0 as usize..row + x1 as usize].fill(c);
        }
    }

    fn border(&mut self, x: i32, y: i32, w: i32, h: i32, c: u32) {
        self.fill(x, y, w, 1, c);
        self.fill(x, y + h - 1, w, 1, c);
        self.fill(x, y, 1, h, c);
        self.fill(x + w - 1, y, 1, h, c);
    }

    fn hline(&mut self, x: i32, y: i32, w: i32, c: u32) {
        self.fill(x, y, w, 1, c);
    }

    fn text_width(s: &str) -> i32 {
        (s.chars().count() as i32 * 6 - 1).max(0)
    }

    fn text(&mut self, x: i32, y: i32, s: &str, c: u32) -> i32 {
        let mut at = x;
        for ch in s.chars() {
            let byte = if ch.is_ascii() { ch as u8 } else { b'?' };
            if byte != b' ' && !known(byte) {
                self.missing_glyphs += 1;
            }
            let rows = glyph(byte.to_ascii_uppercase());
            for (dy, bits) in rows.into_iter().enumerate() {
                for dx in 0..5 {
                    if (bits >> (4 - dx)) & 1 != 0 {
                        self.dot(at + dx, y + dy as i32, c);
                    }
                }
            }
            at += 6;
        }
        at
    }

    fn text_right(&mut self, right_x: i32, y: i32, s: &str, c: u32) {
        let w = Self::text_width(s);
        self.text(right_x - w, y, s, c);
    }

    /// 2x scaled crisp glyphs (10x14 px per char, 12 px advance) for the big FPS header.
    fn text_2x(&mut self, x: i32, y: i32, s: &str, c: u32) -> i32 {
        let mut at = x;
        for ch in s.chars() {
            let byte = if ch.is_ascii() { ch as u8 } else { b'?' };
            if byte != b' ' && !known(byte) {
                self.missing_glyphs += 1;
            }
            let rows = glyph(byte.to_ascii_uppercase());
            for (dy, bits) in rows.into_iter().enumerate() {
                for dx in 0..5 {
                    if (bits >> (4 - dx)) & 1 != 0 {
                        self.fill(at + dx * 2, y + dy as i32 * 2, 2, 2, c);
                    }
                }
            }
            at += 12;
        }
        at
    }

    /// Draws a horizontal segmented breakdown bar + optional vertical mark (e.g. target/budget)
    /// + single-line colored legend underneath (`[swatch] NAME VAL PCT%`).
    fn draw_bar_with_legend(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        title: &str,
        right_label: &str,
        right_color: u32,
        total_scale: f64,
        mark_ratio: Option<f64>,
        segs: &[BarSeg],
        val_fmt: impl Fn(f64) -> String,
    ) {
        // Title row
        self.text(x, y, title, pal::SECTION_HDR);
        self.text_right(x + w, y, right_label, right_color);

        // Bar track
        let bar_y = y + 9;
        let bar_h = 6;
        self.fill(x, bar_y, w, bar_h, pal::BG_TRACK);

        let vals: Vec<f64> = segs.iter().map(|s| s.value).collect();
        let widths = allocate_bar_segments(w as u32, total_scale, &vals);
        let mut cx = x;
        for (seg, px_w) in segs.iter().zip(widths.iter()) {
            if *px_w > 0 {
                self.fill(cx, bar_y, *px_w as i32, bar_h, seg.color);
                cx += *px_w as i32;
            }
        }
        if let Some(r) = mark_ratio
            && r.is_finite()
            && r > 0.0
            && r <= 1.0
        {
            let mx = x + ((w - 1) as f64 * r).round() as i32;
            self.fill(mx, bar_y - 1, 1, bar_h + 2, pal::TEXT_BRIGHT);
        }

        // Colored legend underneath: `[4x4 swatch] NAME VAL PCT%`
        let leg_y = bar_y + bar_h + 2;
        let denom = total_scale.max(vals.iter().copied().filter(|v| v.is_finite() && *v > 0.0).sum::<f64>()).max(1e-9);
        let mut lx = x;
        let max_x = x + w;
        for seg in segs {
            if !seg.value.is_finite() || seg.value <= 0.0 {
                continue;
            }
            let pct = (seg.value * 100.0 / denom).round() as u32;
            let entry = format!("{} {} {}%", seg.name, val_fmt(seg.value), pct);
            let need = 6 + Self::text_width(&entry) + 6;
            if lx + need > max_x + 4 {
                break;
            }
            self.fill(lx, leg_y + 1, 4, 5, seg.color);
            self.text(lx + 6, leg_y, &entry, seg.color);
            lx += need;
        }
    }

    /// Encodes the RGB surface at integer `scale` into `format` with D3D12 256-byte aligned `pitch`.
    pub(super) fn encode(&self, format: DXGI_FORMAT, scale: u32, out: &mut Vec<u8>) -> Option<(u32, u32, u32)> {
        let bpp = panel_bpp(format)?;
        let sw = self.w * scale;
        let sh = self.h * scale;
        let pitch = (sw * bpp as u32).next_multiple_of(256);
        let pitch_usize = pitch as usize;
        out.clear();
        out.resize(pitch_usize * sh as usize, 0);

        let mut last = (u32::MAX, [0u8; 8]);
        for y in 0..self.h {
            let row_top = pitch_usize * (y * scale) as usize;
            let src_row = (y * self.w) as usize;
            for x in 0..self.w {
                let rgb = self.px[src_row + x as usize];
                if rgb != last.0 {
                    last = (rgb, pack_pixel(format, rgb)?.0);
                }
                let base = row_top + (x * scale) as usize * bpp;
                for i in 0..scale as usize {
                    let at = base + i * bpp;
                    out[at..at + bpp].copy_from_slice(&last.1[..bpp]);
                }
            }
            for i in 1..scale as usize {
                out.copy_within(row_top..row_top + pitch_usize, row_top + i * pitch_usize);
            }
        }
        Some((sw, sh, pitch))
    }
}

const PANEL_W: u32 = 356;
const PAD: i32 = 6;
const INNER_W: i32 = PANEL_W as i32 - 2 * PAD; // 344 px (~57 chars)

const GPU_PASS_META: [(&str, u32); crate::panel_stats::GPU_PASS_COUNT] = [
    ("SHAD", pal::PASS_SHADOW),
    ("GBUF", pal::PASS_GBUFFER),
    ("LGHT", pal::PASS_LIGHT),
    ("WATR", pal::PASS_WATER),
    ("POST", pal::PASS_POST),
    ("DLSS", pal::PASS_DLSS),
    ("UI", pal::PASS_UI),
    ("OTH", pal::PASS_OTHER),
];

fn vram_bar_segments(s: &PanelSnapshot) -> (f64, Option<f64>, Vec<BarSeg>) {
    let mut segs = vec![
        BarSeg { name: "TEX", value: s.pool_textures as f64, color: pal::TEXTURES },
        BarSeg { name: "STRM", value: s.pool_streamed as f64, color: pal::STREAMED },
        BarSeg { name: "GEOM", value: s.pool_geometry as f64, color: pal::GEOMETRY },
        BarSeg { name: "COPY", value: s.pool_copies as f64, color: pal::COPIES },
        BarSeg { name: "HEAP", value: s.pool_fed_heap as f64, color: pal::FED_HEAP },
        BarSeg { name: "RT", value: s.pool_rt as f64, color: pal::RAY_TRACING },
        BarSeg { name: "OUR", value: s.pool_bind.saturating_add(s.pool_other) as f64, color: pal::OTHER_POOL },
        BarSeg { name: "FREEH", value: s.heaps_free as f64, color: pal::HEAPS_FREE },
        BarSeg { name: "DRV", value: s.vram_unaccounted as f64, color: pal::UNACCOUNTED },
    ];
    segs.sort_by(|a, b| b.value.total_cmp(&a.value));
    let used_sum: f64 = segs.iter().map(|seg| seg.value).sum();
    let budget = s.vram_budget as f64;
    let avail = (budget - used_sum.max(s.vram_used as f64)).max(0.0);
    if avail > 0.0 {
        segs.push(BarSeg { name: "AVAIL", value: avail, color: pal::FREE });
    }
    let scale = budget.max(s.vram_used as f64).max(used_sum).max(1.0);
    let mark = (s.vram_kept_limit > 0 && s.vram_kept_limit < s.vram_budget)
        .then(|| (s.vram_kept_limit as f64 / scale).clamp(0.0, 1.0));
    (scale, mark, segs)
}

fn ram_bar_segments(s: &PanelSnapshot) -> (f64, Vec<BarSeg>) {
    let (title_copy, strm_up_rb, audio, ours, pc_oth, pc_free) = ram_category_bytes(s);
    let total_sum = title_copy
        .saturating_add(strm_up_rb)
        .saturating_add(audio)
        .saturating_add(ours)
        .saturating_add(pc_oth)
        .saturating_add(pc_free);
    let scale = s.pc_total.max(total_sum).max(1) as f64;
    let segs = vec![
        BarSeg { name: "COPY", value: title_copy as f64, color: pal::COPIES },
        BarSeg { name: "UP/RB", value: strm_up_rb as f64, color: pal::STREAMED },
        BarSeg { name: "AUDIO", value: audio as f64, color: pal::AUDIO },
        BarSeg { name: "OURS", value: ours as f64, color: pal::GEOMETRY },
        BarSeg { name: "PC_OTH", value: pc_oth as f64, color: pal::UNACCOUNTED },
        BarSeg { name: "FREE", value: pc_free as f64, color: pal::FREE },
    ];
    (scale, segs)
}

fn cpu_bar_segments(s: &PanelSnapshot) -> (f64, Vec<BarSeg>) {
    let total_ms = s.frames.avg_ms.max(0.1);
    let copy_all = (s.copy_ms + s.copy_back_ms).max(0.0);
    let tex_ms = s.texture_ms.max(0.0);
    let prep_only = (s.prep_ms - s.copy_ms - s.texture_ms).max(0.0);
    let wait = s.gpu_wait_ms.max(0.0);
    let thin_wall = if s.thin_threads > 1 {
        (s.thin_ms / f64::from(s.thin_threads)).max(0.0)
    } else {
        s.thin_ms.max(0.0)
    };
    let rec = s.record_ms.max(0.0);
    let accounted = prep_only + tex_ms + copy_all + wait + thin_wall + rec;
    let game = (total_ms - accounted).max(0.0);
    let scale = total_ms.max(accounted).max(0.1);
    let segs = vec![
        BarSeg { name: "GAME", value: game, color: pal::CPU_GAME },
        BarSeg { name: "REC", value: rec, color: pal::CPU_RECORD },
        BarSeg { name: "THIN", value: thin_wall, color: pal::CPU_THIN },
        BarSeg { name: "TEX", value: tex_ms, color: pal::CPU_TEX },
        BarSeg { name: "PREP", value: prep_only, color: pal::CPU_PREP },
        BarSeg { name: "COPY", value: copy_all, color: pal::CPU_COPY },
        BarSeg { name: "WAIT", value: wait, color: pal::CPU_WAIT },
    ];
    (scale, segs)
}

fn gpu_bar_segments(s: &PanelSnapshot) -> (f64, Vec<BarSeg>) {
    let total_ms = s.frames.avg_ms.max(s.gpu_busy_ms + s.gpu_idle_ms).max(0.1);
    let segs = if let Some(bd) = s.gpu_pass_breakdown
        && bd.passes.iter().copied().filter(|v| v.is_finite() && *v > 0.0).sum::<f64>() > 0.05
    {
        let mut passes: Vec<BarSeg> = GPU_PASS_META
            .iter()
            .zip(bd.passes)
            .map(|(&(name, color), value)| BarSeg {
                name,
                value: if value.is_finite() && value > 0.0 { value } else { 0.0 },
                color,
            })
            .collect();
        passes.sort_by(|a, b| b.value.total_cmp(&a.value));
        let pass_sum: f64 = passes.iter().map(|seg| seg.value).sum();
        let idle = (total_ms - pass_sum.max(s.gpu_busy_ms)).max(0.0);
        passes.push(BarSeg { name: "IDLE", value: idle, color: pal::FREE });
        passes
    } else if let Some((lists, sync, check)) = s.gpu_passes
        && (lists + s.gpu_prelude_ms + sync + check) > 0.05
    {
        let prel = s.gpu_prelude_ms.max(0.0);
        let idle = (total_ms - (lists.max(0.0) + prel + sync.max(0.0) + check.max(0.0))).max(0.0);
        vec![
            BarSeg { name: "TITLE", value: lists.max(0.0), color: pal::GPU_BUSY },
            BarSeg { name: "PREL", value: prel, color: pal::GPU_PRELUDE },
            BarSeg { name: "SYNC", value: sync.max(0.0), color: pal::GPU_SYNC },
            BarSeg { name: "CHK", value: check.max(0.0), color: pal::GPU_CHECK },
            BarSeg { name: "IDLE", value: idle, color: pal::FREE },
        ]
    } else {
        let busy = s.gpu_busy_ms.max(0.0);
        let idle = s.gpu_idle_ms.max(0.0);
        let idle = if busy + idle <= 0.0 { total_ms } else { idle };
        vec![
            BarSeg { name: "BUSY", value: busy, color: pal::GPU_BUSY },
            BarSeg { name: "IDLE", value: idle, color: pal::FREE },
        ]
    };
    let sum: f64 = segs.iter().map(|seg| seg.value).sum();
    (total_ms.max(sum).max(0.1), segs)
}

/// Renders the `Compact` mode dashboard: crisp 2x FPS + frame ms + 1% low + LIMIT badge
/// + 2 dense colored breakdown bars (VRAM + CPU/GPU) for instant corner diagnosis at 1280x720+.
pub(super) fn render_compact(s: &PanelSnapshot) -> Surface {
    const COMPACT_H: u32 = 78;
    let mut surf = Surface::new(PANEL_W, COMPACT_H);
    surf.fill(1, 1, PANEL_W as i32 - 2, 21, pal::BG_HEADER);
    surf.border(0, 0, PANEL_W as i32, COMPACT_H as i32, pal::BORDER);
    surf.hline(1, 22, PANEL_W as i32 - 2, pal::BORDER);

    let limit = compute_limit_tag(s);
    let vram_pct = if s.vram_budget > 0 {
        s.vram_used as f64 * 100.0 / s.vram_budget as f64
    } else {
        0.0
    };
    let vram_col = if vram_pct >= 97.0 {
        pal::CRIT_RED
    } else if vram_pct >= 90.0 {
        pal::WARN_YELLOW
    } else {
        pal::TEXT_BRIGHT
    };

    // Crisp 2x big FPS on the left
    let fps_str = if s.frames.avg_fps >= 0.05 {
        format!("{:.1}", s.frames.avg_fps)
    } else {
        "--.-".to_owned()
    };
    let after_fps = surf.text_2x(PAD, 4, &fps_str, pal::TEXT_BRIGHT);
    surf.text(after_fps + 2, 11, "FPS", pal::SECTION_HDR);
    if s.fg_multiplier > 1 && s.frames.avg_fps > 0.0 {
        let shown = s.frames.avg_fps * f64::from(s.fg_multiplier);
        surf.text(after_fps + 2, 3, &format!("({shown:.0})"), pal::OK_GREEN);
    }

    // Header right top line: frame ms, 1% low, VRAM/RAM
    let info_x = 84;
    let mut x = surf.text(info_x, 4, &format!("{:.1}MS ", s.frames.avg_ms), pal::TEXT_BRIGHT);
    let low_col = if s.frames.stutters_100 > 0 {
        pal::CRIT_RED
    } else if s.frames.stutters_50 > 0 {
        pal::WARN_YELLOW
    } else {
        pal::TEXT_BRIGHT
    };
    x = surf.text(x, 4, &format!("1%L:{:.0}", s.frames.low_1pct_fps), low_col);
    let _ = x;
    let mem_short = format!("V:{} R:{}", fmt_gb_short(s.vram_used), fmt_gb_short(s.proc_commit));
    surf.text_right(PANEL_W as i32 - PAD, 4, &mem_short, vram_col);

    // Header right bottom line: full LIMIT badge + F3 hint
    surf.text(info_x, 13, &limit.text, limit.color);
    surf.text_right(PANEL_W as i32 - PAD, 13, "F3", pal::TEXT_DIM);

    // Bar 1: VRAM
    let (v_scale, v_mark, v_segs) = vram_bar_segments(s);
    let v_right = format!(
        "{}/{} ({:.0}%)",
        fmt_gb_short(s.vram_used),
        fmt_gb_short(s.vram_budget),
        vram_pct
    );
    surf.draw_bar_with_legend(
        PAD,
        25,
        INNER_W,
        "VRAM",
        &v_right,
        vram_col,
        v_scale,
        v_mark,
        &v_segs,
        |b| fmt_gb_short(b as u64),
    );

    // Bar 2: CPU / GPU frame time side-by-side split
    let half_w = (INNER_W - 8) / 2;
    let (c_scale, c_segs) = cpu_bar_segments(s);
    surf.draw_bar_with_legend(
        PAD,
        51,
        half_w,
        "CPU",
        &format!("{:.1}MS", s.frames.avg_ms),
        pal::TEXT_BRIGHT,
        c_scale,
        None,
        &c_segs,
        |ms| format!("{ms:.0}M"),
    );
    let (g_scale, g_segs) = gpu_bar_segments(s);
    surf.draw_bar_with_legend(
        PAD + half_w + 8,
        51,
        half_w,
        "GPU",
        &format!("{:.0}%", s.gpu_busy_pct),
        pal::GPU_BUSY,
        g_scale,
        None,
        &g_segs,
        |ms| format!("{ms:.0}M"),
    );

    surf
}

/// Renders the `Full` mode dashboard: header, frametime graph, 4 segmented bars + legends, and 6 clean blocks.
pub(super) fn render_full(s: &PanelSnapshot) -> Surface {
    let extra_watch_lines = s.rage_watches.len().min(4) as u32;
    let has_pass_bd = s.gpu_pass_breakdown.is_some();
    let base_h: u32 = if has_pass_bd { 492 } else { 474 };
    let full_h: u32 = base_h + if extra_watch_lines > 0 { 12 + extra_watch_lines * 9 } else { 0 };
    let mut surf = Surface::new(PANEL_W, full_h);

    // Header background + crisp 1px outer border
    surf.fill(1, 1, PANEL_W as i32 - 2, 30, pal::BG_HEADER);
    surf.border(0, 0, PANEL_W as i32, full_h as i32, pal::BORDER);
    surf.hline(1, 31, PANEL_W as i32 - 2, pal::BORDER);

    // 1. HEADER: 2x big FPS, frame ms, 1% low, concise LIMIT badge
    let fps_str = if s.frames.avg_fps >= 0.05 {
        format!("{:.1}", s.frames.avg_fps)
    } else {
        "--.-".to_owned()
    };
    let after_fps = surf.text_2x(PAD, 6, &fps_str, pal::TEXT_BRIGHT);
    surf.text(after_fps + 2, 13, "FPS", pal::SECTION_HDR);
    if s.fg_multiplier > 1 && s.frames.avg_fps > 0.0 {
        let shown = s.frames.avg_fps * f64::from(s.fg_multiplier);
        surf.text(after_fps + 2, 5, &format!("({shown:.0})"), pal::OK_GREEN);
    }

    let mid_x = 112;
    let ms_txt = format!("{:.1} MS", s.frames.avg_ms);
    let x1 = surf.text(mid_x, 5, &ms_txt, pal::TEXT_BRIGHT);
    let low1_col = if s.frames.stutters_100 > 0 {
        pal::CRIT_RED
    } else if s.frames.stutters_50 > 0 {
        pal::WARN_YELLOW
    } else {
        pal::TEXT_BRIGHT
    };
    surf.text(x1 + 8, 5, &format!("1%L {:.1}", s.frames.low_1pct_fps), low1_col);
    surf.text_right(PANEL_W as i32 - PAD, 5, "F3:MODE", pal::TEXT_DIM);

    let limit = compute_limit_tag(s);
    surf.text(mid_x, 18, &limit.text, limit.color);

    // 2. FRAMETIME MINI-GRAPH (y = 35..66)
    let mut y = 35;
    surf.text(PAD, y, "FRAMETIME", pal::SECTION_HDR);
    let longest_graph = s.recent_ms.iter().copied().fold(0.0f32, f32::max);
    let scale_max = longest_graph.max(33.33);
    let stut_col = if s.frames.stutters_100 > 0 {
        pal::CRIT_RED
    } else if s.frames.stutters_50 > 0 {
        pal::WARN_YELLOW
    } else {
        pal::TEXT_DIM
    };
    surf.text_right(
        PANEL_W as i32 - PAD,
        y,
        &format!(
            "MAX {:.0}MS  >50:{}  >100:{}",
            scale_max, s.frames.stutters_50, s.frames.stutters_100
        ),
        stut_col,
    );
    y += 9;
    let gx = PAD;
    let gh = 18i32;
    surf.fill(gx, y, INNER_W, gh, pal::BG_HEADER);
    // 16.6ms and 33.3ms dotted reference lines
    for target_ms in [16.67f32, 33.33f32] {
        if target_ms < scale_max {
            let gy = y + gh - 1 - ((target_ms / scale_max) * (gh - 2) as f32).round() as i32;
            for dx in (0..INNER_W).step_by(4) {
                surf.dot(gx + dx, gy, pal::GUIDE);
            }
        }
    }
    // Bars (2px wide each, newest on right)
    let n_bars = s.recent_ms.len().min(GRAPH_BARS);
    let start_idx = s.recent_ms.len().saturating_sub(n_bars);
    for (i, &ms) in s.recent_ms[start_idx..].iter().enumerate() {
        let bx = gx + INNER_W - ((n_bars - i) as i32) * 2;
        if bx < gx {
            continue;
        }
        let h = ((ms / scale_max).clamp(0.0, 1.0) * (gh - 2) as f32).round().max(1.0) as i32;
        let col = if ms > 100.0 {
            pal::CRIT_RED
        } else if ms > 50.0 {
            pal::WARN_YELLOW
        } else {
            pal::STREAMED
        };
        surf.fill(bx, y + gh - h, 2, h, col);
        // Stutter tick mark at top edge
        if ms > 100.0 {
            surf.fill(bx, y, 2, 2, pal::CRIT_RED);
        } else if ms > 50.0 {
            surf.fill(bx, y, 2, 2, pal::WARN_YELLOW);
        }
    }
    y += gh + 4;

    // 3. FOUR HORIZONTAL COLORED SEGMENTED BREAKDOWN BARS (each 25px)
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    let vram_pct = if s.vram_budget > 0 {
        s.vram_used as f64 * 100.0 / s.vram_budget as f64
    } else {
        0.0
    };
    let vram_col = if vram_pct >= 97.0 {
        pal::CRIT_RED
    } else if vram_pct >= 90.0 {
        pal::WARN_YELLOW
    } else {
        pal::TEXT_BRIGHT
    };
    let (v_scale, v_mark, v_segs) = vram_bar_segments(s);
    surf.draw_bar_with_legend(
        PAD,
        y,
        INNER_W,
        "VRAM",
        &format!("{:.1}/{:.1}/{:.1}G ({:.0}%)", gb(s.vram_used), gb(s.vram_kept_limit), gb(s.vram_budget), vram_pct),
        vram_col,
        v_scale,
        v_mark,
        &v_segs,
        |b| fmt_gb_short(b as u64),
    );
    y += 26;

    let (r_scale, r_segs) = ram_bar_segments(s);
    let pc_used = s.pc_total.saturating_sub(s.pc_free);
    surf.draw_bar_with_legend(
        PAD,
        y,
        INNER_W,
        "RAM",
        &format!("PROC {:.1}G  PC {:.1}/{:.0}G", gb(s.proc_commit), gb(pc_used), gb(s.pc_total)),
        pal::TEXT_BRIGHT,
        r_scale,
        None,
        &r_segs,
        |b| fmt_gb_short(b as u64),
    );
    y += 26;

    let (c_scale, c_segs) = cpu_bar_segments(s);
    surf.draw_bar_with_legend(
        PAD,
        y,
        INNER_W,
        "CPU FRAME",
        &format!("GAME {:.0}%  PC {:.0}%  {:.1}MS", s.cpu_game_pct, s.cpu_pc_pct, s.frames.avg_ms),
        pal::TEXT_BRIGHT,
        c_scale,
        None,
        &c_segs,
        |ms| format!("{ms:.1}M"),
    );
    y += 26;

    let (g_scale, g_segs) = gpu_bar_segments(s);
    surf.draw_bar_with_legend(
        PAD,
        y,
        INNER_W,
        "GPU FRAME",
        &format!("BUSY {:.0}% ({:.1}MS)  IDLE {:.1}MS", s.gpu_busy_pct, s.gpu_busy_ms, s.gpu_idle_ms),
        pal::TEXT_BRIGHT,
        g_scale,
        None,
        &g_segs,
        |ms| format!("{ms:.1}M"),
    );
    y += 27;

    // Helper for clean section header with horizontal divider
    let draw_section = |surf: &mut Surface, y: &mut i32, title: &str| {
        surf.hline(PAD, *y, INNER_W, pal::DIVIDER);
        *y += 3;
        surf.text(PAD, *y, title, pal::SECTION_HDR);
        *y += 9;
    };

    // 4. BLOCK 1: FRAMES
    draw_section(&mut surf, &mut y, "FRAMES");
    surf.text(
        PAD,
        y,
        &format!(
            "AVG {:.1} FPS ({:.1} MS)   LONGEST 60S: {:.1} MS",
            s.frames.avg_fps, s.frames.avg_ms, s.frames.longest_ms
        ),
        pal::TEXT_BRIGHT,
    );
    y += 9;
    surf.text(
        PAD,
        y,
        &format!(
            "1% LOW: {:.1} ({:.1}MS)   0.1% LOW: {:.1} ({:.1}MS)",
            s.frames.low_1pct_fps, s.frames.low_1pct_ms, s.frames.low_01pct_fps, s.frames.low_01pct_ms
        ),
        pal::TEXT_LABEL,
    );
    y += 9;
    surf.text(
        PAD,
        y,
        &format!(
            "STUTTERS 60S: >50MS:{}  >100MS:{}   DRAWS {:.0}",
            s.frames.stutters_50, s.frames.stutters_100, s.draws
        ),
        stut_col,
    );
    y += 11;

    // 5. BLOCK 2: MEMORY (hostmem pools + VRAM/RAM/Shared)
    draw_section(&mut surf, &mut y, "MEMORY");
    surf.text(
        PAD,
        y,
        &format!(
            "VRAM {:.1}/{:.1}/{:.1}G  SHARED {:.1}/{:.1}G",
            gb(s.vram_used),
            gb(s.vram_kept_limit),
            gb(s.vram_budget),
            gb(s.shared_used),
            gb(s.shared_budget)
        ),
        vram_col,
    );
    y += 9;
    surf.text(
        PAD,
        y,
        &format!(
            "RAM WS {:.1}G  CMT {:.1}G  FREE {:.1}G  LEFT {:.1}G",
            gb(s.proc_ws),
            gb(s.proc_commit),
            gb(s.pc_free),
            gb(s.pc_commit_left)
        ),
        pal::TEXT_LABEL,
    );
    y += 9;
    let col2_x = PAD + 174;
    let pool_rows: [(&str, u64, u32, &str, u64, u32); 5] = [
        ("TEX", s.pool_textures, pal::TEXTURES, "STRM", s.pool_streamed, pal::STREAMED),
        ("GEOM", s.pool_geometry, pal::GEOMETRY, "COPY", s.pool_copies, pal::COPIES),
        ("HEAP", s.pool_fed_heap, pal::FED_HEAP, "RT", s.pool_rt, pal::RAY_TRACING),
        ("OUR", s.pool_bind.saturating_add(s.pool_other), pal::OTHER_POOL, "FREEH", s.heaps_free, pal::HEAPS_FREE),
        ("DRV", s.vram_unaccounted, pal::UNACCOUNTED, "AUDIO", s.audio_heap_bytes, pal::AUDIO),
    ];
    for (ln, lb, lc, rn, rb, rc) in pool_rows {
        surf.fill(PAD, y + 1, 4, 5, lc);
        surf.text(PAD + 6, y, &format!("{ln:<9} {:>6}", fmt_gb_short(lb)), lc);
        surf.fill(col2_x, y + 1, 4, 5, rc);
        surf.text(col2_x + 6, y, &format!("{rn:<9} {:>6}", fmt_gb_short(rb)), rc);
        y += 9;
    }
    let (rc_copy, rc_uprb, rc_aud, rc_ours, rc_pc_oth, _) = ram_category_bytes(s);
    surf.text(
        PAD,
        y,
        &format!(
            "RAM: CPY {} UP/RB {} AUD {} OURS {} OTH {}",
            fmt_gb_short(rc_copy),
            fmt_gb_short(rc_uprb),
            fmt_gb_short(rc_aud),
            fmt_gb_short(rc_ours),
            fmt_gb_short(rc_pc_oth),
        ),
        pal::TEXT_DIM,
    );
    y += 11;

    // 6. BLOCK 3: GPU
    draw_section(&mut surf, &mut y, "GPU");
    surf.text(
        PAD,
        y,
        &format!(
            "BUSY {:.0}% ({:.1}MS)  WAIT {:.1}MS  IDLE {:.1}MS",
            s.gpu_busy_pct, s.gpu_busy_ms, s.gpu_wait_ms, s.gpu_idle_ms
        ),
        pal::TEXT_BRIGHT,
    );
    y += 9;
    if let Some(bd) = s.gpu_pass_breakdown {
        for row in 0..2 {
            for col in 0..4 {
                let idx = row * 4 + col;
                let (name, color) = GPU_PASS_META[idx];
                let cx = PAD + col as i32 * 86;
                surf.fill(cx, y + 1, 4, 5, color);
                surf.text(cx + 6, y, &format!("{name:<4} {}", fmt_ms_short(bd.passes[idx])), color);
            }
            y += 9;
        }
        let (sync_ms, chk_ms) = s.gpu_passes.map_or((0.0, 0.0), |(_, sy, ch)| (sy, ch));
        surf.text(
            PAD,
            y,
            &format!(
                "PREL {:.1}  SYNC {:.1}  CHK {:.1}  BVH {:.1}MS",
                bd.prelude_ms, sync_ms, chk_ms, bd.bvh_ms
            ),
            pal::TEXT_DIM,
        );
        y += 9;
    } else {
        let (lists_ms, sync_ms, chk_ms) = s.gpu_passes.unwrap_or((0.0, 0.0, 0.0));
        surf.text(
            PAD,
            y,
            &format!(
                "LISTS: TITLE {:.1}  PREL {:.1}  SYNC {:.1}  CHK {:.1}MS",
                lists_ms, s.gpu_prelude_ms, sync_ms, chk_ms
            ),
            pal::TEXT_LABEL,
        );
        y += 9;
    }
    let pcie_tag = if s.pcie_is_nvml { "NVML" } else { "EST" };
    surf.text(
        PAD,
        y,
        &format!(
            "COPY: UP {:.1} + BACK {:.1} MB/F  PCIE {:.0} MB/S ({})",
            s.upload_mb_f, s.copy_back_mb_f, s.pcie_mb_s, pcie_tag
        ),
        pal::TEXT_LABEL,
    );
    y += 9;
    surf.text(
        PAD,
        y,
        &format!("{}  FG:{}  RT:{}", s.upscaler_label, s.fg_label, s.rt_label),
        pal::TEXT_LABEL,
    );
    y += 11;

    // 7. BLOCK 4: CPU
    draw_section(&mut surf, &mut y, "CPU");
    surf.text(
        PAD,
        y,
        &format!(
            "GAME {:.0}%  PC {:.0}%  PREP {:.1}  TEX {:.1}  CPY {:.1}MS",
            s.cpu_game_pct, s.cpu_pc_pct, s.prep_ms, s.texture_ms, s.copy_ms
        ),
        pal::TEXT_BRIGHT,
    );
    y += 9;
    let thin_per_t = if s.thin_threads > 1 {
        s.thin_ms / f64::from(s.thin_threads)
    } else {
        s.thin_ms
    };
    surf.text(
        PAD,
        y,
        &format!(
            "THIN {:.1}M ({:.1}/T {:.0}C)  BACK {:.1}  REC {:.1}M",
            s.thin_ms, thin_per_t, s.thin_calls, s.copy_back_ms, s.record_ms
        ),
        pal::TEXT_LABEL,
    );
    y += 9;
    let thin_thr_label = if s.thin_on {
        format!("{}", s.thin_threads.max(1))
    } else {
        "OFF".to_owned()
    };
    surf.text(
        PAD,
        y,
        &format!(
            "THREADS: SUB 1  REC {}  THIN {}  IN-FLT {}",
            s.rec_threads.max(1),
            thin_thr_label,
            s.in_flight
        ),
        pal::TEXT_DIM,
    );
    y += 11;

    // 8. BLOCK 5: STREAMING
    draw_section(&mut surf, &mut y, "STREAMING");
    let pso_col = if s.pso_compiling > 0 || s.dropped_draws >= 1.0 {
        pal::WARN_YELLOW
    } else {
        pal::TEXT_BRIGHT
    };
    surf.text(
        PAD,
        y,
        &format!(
            "PSO: {} TOTAL  COMPILING {}  DROPPED {:.1}/F",
            s.pso_total, s.pso_compiling, s.dropped_draws
        ),
        pso_col,
    );
    y += 9;
    surf.text(
        PAD,
        y,
        &format!(
            "STREAM Q: {} REQ ({:.0} MB)  TEX WAIT: {} DUE / {} W",
            s.stream_reqs, s.stream_mb, s.tex_due, s.tex_waiting
        ),
        pal::TEXT_LABEL,
    );
    y += 11;

    // 9. BLOCK 6: MODULES & LATENCY
    draw_section(&mut surf, &mut y, "MODULES");
    let mut mod_tokens: Vec<String> = Vec::new();
    if s.ls_heapfeed_on {
        mod_tokens.push(format!("HEAPFEED {:.1}MB/F", s.ls_heapfeed_mb_f));
    }
    if s.ls_texevents_on {
        mod_tokens.push(format!("TEXEV {}M/{}D", s.ls_texevents_managed, s.ls_texevents_dirty));
    }
    if s.ls_finals_on {
        mod_tokens.push(format!("FINALS {}H", s.ls_finals_hits));
    }
    if s.ls_slotfree_on {
        mod_tokens.push(format!("SLOTFREE {}W", s.ls_slotfree_waiting));
    }
    if s.ls_made_on {
        mod_tokens.push(format!("MADE {:.1}/F", s.ls_made_allocs_f));
    }
    if mod_tokens.is_empty() {
        surf.text(PAD, y, "LS MODULES: NONE ACTIVE", pal::TEXT_DIM);
        y += 9;
        y += 9;
    } else {
        let mut line1 = String::new();
        let mut line2 = String::new();
        for tok in mod_tokens {
            if line1.is_empty() {
                line1.push_str(&tok);
            } else if line1.len() + 2 + tok.len() <= 55 {
                line1.push_str("  ");
                line1.push_str(&tok);
            } else if line2.is_empty() {
                line2.push_str(&tok);
            } else if line2.len() + 2 + tok.len() <= 55 {
                line2.push_str("  ");
                line2.push_str(&tok);
            }
        }
        surf.text(PAD, y, &line1, pal::TEXT_BRIGHT);
        y += 9;
        if !line2.is_empty() {
            surf.text(PAD, y, &line2, pal::TEXT_LABEL);
        }
        y += 9;
    }

    let lat_line = if s.lat_valid {
        format!(
            "LATENCY: TTP {:.1}  GPU {:.1}  DISP {:.1}MS  RFX {}",
            s.lat_ttp_ms,
            s.lat_gpu_ms,
            s.lat_disp_ms,
            if s.reflex_on { "ON" } else { "OFF" }
        )
    } else {
        format!("LATENCY: COLLECTING  REFLEX {}", if s.reflex_on { "ON" } else { "OFF" })
    };
    surf.text(PAD, y, &lat_line, pal::TEXT_LABEL);
    y += 9;

    let cost_col = if s.panel_cost_us > 100.0 { pal::WARN_YELLOW } else { pal::TEXT_DIM };
    surf.text(
        PAD,
        y,
        &format!("THIS PANEL {:.0} US A FRAME   F7/F8:FLUSH", s.panel_cost_us),
        cost_col,
    );
    y += 10;

    if !s.rage_watches.is_empty() {
        draw_section(&mut surf, &mut y, "WATCHES");
        for w in s.rage_watches.iter().take(4) {
            let trimmed: String = w.chars().take(55).collect();
            surf.text(PAD, y, &trimmed, pal::TEXT_LABEL);
            y += 9;
        }
    }

    debug_assert!(y <= full_h as i32 - 2, "render_full overflowed: y={y} full_h={full_h}");
    surf
}

/// The buffers of a monochrome box (`Notice`, `UpdateBanner`, `Advisor`, `PipelineProgress`).
struct Buffers {
    shape: Shape,
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, shape: Shape, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = size(shape, scale);
        let pitch = (width * colours(format)?[0].len() as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        Some(Buffers { shape, format, scale, pitch, uploads, card: card?, turn: 0, fresh: false })
    }

    fn write(&mut self, lines: &[String], graphs: &[Vec<f32>]) {
        let Some(colours) = colours(self.format) else { return };
        let picture = painted(lines, graphs, self.shape, self.scale, colours, self.pitch as usize);
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read a second or more ago.
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) };
        self.fresh = true;
    }

    fn copy(&mut self, list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, at: (u32, u32), (width, height): (u32, u32)) {
        let (w, h) = size(self.shape, self.scale);
        if at.0 >= width || at.1 >= height {
            return;
        }
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut self.fresh) {
                list.CopyResource(&self.card, &self.uploads[self.turn].0);
                crate::barstat::rb(list, &[transition(&self.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: self.format,
                            Width: w,
                            Height: h,
                            Depth: 1,
                            RowPitch: self.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w.min(width - at.0), bottom: h.min(height - at.1), back: 1 };
            list.CopyTextureRegion(&to, at.0, at.1, 0, &from, Some(&part));
        }
    }
}

/// D3D12 upload ring (`UPLOADS = 4`) + default-heap buffer for the pre-encoded S16 color panel.
struct ColorBuffers {
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
}

// SAFETY: free-threaded D3D12 resources written exclusively on the presenter thread.
unsafe impl Send for ColorBuffers {}

impl ColorBuffers {
    fn new(host: &Host, width: u32, height: u32, format: DXGI_FORMAT, pitch: u32) -> Option<Self> {
        if width == 0 || height == 0 || pitch == 0 {
            return None;
        }
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain committed buffer creation.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        Some(Self {
            width,
            height,
            format,
            pitch,
            uploads,
            card: card?,
            turn: 0,
            fresh: false,
        })
    }

    fn upload(&mut self, bytes: &[u8]) {
        let expected = self.pitch as usize * self.height as usize;
        if bytes.len() < expected {
            return;
        }
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: mapped upload buffer of `expected` bytes; rotated across `UPLOADS` slots at <= 2 Hz.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.uploads[self.turn].1, expected) };
        self.fresh = true;
    }

    fn copy(&mut self, list: &ID3D12GraphicsCommandList, back: &ID3D12Resource, at: (u32, u32), (sw, sh): (u32, u32)) {
        if at.0 >= sw || at.1 >= sh {
            return;
        }
        // SAFETY: open command list and live resources; `part` is clamped inside both.
        unsafe {
            if std::mem::take(&mut self.fresh) {
                list.CopyResource(&self.card, &self.uploads[self.turn].0);
                crate::barstat::rb(
                    list,
                    &[transition(&self.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)],
                );
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: self.format,
                            Width: self.width,
                            Height: self.height,
                            Depth: 1,
                            RowPitch: self.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: self.width.min(sw - at.0),
                bottom: self.height.min(sh - at.1),
                back: 1,
            };
            list.CopyTextureRegion(&to, at.0, at.1, 0, &from, Some(&part));
        }
    }
}

/// Lock-free SPSC ring buffer for per-frame delta times (microseconds) pushed from `Panel::frame`.
const FRAME_RING_CAP: usize = 512;

struct FrameRing {
    slots: [AtomicU32; FRAME_RING_CAP],
    write: AtomicUsize,
    read: AtomicUsize,
}

impl FrameRing {
    const fn new() -> Self {
        Self {
            slots: [const { AtomicU32::new(0) }; FRAME_RING_CAP],
            write: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn push_us(&self, us: u32) {
        let w = self.write.load(Ordering::Relaxed);
        self.slots[w & (FRAME_RING_CAP - 1)].store(us, Ordering::Relaxed);
        self.write.store(w.wrapping_add(1), Ordering::Release);
    }

    fn drain(&self, history: &mut FrameHistory) -> u64 {
        let w = self.write.load(Ordering::Acquire);
        let mut r = self.read.load(Ordering::Relaxed);
        let mut count = 0u64;
        let avail = w.wrapping_sub(r);
        if avail > FRAME_RING_CAP {
            r = w.wrapping_sub(FRAME_RING_CAP);
        }
        while r != w {
            let us = self.slots[r & (FRAME_RING_CAP - 1)].load(Ordering::Relaxed);
            if us > 0 {
                history.push(us as f32 / 1000.0);
                count += 1;
            }
            r = r.wrapping_add(1);
        }
        self.read.store(r, Ordering::Release);
        count
    }
}

/// Pre-encoded CPU pixel frame published by the background worker for the submit thread.
#[derive(Default)]
struct EncodedFrame {
    rev: u64,
    mode: u8,
    width: u32,
    height: u32,
    pitch: u32,
    format: i32,
    bytes: Vec<u8>,
}

/// Shared state between the presenter/submit thread and the dedicated background worker thread.
struct SharedState {
    ring: FrameRing,
    stop: AtomicBool,
    target_w: AtomicU32,
    target_h: AtomicU32,
    target_fmt: AtomicU32,
    ready_rev: AtomicU64,
    cost_us_sum: AtomicU64,
    cost_frames: AtomicU64,
    wake_mu: Mutex<u64>,
    wake_cv: Condvar,
    /// Double-buffered published frame (`try_lock` on submit thread -> zero blocking).
    published: Mutex<EncodedFrame>,
}

impl SharedState {
    fn new() -> Self {
        Self {
            ring: FrameRing::new(),
            stop: AtomicBool::new(false),
            target_w: AtomicU32::new(1920),
            target_h: AtomicU32::new(1080),
            target_fmt: AtomicU32::new(DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32),
            ready_rev: AtomicU64::new(0),
            cost_us_sum: AtomicU64::new(0),
            cost_frames: AtomicU64::new(0),
            wake_mu: Mutex::new(0),
            wake_cv: Condvar::new(),
            published: Mutex::new(EncodedFrame::default()),
        }
    }

    fn wake(&self) {
        if let Ok(mut seq) = self.wake_mu.try_lock() {
            *seq = seq.wrapping_add(1);
            self.wake_cv.notify_one();
        }
    }
}

struct WorkerPrev {
    cpu: Option<((u64, u64, u64), Instant)>,
    heapfeed_bytes: u64,
    made_allocs: u64,
    thin_us: u64,
    thin_calls: u64,
    record_us: u64,
}

impl Default for WorkerPrev {
    fn default() -> Self {
        Self {
            cpu: None,
            heapfeed_bytes: 0,
            made_allocs: 0,
            thin_us: 0,
            thin_calls: 0,
            record_us: 0,
        }
    }
}

fn collect_snapshot(
    history: &FrameHistory,
    prev: &mut WorkerPrev,
    frames_delta: u64,
    shared: &SharedState,
) -> PanelSnapshot {
    let mut frames = history.metrics();
    let meter = crate::panel_stats::meter_snapshot();
    if frames.sample_count == 0 && meter.fps > 0.0 {
        frames.avg_fps = meter.fps;
        frames.avg_ms = meter.frame_ms;
    }

    let now_cpu = (cpu_times(), Instant::now());
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    let (cpu_game_pct, cpu_pc_pct) = match prev.cpu.replace(now_cpu) {
        Some((before, at)) => cpu_percent(before, now_cpu.0, (now_cpu.1 - at).as_secs_f64(), cores),
        None => (0.0, 0.0),
    };
    let (proc_ws, proc_commit) = process_memory();
    let (pc_free, pc_total, pc_commit_left) = pc_memory();

    let groups = super::host().and_then(Host::video_memory_groups);
    let (vram_budget, vram_used, shared_budget, shared_used) = match groups {
        Some([own, sh]) => (own[0], own[1], sh[0], sh[1]),
        None => (0, 0, 0, 0),
    };
    let vram_kept_limit = crate::cardmem::figures().map_or(vram_budget, |f| f.target());

    let acc = crate::hostmem::now();
    let card_pool = |p: crate::hostmem::Pool| acc.pools[p as usize][crate::hostmem::Place::Card as usize];
    let pc_pool = |p: crate::hostmem::Pool| acc.pools[p as usize][crate::hostmem::Place::Pc as usize];
    let pool_textures = card_pool(crate::hostmem::Pool::Textures);
    let pool_streamed = card_pool(crate::hostmem::Pool::Streamed);
    let pool_geometry = card_pool(crate::hostmem::Pool::Geometry);
    let pool_copies = card_pool(crate::hostmem::Pool::Copies);
    let pool_fed_heap = card_pool(crate::hostmem::Pool::FedHeap);
    let pool_rt = card_pool(crate::hostmem::Pool::RayTracing);
    let pool_bind = card_pool(crate::hostmem::Pool::Bind);
    let pool_other = card_pool(crate::hostmem::Pool::FrameGen)
        + card_pool(crate::hostmem::Pool::Sharpen)
        + card_pool(crate::hostmem::Pool::Upload)
        + card_pool(crate::hostmem::Pool::ReadBack)
        + card_pool(crate::hostmem::Pool::Diagnostics)
        + card_pool(crate::hostmem::Pool::AliasPool);
    let heaps_free = acc.free[crate::hostmem::Place::Card as usize];
    let card_named = acc.total(crate::hostmem::Place::Card);
    let vram_unaccounted = vram_used.saturating_sub(card_named);

    let pc_pool_copies = pc_pool(crate::hostmem::Pool::Copies);
    let pc_pool_upload_rb = pc_pool(crate::hostmem::Pool::Upload)
        + pc_pool(crate::hostmem::Pool::ReadBack)
        + pc_pool(crate::hostmem::Pool::Streamed);
    let audio_heap_bytes = victory_core::larp_bus::audio_heap_bytes();

    // Per-frame deltas for monotonic counters
    let f_div = frames_delta.max(1) as f64;
    let hf_now = crate::panel_stats::heapfeed_bytes_total();
    let hf_delta = hf_now.saturating_sub(prev.heapfeed_bytes);
    prev.heapfeed_bytes = hf_now;
    let fed_mb_f = crate::panel_stats::fed_heap_mb_f();
    let ls_heapfeed_mb_f = if hf_delta > 0 {
        hf_delta as f64 / 1e6 / f_div
    } else {
        fed_mb_f
    };

    let made_now = crate::panel_stats::made_allocs_total();
    let made_delta = made_now.saturating_sub(prev.made_allocs);
    prev.made_allocs = made_now;

    let (thin_us_now, thin_calls_now) = crate::panel_stats::thin_totals();
    let thin_us_delta = thin_us_now.saturating_sub(prev.thin_us);
    let thin_calls_delta = thin_calls_now.saturating_sub(prev.thin_calls);
    prev.thin_us = thin_us_now;
    prev.thin_calls = thin_calls_now;

    let rec_us_now = crate::panel_stats::record_us_total();
    let rec_us_delta = rec_us_now.saturating_sub(prev.record_us);
    prev.record_us = rec_us_now;

    let upload_mb_f = meter.copy_mb + meter.texture_mb;
    let copy_back_mb_f = meter.copy_back_mb;
    let (pcie_mb_s, pcie_is_nvml) = match crate::panel_stats::pcie_nvml_mb_s() {
        Some((rx, tx)) => (rx + tx, true),
        None => ((upload_mb_f + copy_back_mb_f) * frames.avg_fps, false),
    };

    let gpu_busy_pct = meter.gpu_busy_pct;
    let gpu_busy_ms = if frames.avg_ms > 0.0 {
        (frames.avg_ms * (gpu_busy_pct / 100.0)).clamp(0.0, frames.avg_ms)
    } else {
        0.0
    };
    let gpu_idle_ms = (frames.avg_ms - gpu_busy_ms).max(0.0);

    let dlss = crate::streamline::upscaled_lately();
    let upscaler_label = match dlss {
        Some((mode, _, _, Some(preset))) => format!("DLSS {} {}", mode.to_ascii_uppercase(), preset),
        Some((mode, _, _, None)) => format!("DLSS {}", mode.to_ascii_uppercase()),
        None => "TITLE UPSCALE".to_owned(),
    };
    let fg_reading = crate::streamline::framegen_reading();
    let (fg_multiplier, fg_label) = match fg_reading {
        crate::streamline::FramegenReading::Off => (1, "OFF".to_owned()),
        crate::streamline::FramegenReading::Dlss(None) => (1, "WAIT".to_owned()),
        crate::streamline::FramegenReading::Dlss(Some(per)) => (per, format!("DLSS {per}X")),
        crate::streamline::FramegenReading::Fsr => (2, "FSR 2X".to_owned()),
    };
    let rt_label = if crate::hwrt::active() {
        "HW"
    } else if std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1") {
        "SW"
    } else {
        "OFF"
    };

    let (stream_q_reqs, stream_q_bytes) = crate::panel_stats::streaming_queue();
    let (stream_pool_used, _) = crate::panel_stats::stream_pool();
    let stream_reqs = stream_q_reqs.max(crate::dstorage_pending_diag());
    let stream_mb = if stream_q_bytes > 0 {
        stream_q_bytes as f64 / (1u64 << 20) as f64
    } else {
        stream_pool_used as f64 / (1u64 << 20) as f64
    };

    let (te_managed, te_dirty) = crate::panel_stats::texevents_stats();
    let lat = crate::panel_stats::input_latency_snapshot();

    let cost_us = shared.cost_us_sum.swap(0, Ordering::Relaxed);
    let cost_f = shared.cost_frames.swap(0, Ordering::Relaxed);
    let panel_cost_us = if cost_f > 0 { cost_us as f64 / cost_f as f64 } else { 0.0 };

    let fps_cap = std::env::var("VICTORY_MENU_FPS")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .filter(|&c| c > 0.0 && c < 1000.0)
        .unwrap_or(0.0);

    let ls_sub = victory_core::larp_bus::ls_subrender_workers();
    let rec_threads = if ls_sub > 0 {
        ls_sub
    } else {
        victory_core::larp_bus::recording_threads().max(1)
    };
    let thin_on = crate::switch::on("VICTORY_THIN");
    let thin_threads = if thin_on {
        std::env::var("VICTORY_THIN_THREADS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(8)
            .clamp(1, 32)
    } else {
        0
    };
    let (gpu_prelude_ms, _) = crate::panel_stats::gpu_prelude_bvh_ms();
    let gpu_pass_breakdown = crate::panel_stats::gpu_pass_breakdown();

    PanelSnapshot {
        frames,
        recent_ms: history.recent_bars(GRAPH_BARS),
        fps_cap,
        fg_multiplier,
        fg_label,
        upscaler_label,
        rt_label,
        vram_used,
        vram_kept_limit,
        vram_budget,
        shared_used,
        shared_budget,
        proc_ws,
        proc_commit,
        pc_free,
        pc_total,
        pc_commit_left,
        pool_textures,
        pool_streamed,
        pool_geometry,
        pool_copies,
        pool_fed_heap,
        pool_rt,
        pool_bind,
        pool_other,
        heaps_free,
        vram_unaccounted,
        pc_pool_copies,
        pc_pool_upload_rb,
        audio_heap_bytes,
        gpu_busy_pct,
        gpu_busy_ms,
        gpu_idle_ms,
        gpu_wait_ms: meter.gpu_wait_ms,
        gpu_passes: crate::panel_stats::gpu_pass_ms(),
        gpu_prelude_ms,
        gpu_pass_breakdown,
        upload_mb_f,
        copy_back_mb_f,
        pcie_mb_s,
        pcie_is_nvml,
        cpu_game_pct,
        cpu_pc_pct,
        prep_ms: meter.prep_ms,
        texture_ms: meter.texture_ms,
        copy_ms: meter.copy_ms,
        copy_back_ms: meter.copy_back_ms,
        thin_ms: thin_us_delta as f64 / 1000.0 / f_div,
        thin_calls: thin_calls_delta as f64 / f_div,
        thin_threads,
        record_ms: rec_us_delta as f64 / 1000.0 / f_div,
        rec_threads,
        thin_on,
        in_flight: super::input_latency::in_flight_presents(),
        draws: meter.draws,
        pso_total: crate::pipeline::made_so_far(),
        pso_compiling: crate::pipeline::making(),
        dropped_draws: meter.dropped_no_pso + meter.dropped_indirect,
        stream_reqs,
        stream_mb,
        tex_due: crate::draw::HEAP_TEXTURES_QUEUE[1].load(Ordering::Relaxed),
        tex_waiting: crate::draw::HEAP_TEXTURES_WAITING.load(Ordering::Relaxed),
        ls_heapfeed_on: victory_core::larp_bus::ls_heapfeed_on() || crate::fed_heap_enabled() || hf_now > 0,
        ls_heapfeed_mb_f,
        ls_texevents_on: victory_core::larp_bus::texevents_on() || te_managed > 0,
        ls_texevents_managed: te_managed,
        ls_texevents_dirty: te_dirty,
        ls_finals_on: victory_core::larp_bus::ls_finals_on() || crate::panel_stats::finals_hits_total() > 0,
        ls_finals_hits: crate::panel_stats::finals_hits_total(),
        ls_slotfree_on: victory_core::larp_bus::ls_slotfree_on(),
        ls_slotfree_waiting: crate::panel_stats::slotfree_waiting(),
        ls_made_on: victory_core::larp_bus::ls_made_on(),
        ls_made_allocs_f: made_delta as f64 / f_div,
        lat_valid: lat.valid,
        lat_ttp_ms: lat.title_to_present_ms,
        lat_gpu_ms: lat.title_to_gpu_done_ms,
        lat_disp_ms: lat.title_to_display_ms,
        reflex_on: crate::streamline::reflex_live(),
        panel_cost_us,
        rage_watches: crate::poll_rage_watches(),
    }
}

fn worker_loop(shared: Arc<SharedState>) {
    let mut history = FrameHistory::new();
    let mut prev = WorkerPrev::default();
    let mut last_log = Instant::now();
    let mut last_render = Instant::now() - EVERY;
    let mut last_mode = PanelMode::Off;
    let mut last_fmt = 0u32;
    let mut last_h = 0u32;
    let mut rev = 0u64;
    let mut scratch_bytes = Vec::new();
    let mut last_wake_seq = 0u64;
    let mut pending_frames = 0u64;

    loop {
        if shared.stop.load(Ordering::Acquire) {
            break;
        }
        pending_frames = pending_frames.saturating_add(shared.ring.drain(&mut history));
        let mode = current_mode();
        let target_h = shared.target_h.load(Ordering::Relaxed);
        let target_fmt_raw = shared.target_fmt.load(Ordering::Relaxed);
        let now = Instant::now();

        let log_due = now.duration_since(last_log) >= LOG_EVERY;
        let render_due = mode.is_visible()
            && (now.duration_since(last_render) >= EVERY
                || mode != last_mode
                || target_fmt_raw != last_fmt
                || target_h != last_h);

        if log_due || render_due {
            let frames_delta = std::mem::take(&mut pending_frames);
            let snap = collect_snapshot(&history, &mut prev, frames_delta, &shared);

            if log_due {
                last_log = now;
                let line = format_panel_log_line(&snap);
                super::diag_log::raw_line("PANEL", line.clone());
                tracing::info!("[PANEL] {line}");
            }

            if render_due {
                last_render = now;
                last_mode = mode;
                last_fmt = target_fmt_raw;
                last_h = target_h;
                let fmt = DXGI_FORMAT(target_fmt_raw as i32);
                let surface = match mode {
                    PanelMode::Compact => render_compact(&snap),
                    PanelMode::Full => render_full(&snap),
                    PanelMode::Off => unreachable!(),
                };
                let sc = panel_scale(target_h, surface.h);
                if let Some((w, h, pitch)) = surface.encode(fmt, sc, &mut scratch_bytes) {
                    rev = rev.wrapping_add(1);
                    let mut guard = shared.published.lock().unwrap_or_else(|e| e.into_inner());
                    guard.rev = rev;
                    guard.mode = mode as u8;
                    guard.width = w;
                    guard.height = h;
                    guard.pitch = pitch;
                    guard.format = fmt.0;
                    std::mem::swap(&mut guard.bytes, &mut scratch_bytes);
                    drop(guard);
                    shared.ready_rev.store(rev, Ordering::Release);
                }
            }
        } else if mode != last_mode {
            last_mode = mode;
        }

        // Sleep until next tick (500ms when visible, 1000ms when Off) or immediate wake on F3/resize.
        let wait_for = if mode.is_visible() { EVERY } else { LOG_EVERY };
        let mut seq = shared.wake_mu.lock().unwrap_or_else(|e| e.into_inner());
        if *seq == last_wake_seq && !shared.stop.load(Ordering::Acquire) {
            let (guard, _) = shared
                .wake_cv
                .wait_timeout(seq, wait_for)
                .unwrap_or_else(|e| e.into_inner());
            seq = guard;
        }
        last_wake_seq = *seq;
    }
}

/// The S16 performance dashboard owned by a presenter.
pub(super) struct Panel {
    shared: Arc<SharedState>,
    worker: Option<std::thread::JoinHandle<()>>,
    last_frame: Option<Instant>,
    last_key_poll: Instant,
    buffers: Option<ColorBuffers>,
    uploaded_rev: u64,
    failed: bool,
}

impl Panel {
    pub(super) fn new() -> Panel {
        Panel {
            shared: Arc::new(SharedState::new()),
            worker: None,
            last_frame: None,
            last_key_poll: Instant::now() - KEY_POLL_EVERY,
            buffers: None,
            uploaded_rev: 0,
            failed: false,
        }
    }

    fn ensure_worker(&mut self) {
        if self.worker.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        if let Ok(handle) = std::thread::Builder::new()
            .name("victory-panel-worker".into())
            .spawn(move || worker_loop(shared))
        {
            self.worker = Some(handle);
        }
    }

    /// A frame was presented. Lock-free hot path: pushes `dt_us` into the SPSC ring
    /// and polls F3/F7/F8 at most every [`KEY_POLL_EVERY`].
    pub(super) fn frame(&mut self, _line: bool) {
        self.ensure_worker();
        let now = Instant::now();
        if let Some(prev) = self.last_frame.replace(now) {
            let dt_us = now.duration_since(prev).as_micros().min(u32::MAX as u128) as u32;
            if dt_us > 0 {
                self.shared.ring.push_us(dt_us);
            }
        }
        if now.duration_since(self.last_key_poll) >= KEY_POLL_EVERY {
            self.last_key_poll = now;
            if let Some(kind) = flush_pressed() {
                crate::resource::ask_flush(kind);
            }
            if pressed() {
                let next = cycle_mode();
                if next.is_visible() {
                    self.shared.wake();
                }
            }
        }
    }

    /// Records the copy of the pre-rendered color panel onto `back`.
    /// When `Off`: 1 relaxed atomic load and immediate return.
    /// When `On`: zero CPU rasterization on the submit thread; copies upload buffer
    /// only when a new background revision arrived (`<= 2 Hz`) and records ONE `CopyTextureRegion`.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        let mode = current_mode();
        if !mode.is_visible() || self.failed {
            return;
        }
        let began = Instant::now();

        let prev_w = self.shared.target_w.swap(width, Ordering::Relaxed);
        let prev_h = self.shared.target_h.swap(height, Ordering::Relaxed);
        let prev_fmt = self.shared.target_fmt.swap(format.0 as u32, Ordering::Relaxed);
        if prev_w != width || prev_h != height || prev_fmt != format.0 as u32 {
            self.shared.wake();
        }

        // Not the title's: the frame recorder leaves it out.
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();

        let ready = self.shared.ready_rev.load(Ordering::Acquire);
        if ready != 0 && ready != self.uploaded_rev
            && let Ok(guard) = self.shared.published.try_lock()
            && guard.rev == ready
            && guard.format == format.0
            && guard.mode == mode as u8
        {
            let need_realloc = self.buffers.as_ref().is_none_or(|b| {
                (b.width, b.height, b.format, b.pitch)
                    != (guard.width, guard.height, format, guard.pitch)
            });
            if need_realloc {
                // Keep old GPU buffer alive while any in-flight command list may still read it.
                std::mem::forget(self.buffers.take());
                self.buffers = ColorBuffers::new(host, guard.width, guard.height, format, guard.pitch);
                self.failed = self.buffers.is_none();
            }
            if let Some(buffers) = &mut self.buffers {
                buffers.upload(&guard.bytes);
                self.uploaded_rev = ready;
            }
        }

        if let Some(buffers) = &mut self.buffers {
            buffers.copy(&list.list, back, (0, 0), (width, height));
        }
        self.shared
            .cost_us_sum
            .fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        self.shared.cost_frames.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        {
            let mut seq = self.shared.wake_mu.lock().unwrap_or_else(|e| e.into_inner());
            *seq = seq.wrapping_add(1);
            self.shared.wake_cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// How long the start's notice stays.
const NOTICE_FOR: Duration = Duration::from_secs(30);
/// The longest notice line, in characters.
const NOTICE_COLUMNS: u32 = 52;

/// What this card does for frame generation, said at the top of the picture
/// for the first [`NOTICE_FOR`] of a run (`crate::streamline::notice`); in
/// every build, nothing without a notice.
pub(super) struct Notice {
    lines: Vec<String>,
    shape: Shape,
    since: Option<Instant>,
    buffers: Option<Buffers>,
    written: bool,
    done: bool,
}

impl Notice {
    pub(super) fn new() -> Notice {
        // The first start of a new victory.exe says first that it restarts by itself (menu.rs).
        let warmup = super::menu::warmup_seconds().map(super::menu::warmup_notice).unwrap_or_default();
        // What the start itself has to say comes before both, with an empty line after it.
        let mut start = crate::start_notice::lines();
        if !start.is_empty() {
            start.push(String::new());
        }
        let lines: Vec<String> =
            start.into_iter().chain(warmup).chain(crate::streamline::notice()).map(|l| l.to_ascii_uppercase()).collect();
        let columns = lines.iter().map(|l| l.len() as u32).max().unwrap_or(0).min(NOTICE_COLUMNS);
        let shape = Shape { columns, lines: lines.len() as u32, graphs: 0 };
        Notice { done: lines.is_empty(), lines, shape, since: None, buffers: None, written: false }
    }

    /// Records the copy of the notice onto `back` (as [`Panel::draw`]), at
    /// the top in the middle, while it is due.
    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) {
        if self.done {
            return;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() > NOTICE_FOR {
            // (Its buffers stay: the card may still read them.)
            std::mem::forget(self.buffers.take());
            self.done = true;
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = scale(height);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, self.shape, format, scale);
            self.written = false;
            if self.buffers.is_none() {
                self.done = true;
                return;
            }
        }
        let Some(buffers) = &mut self.buffers else { return };
        if !std::mem::replace(&mut self.written, true) {
            buffers.write(&self.lines, &[]);
        }
        let (w, _) = size(self.shape, scale);
        let at = (width.saturating_sub(w) / 2, 24 * scale);
        buffers.copy(&list.list, back, at, (width, height));
    }
}

/// Release tag compiled into this binary (compared against GitHub `/releases/latest`).
const CURRENT_RELEASE_TAG: &str = "stage21";
const UPDATE_BANNER_COLUMNS: u32 = 62;
const WORLD_ENTERED_DRAWS: u64 = 300;

/// Parses tags like `stage18`, `stage17.2`, `v2.1` into a comparable `(major, minor)` pair.
fn parse_stage_version(tag: &str) -> Option<(u32, u32)> {
    let cleaned = tag.trim().to_ascii_lowercase();
    let rest = cleaned
        .strip_prefix("stage")
        .or_else(|| cleaned.strip_prefix('v'))?;
    let mut parts = rest.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts
        .next()
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0);
    Some((major, minor))
}

/// Returns `true` when `remote` is strictly newer than `local`.
fn is_newer_release(local: &str, remote: &str) -> bool {
    match (parse_stage_version(local), parse_stage_version(remote)) {
        (Some(l), Some(r)) => r > l,
        _ => false,
    }
}

/// Extracts `"tag_name":"..."` from a GitHub Releases API JSON response without external parsers.
fn extract_tag_name(json: &str) -> Option<String> {
    let key = "\"tag_name\"";
    let start = json.find(key)? + key.len();
    let rest = &json[start..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let quoted = after_colon.strip_prefix('"')?;
    let end = quoted.find('"')?;
    let tag = quoted[..end].trim();
    if tag.is_empty() || tag.len() > 32 {
        return None;
    }
    Some(tag.to_owned())
}

static UPDATE_CHECK_STARTED: AtomicBool = AtomicBool::new(false);
static NEWER_TAG: OnceLock<String> = OnceLock::new();

fn start_update_check() {
    if UPDATE_CHECK_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if std::env::var_os("VICTORY_UPDATE_CHECK").is_some_and(|v| v == "0") {
        return;
    }
    if let Ok(forced) = std::env::var("VICTORY_TEST_UPDATE_BANNER") {
        let trimmed = forced.trim();
        if !trimmed.is_empty() && trimmed != "0" {
            let _ = NEWER_TAG.set(trimmed.to_owned());
            return;
        }
    }
    let _ = std::thread::Builder::new()
        .name("victory-update-check".into())
        .spawn(|| {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let local = std::env::var("VICTORY_BUILD_TAG")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| CURRENT_RELEASE_TAG.to_owned());
            let Ok(out) = std::process::Command::new("curl.exe")
                .args([
                    "-fsSL",
                    "--max-time",
                    "4",
                    "-H",
                    "User-Agent: VIctory-Hydra",
                    "https://api.github.com/repos/ToLIManl/VIctory-Hydra/releases/latest",
                ])
                .creation_flags(CREATE_NO_WINDOW)
                .output()
            else {
                return;
            };
            if !out.status.success() {
                return;
            }
            let Ok(body) = std::str::from_utf8(&out.stdout) else {
                return;
            };
            let Some(remote) = extract_tag_name(body) else {
                return;
            };
            if is_newer_release(&local, &remote) {
                tracing::info!(
                    current = %local,
                    latest = %remote,
                    "a newer VIctory-Hydra release is available on GitHub (run Update-VIctory.cmd)"
                );
                let _ = NEWER_TAG.set(remote);
            }
        });
}

/// Bottom-center loading-screen banner shown ONLY while loading/menu (`!entered_world`)
/// when a newer GitHub release is detected; permanently hidden once the 3D world starts.
pub(super) struct UpdateBanner {
    lines: Vec<String>,
    shape: Shape,
    buffers: Option<Buffers>,
    written: bool,
    last_draws_ever: u64,
    entered_world: bool,
}

impl UpdateBanner {
    pub(super) fn new() -> UpdateBanner {
        start_update_check();
        UpdateBanner {
            lines: Vec::new(),
            shape: Shape { columns: 0, lines: 0, graphs: 0 },
            buffers: None,
            written: false,
            last_draws_ever: crate::list::draws_ever(),
            entered_world: false,
        }
    }

    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        if self.entered_world {
            return;
        }
        let now_draws = crate::list::draws_ever();
        let frame_draws = now_draws.saturating_sub(self.last_draws_ever);
        self.last_draws_ever = now_draws;
        if frame_draws >= WORLD_ENTERED_DRAWS {
            std::mem::forget(self.buffers.take());
            self.entered_world = true;
            return;
        }
        let Some(latest) = NEWER_TAG.get() else {
            return;
        };
        if self.lines.is_empty() {
            let local = std::env::var("VICTORY_BUILD_TAG")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| CURRENT_RELEASE_TAG.to_owned());
            let raw = [
                format!("OLD VERSION ({} -> {} AVAILABLE)", local.to_ascii_uppercase(), latest.to_ascii_uppercase()),
                "RUN UPDATE-VICTORY.CMD TO UPDATE AUTOMATICALLY".to_owned(),
                "OR DOWNLOAD LATEST ON GITHUB: ToLIManl/VIctory-Hydra".to_owned(),
            ];
            self.lines = raw.into_iter().map(|l| l.to_ascii_uppercase()).collect();
            let columns = self
                .lines
                .iter()
                .map(|l| l.len() as u32)
                .max()
                .unwrap_or(0)
                .min(UPDATE_BANNER_COLUMNS);
            self.shape = Shape { columns, lines: self.lines.len() as u32, graphs: 0 };
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = scale(height);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, self.shape, format, scale);
            self.written = false;
            if self.buffers.is_none() {
                return;
            }
        }
        let Some(buffers) = &mut self.buffers else { return };
        if !std::mem::replace(&mut self.written, true) {
            buffers.write(&self.lines, &[]);
        }
        let (w, h) = size(self.shape, scale);
        let at = (width.saturating_sub(w) / 2, height.saturating_sub(h + 32 * scale));
        buffers.copy(&list.list, back, at, (width, height));
    }
}

/// Whether the performance explainer is shown (`VICTORY_ADVISOR=1`; the settings menu's
/// "WHAT LIMITS FPS" changes it).
pub(super) fn advisor_shown() -> &'static AtomicBool {
    static SHOWN: OnceLock<AtomicBool> = OnceLock::new();
    SHOWN.get_or_init(|| AtomicBool::new(crate::switch::on("VICTORY_ADVISOR")))
}

/// The explainer's box: what holds the frame rate back now, and what helps.
const ADVISOR: Shape = Shape { columns: 68, lines: 9, graphs: 0 };
/// The lines [`advice`] may fill; the last two are the first start's ([`FIRST_START`]).
const ADVICE_LINES: usize = 7;

/// F2 was pressed since the last call, with one of our windows in front: the explainer is
/// shown or hidden.
fn f2_pressed() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_F2;
    static DOWN: AtomicBool = AtomicBool::new(false);
    // SAFETY: a plain query.
    let down = unsafe { GetAsyncKeyState(i32::from(VK_F2)) } < 0;
    if DOWN.swap(down, Ordering::Relaxed) || !down {
        return false;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

/// How long the explainer is shown on the first start of a build, whether it is asked for.
const FIRST_START_FOR: Duration = Duration::from_secs(60);
/// What it says then, below the advice.
const FIRST_START: [&str; 2] = [
    "SHOWN FOR 1 MINUTE ON THE FIRST START OF A NEW BUILD, TO SAY WHAT",
    "THE GAME IS DOING. KEEP IT ON: F2, OR F1 > WHAT LIMITS FPS (F2)",
];

/// Whether this is the first start of this build here: its mark
/// (`%LOCALAPPDATA%\victory\advisor-shown\<build>`) is written now, so the next start is not.
/// `VICTORY_ADVISOR_FIRST=0`: never shown by itself.
fn first_start_of_build() -> bool {
    if std::env::var_os("VICTORY_ADVISOR_FIRST").is_some_and(|v| v == "0") {
        return false;
    }
    let Some(home) = std::env::var_os("LOCALAPPDATA") else { return false };
    let build: String = env!("VICTORY_BUILD").chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    let mark = std::path::Path::new(&home).join("victory").join("advisor-shown").join(build);
    if mark.exists() {
        return false;
    }
    let _ = std::fs::create_dir_all(mark.parent().unwrap_or(&mark));
    // (Unwritten, it is shown again at the next start: no harm.)
    let _ = std::fs::write(&mark, "the performance explainer was shown on this build's first start\r\n");
    true
}

/// What a half second of play said, for [`advice`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sample {
    fps: f64,
    /// A frame's time, the card's busy part of it and the submitting thread's wait for the card.
    ms: f64,
    gpu_ms: f64,
    wait_ms: f64,
    /// Pipelines being made, and draws a frame skipped for want of one.
    making: u64,
    dropped: f64,
    /// Video memory in use and the budget, in GB.
    vram: f64,
    budget: f64,
    /// The frame rate cap (0: none), ray tracing, the upscaler's mode, frame generation's factor.
    cap: f64,
    rays: bool,
    dlss: Option<&'static str>,
    framegen: u32,
}

/// The explainer's lines for `s`: a headline, then each cause with what helps.
fn advice(s: &Sample) -> Vec<String> {
    let mut out = vec![format!("PORTHEON  {:.0} FPS  ({:.1} MS PER FRAME)", s.fps, s.ms)];
    let mut add = |what: String, help: &str| {
        if out.len() + 2 <= ADVICE_LINES {
            out.push(what);
            out.push(format!("  TRY: {help}"));
        }
    };
    let capped = s.cap > 0.0 && s.fps >= s.cap * 0.95;
    let gpu = s.gpu_ms >= s.ms * 0.85 || s.wait_ms >= s.ms * 0.25;
    let gpu_help = if s.rays {
        "TURN OFF RAY TRACING IN F1, OR PICK A LOWER DLSS MODE"
    } else if matches!(s.dlss, Some("quality" | "dlaa") | None) {
        "SET DLSS TO BALANCED OR PERFORMANCE IN F1"
    } else if s.framegen < 2 {
        "TURN ON FRAME GENERATION IN F1"
    } else {
        "PICK A LOWER DLSS MODE OR A SMALLER RESOLUTION"
    };
    let gpu_line = |lead: &str| format!("{lead}: YOUR GPU IS FULLY BUSY ({:.0} OF EVERY {:.0} MS)", s.gpu_ms, s.ms);
    if s.making > 0 {
        // The processor is making them: what it says of the CPU then is the compiling.
        add(
            format!("LIMIT: {} SHADERS STILL COMPILING (STUTTER, MISSING OBJECTS)", s.making),
            "WAIT, IT CLEARS BY ITSELF. RUN THE PRELOAD BEFORE PLAYING",
        );
        if gpu {
            add(gpu_line("ALSO"), gpu_help);
        }
    } else if capped {
        add(format!("LIMIT: THE FRAME RATE CAP ({:.0} FPS)", s.cap), "RAISE FRAME RATE CAP IN F1");
    } else if gpu {
        add(gpu_line("LIMIT"), gpu_help);
    } else {
        let help = if s.framegen < 2 {
            "TURN ON FRAME GENERATION IN F1. LOWER GRAPHICS WILL NOT HELP"
        } else {
            "CLOSE BACKGROUND APPS. LOWER GRAPHICS WILL NOT HELP"
        };
        let idle = (s.ms - s.gpu_ms).max(0.0);
        add(format!("LIMIT: YOUR CPU (THE GPU WAITS {idle:.0} OF EVERY {:.0} MS)", s.ms), help);
    }
    if s.budget > 0.0 && s.vram >= s.budget * 0.97 {
        add(
            format!("ALSO: VIDEO MEMORY IS FULL ({:.1} OF {:.1} GB)", s.vram, s.budget),
            "A LOWER DLSS MODE, OR CLOSE APPS THAT USE THE GPU",
        );
    }
    if s.making == 0 && s.dropped >= 1.0 {
        add(
            format!("NOTE: {:.0} DRAWS SKIPPED, THEIR SHADERS CANNOT BE CONVERTED YET", s.dropped),
            "NOTHING ON YOUR SIDE. A LATER BUILD FIXES THESE",
        );
    }
    out
}

/// The explainer at the top in the middle (`VICTORY_ADVISOR=1`, or F1): what limits the frame
/// rate now (shaders being made, video memory, the card, the processor or the cap) and what
/// helps, made again twice a second from the stats panel's counters.
pub(super) struct Advisor {
    since: Instant,
    frames: u32,
    before: Counters,
    lines: Vec<String>,
    changed: bool,
    buffers: Option<Buffers>,
    failed: bool,
    /// The first start of this build ([`first_start_of_build`]): shown for [`FIRST_START_FOR`]
    /// from when it is first drawn, whether it is asked for.
    first: bool,
    first_since: Option<Instant>,
}

impl Advisor {
    /// Whether it is shown now: asked for, or the first start's minute.
    fn on(&self) -> bool {
        advisor_shown().load(Ordering::Relaxed) || self.first
    }

    pub(super) fn new() -> Advisor {
        Advisor {
            since: Instant::now(),
            frames: 0,
            before: Counters::default(),
            lines: Vec::new(),
            changed: false,
            buffers: None,
            failed: false,
            first: first_start_of_build(),
            first_since: None,
        }
    }

    /// A frame was presented.
    pub(super) fn frame(&mut self) {
        if f2_pressed() {
            // On during the first start's minute: kept on. Off: off, that minute too.
            let on = !self.on();
            advisor_shown().store(on, Ordering::Relaxed);
            self.first = false;
            self.changed = true;
        }
        if self.first_since.is_some_and(|at| at.elapsed() >= FIRST_START_FOR) {
            self.first = false;
            self.changed = true;
        }
        if !self.on() {
            self.frames = 0;
            return;
        }
        let now = Instant::now();
        if self.frames == 0 {
            (self.since, self.before) = (now, Counters::now());
        }
        self.frames += 1;
        let elapsed = now - self.since;
        if elapsed < EVERY || self.frames < 2 {
            return;
        }
        let Some(host) = super::host() else { return };
        let frames = f64::from(self.frames - 1);
        let counters = Counters::now();
        let c = counters.since(self.before, frames);
        self.before = counters;
        let ms = elapsed.as_secs_f64() * 1e3 / frames;
        let [budget, used, _, _] = host.video_memory().unwrap_or_default();
        let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
        let dlss = crate::streamline::upscaled_lately().map(|(mode, ..)| mode);
        let dlss = dlss.and_then(|m| {
            ["quality", "balanced", "performance", "ultraperformance", "dlaa"].into_iter().find(|k| m.eq_ignore_ascii_case(k))
        });
        let cap = std::env::var("VICTORY_MENU_FPS").ok().and_then(|v| v.parse::<f64>().ok()).filter(|&c| c < 1000.0);
        let sample = Sample {
            fps: 1e3 / ms.max(0.001),
            ms,
            gpu_ms: ms - (c[1] / 1e3).min(ms),
            wait_ms: c[3] / 1e3,
            making: crate::pipeline::making(),
            dropped: c[8],
            vram: gb(used),
            budget: gb(budget),
            cap: cap.unwrap_or(0.0),
            rays: std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1"),
            dlss,
            framegen: crate::streamline::shown_per_frame(),
        };
        self.lines = advice(&sample);
        self.changed = true;
        (self.since, self.frames) = (now, 1);
    }

    /// Records the copy of the box onto `back` (as [`Panel::draw`]), at the top in the middle;
    /// not while the start's notice has that place.
    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
        notice: bool,
    ) {
        if notice || !self.on() || self.lines.is_empty() || self.failed {
            return;
        }
        if self.first && self.first_since.is_none() {
            self.first_since = Some(Instant::now());
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = scale(height);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, ADVISOR, format, scale);
            self.failed = self.buffers.is_none();
            self.changed = true;
        }
        let Some(buffers) = &mut self.buffers else { return };
        if std::mem::take(&mut self.changed) {
            let mut lines = self.lines.clone();
            lines.resize(ADVICE_LINES, String::new());
            if self.first && !advisor_shown().load(Ordering::Relaxed) {
                lines.extend(FIRST_START.map(str::to_owned));
            }
            lines.resize(ADVISOR.lines as usize, String::new());
            buffers.write(&lines, &[]);
        }
        let (w, _) = size(ADVISOR, scale);
        buffers.copy(&list.list, back, (width.saturating_sub(w) / 2, 0), (width, height));
    }
}

impl Notice {
    /// Whether the start's notice is still due.
    pub(super) fn showing(&self) -> bool {
        !self.done
    }
}

/// Top-center progress box shown ONLY while `VICTORY_LS_PIPELINES=1` is
/// actively pre-creating a pipeline batch (`crate::pipeline::progress_state`).
/// Replaces larp's `overlay` without porting larp's overlay crate.
const PIPELINE_PROGRESS: Shape = Shape {
    columns: 48,
    lines: 2,
    graphs: 0,
};

pub(super) struct PipelineProgress {
    last: Option<(u64, u64)>,
    buffers: Option<Buffers>,
    failed: bool,
}

impl PipelineProgress {
    pub(super) fn new() -> PipelineProgress {
        PipelineProgress {
            last: None,
            buffers: None,
            failed: false,
        }
    }

    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        let Some((made, of)) = crate::pipeline::progress_state() else {
            self.last = None;
            return;
        };
        if self.failed {
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = scale(height);
        let recreated = self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.format, b.scale) != (format, scale));
        if recreated {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, PIPELINE_PROGRESS, format, scale);
            self.failed = self.buffers.is_none();
            self.last = None;
        }
        let Some(buffers) = &mut self.buffers else {
            return;
        };
        if self.last != Some((made, of)) {
            let pct = if of == 0 { 100 } else { (made.saturating_mul(100) / of).min(100) };
            let lines = [
                format!("COMPILING PIPELINES: {made} / {of} ({pct}%)"),
                "YOU CAN CONTINUE ONCE PIPELINES ARE COMPILED".to_owned(),
            ];
            buffers.write(&lines, &[]);
            self.last = Some((made, of));
        }
        let (w, _) = size(PIPELINE_PROGRESS, scale);
        buffers.copy(
            &list.list,
            back,
            (width.saturating_sub(w) / 2, 0),
            (width, height),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character the lines use has its own picture, and no two look
    /// alike.
    #[test]
    fn characters_differ() {
        let used: Vec<u8> = (b'0'..=b'9').chain(b'A'..=b'Z').chain(*b"./- %:").collect();
        for (i, a) in used.iter().enumerate() {
            assert_ne!(glyph(*a), glyph(b'#'), "{} has a picture", *a as char);
            assert!(glyph(*a).iter().all(|row| row >> GLYPH.0 == 0));
            for b in &used[i + 1..] {
                assert_ne!(glyph(*a), glyph(*b), "{} {}", *a as char, *b as char);
            }
        }
    }

    /// The frame generation line fits the box and says what is shown.
    #[test]
    fn generated_frames_are_told() {
        use crate::streamline::FramegenReading::*;
        assert_eq!(generated(27.5, Off), "FRAME GEN OFF");
        assert_eq!(generated(27.5, Dlss(None)), "FRAME GEN ON  WAITING FOR PRESENT");
        assert_eq!(generated(27.5, Dlss(Some(0))), "FRAME GEN ON 0X  SHOWN 0.0 FPS");
        assert_eq!(generated(27.5, Dlss(Some(1))), "FRAME GEN ON 1X  SHOWN 27.5 FPS");
        assert_eq!(generated(27.5, Dlss(Some(2))), "FRAME GEN ON 2X  SHOWN 55.0 FPS");
        assert_eq!(generated(27.5, Fsr), "FSR 3 FRAME GEN ON  TARGET 2X");
        assert!(generated(999.9, Dlss(Some(6))).len() <= COLUMNS as usize);
    }

    /// The upscaling line names DLSS's mode and preset, and fits the box.
    #[test]
    fn the_upscaler_is_told() {
        assert_eq!(upscaler(Some(("quality", Some('K')))), "DLSS QUALITY  PRESET K");
        assert_eq!(upscaler(Some(("ultra performance", None))), "DLSS ULTRA PERFORMANCE");
        assert_eq!(upscaler(None), "DLSS OFF  THE TITLE UPSCALES");
        assert!(upscaler(Some(("ultra performance", Some('M')))).len() <= COLUMNS as usize);
    }

    #[test]
    fn a_box_is_painted() {
        let lines = vec!["I".to_owned(), " i".to_owned()];
        for scale in [1, 2, 4] {
            let (width, height) = size(PANEL, scale);
            let pitch = (width * 4).next_multiple_of(256) as usize;
            let colours = colours(DXGI_FORMAT_R10G10B10A2_UNORM).unwrap();
            let picture = painted(&lines, &[], PANEL, scale, colours, pitch);
            assert_eq!(picture.len(), pitch * height as usize);
            let at = |x: u32, y: u32| &picture[y as usize * pitch + x as usize * 4..][..4];
            // The rim is black, the first letter's top row lit in its middle.
            assert_eq!(at(0, 0), colours[0]);
            assert_eq!(at((RIM + 2) * scale, RIM * scale), colours[1]);
            assert_eq!(at((RIM + 2) * scale + scale - 1, RIM * scale + scale - 1), colours[1]);
            assert_eq!(at(RIM * scale, RIM * scale), colours[0]);
            // Small letters are shown as capitals, a line and a cell on.
            assert_eq!(at((RIM + CELL.0 + 2) * scale, (RIM + CELL.1) * scale), colours[1]);
            // Nothing past a line's end.
            assert_eq!(at((RIM + CELL.0 * 2 + 2) * scale, (RIM + CELL.1) * scale), colours[0]);
        }
    }

    /// A graph's newest sample is its rightmost column, as high as its value;
    /// a column with no sample yet is dark but for the dotted bottom line.
    #[test]
    fn graphs_are_bars_of_their_samples() {
        let lines: Vec<String> = Vec::new();
        let graphs = vec![vec![0.0, 1.0], vec![0.5]];
        let top = RIM + LINES * CELL.1;
        let right = RIM + COLUMNS * CELL.0 - 1;
        let at = |x: u32, y: u32| lit(&lines, &graphs, PANEL, x, y);
        // First graph, newest sample 1.0: lit from its top down.
        assert!(at(right, top));
        assert!(at(right, top + GRAPH - 2));
        // The one before it, 0.0: dark above the bottom line.
        assert!(!at(right - 1, top));
        assert!(!at(right - 1, top + GRAPH - 2));
        // No sample further left: dark.
        assert!(!at(right - 5, top + GRAPH - 2));
        // The bottom line is dotted.
        assert_ne!(at(RIM, top + GRAPH - 1), at(RIM + 1, top + GRAPH - 1));
        // Second graph, 0.5: dark at its top, lit near its bottom.
        let second = top + GRAPH + GRAPH_GAP;
        assert!(!at(right, second));
        assert!(at(right, second + GRAPH - 3));
        // The gap between graphs is dark.
        assert!(!at(right, top + GRAPH));
        // The box holds the graphs.
        let (_, height) = size(PANEL, 1);
        assert_eq!(height, top + GRAPHS * (GRAPH + GRAPH_GAP) + RIM);
    }

    /// CPU use in percent: the game's of all processors, the PC's of its
    /// busy time.
    #[test]
    fn cpu_use_is_told_in_percent() {
        // One second on 4 processors; the game used 2 s of CPU; the PC was
        // idle 1 s of 4.
        let (game, pc) = cpu_percent((0, 0, 0), (20_000_000, 10_000_000, 40_000_000), 1.0, 4.0);
        assert!((game - 50.0).abs() < 1e-6);
        assert!((pc - 75.0).abs() < 1e-6);
        assert_eq!(cpu_percent((5, 5, 5), (5, 5, 5), 1.0, 4.0), (0.0, 0.0));
    }

    /// The PC's lines and the legend fit the box.
    #[test]
    fn the_pc_lines_fit() {
        let pc = Pc { cpu_game: 100.0, cpu_pc: 100.0, free: 127 << 30, total: 128 << 30, commit_left: 199 << 30 };
        for line in pc_lines(pc).iter().map(String::as_str).chain([LEGEND]) {
            assert!(line.len() <= COLUMNS as usize, "{line}");
        }
    }

    #[test]
    fn counters_that_went_back_to_nothing_count_from_there() {
        let (mut a, mut b) = (Counters::default(), Counters::default());
        (a.0[0], b.0[0]) = (10, 30);
        (a.0[1], b.0[1]) = (50, 20);
        let c = b.since(a, 10.0);
        assert_eq!((c[0], c[1]), (2.0, 2.0));
    }

    #[test]
    fn the_advisor_names_what_limits_the_frame_rate() {
        let base = Sample {
            fps: 20.0,
            ms: 50.0,
            gpu_ms: 46.0,
            wait_ms: 1.0,
            budget: 10.0,
            vram: 6.0,
            rays: true,
            dlss: Some("quality"),
            ..Sample::default()
        };
        let lines = advice(&base);
        assert!(lines[1].starts_with("LIMIT: YOUR GPU"), "{lines:?}");
        assert!(lines[2].contains("TURN OFF RAY TRACING"), "{lines:?}");
        let cpu = advice(&Sample { gpu_ms: 20.0, ..base });
        assert!(cpu[1].starts_with("LIMIT: YOUR CPU") && cpu[1].contains("WAITS 30"), "{cpu:?}");
        let busy = advice(&Sample { making: 40, dropped: 12.0, vram: 10.0, ..base });
        assert!(busy[1].starts_with("LIMIT: 40 SHADERS") && busy[3].starts_with("ALSO: YOUR GPU") && busy[5].starts_with("ALSO: VIDEO MEMORY"), "{busy:?}");
        assert_eq!(busy.len(), ADVICE_LINES);
        let skipped = advice(&Sample { dropped: 47.0, ..base });
        assert!(skipped[3].starts_with("NOTE: 47 DRAWS SKIPPED"), "{skipped:?}");
        let capped = advice(&Sample { fps: 60.0, ms: 16.7, cap: 60.0, ..base });
        assert!(capped[1].contains("CAP"), "{capped:?}");
        let compiling = advice(&Sample { making: 247, gpu_ms: 39.0, ..base });
        assert!(compiling[1].starts_with("LIMIT: 247 SHADERS") && !compiling.iter().any(|l| l.contains("CPU")), "{compiling:?}");
        let first = FIRST_START.map(str::to_owned);
        for line in lines.iter().chain(&cpu).chain(&busy).chain(&skipped).chain(&capped).chain(&compiling).chain(&first) {
            assert!(line.len() <= ADVISOR.columns as usize, "{line}");
            assert!(line.bytes().all(|b| b == b' ' || glyph(b) != glyph(b'~')), "{line}");
        }
    }

    #[test]
    fn update_banner_version_compare_and_tag_extract() {
        assert_eq!(parse_stage_version("stage18"), Some((18, 0)));
        assert_eq!(parse_stage_version("stage17.2"), Some((17, 2)));
        assert_eq!(parse_stage_version("v2.1"), Some((2, 1)));
        assert!(is_newer_release("stage18", "stage19"));
        assert!(is_newer_release("stage18", "stage18.1"));
        assert!(!is_newer_release("stage18", "stage18"));
        assert!(!is_newer_release("stage18", "stage17.2"));
        assert_eq!(
            extract_tag_name(r#"{"id":123,"tag_name":"stage19","name":"Stage 19"}"#),
            Some("stage19".to_owned())
        );
        assert_eq!(extract_tag_name(r#"{"tag_name": "stage18.1"}"#), Some("stage18.1".to_owned()));
        assert_eq!(extract_tag_name(r#"{"name":"no tag"}"#), None);
        // Verify all banner strings only use printable glyphs in `font::glyph`.
        for line in [
            "OLD VERSION (STAGE18 -> STAGE19 AVAILABLE)",
            "RUN UPDATE-VICTORY.CMD TO UPDATE AUTOMATICALLY",
            "OR DOWNLOAD LATEST ON GITHUB: TOLIMANL/VICTORY-HYDRA",
        ] {
            assert!(line.len() <= UPDATE_BANNER_COLUMNS as usize, "{line}");
            assert!(line.bytes().all(|b| b == b' ' || glyph(b) != glyph(b'~')), "{line}");
        }
    }

    #[test]
    fn frame_history_60s_window_lows_longest_and_stutters() {
        let mut h = FrameHistory::new();
        assert_eq!(h.metrics().sample_count, 0);

        // Ignore invalid inputs without corrupting state.
        h.push(0.0);
        h.push(-5.0);
        h.push(f32::NAN);
        h.push(f32::INFINITY);
        assert_eq!(h.metrics().sample_count, 0);

        // Push 1000 frames: 988 normal (16.0 ms), 10 medium stutters (60.0 ms),
        // 1 heavy stutter (120.0 ms), 1 worst stutter (200.0 ms).
        // Total duration ~ 16.7 s (< 60 s window -> all 1000 retained).
        for _ in 0..988 {
            h.push(16.0);
        }
        for _ in 0..10 {
            h.push(60.0);
        }
        h.push(120.0);
        h.push(200.0);

        let m = h.metrics();
        assert_eq!(m.sample_count, 1000);
        assert_eq!(m.stutters_50, 12);
        assert_eq!(m.stutters_100, 2);
        assert!((m.longest_ms - 200.0).abs() < 1e-3);
        // 0.1% of 1000 = 1 frame -> 200.0 ms -> 5.0 FPS
        assert!((m.low_01pct_ms - 200.0).abs() < 1e-3);
        assert!((m.low_01pct_fps - 5.0).abs() < 1e-3);
        // 1% of 1000 = 10 slowest frames: 200 + 120 + 8*60 = 800 / 10 = 80.0 ms -> 12.5 FPS
        assert!((m.low_1pct_ms - 80.0).abs() < 1e-3);
        assert!((m.low_1pct_fps - 12.5).abs() < 1e-3);

        // Push > 60 seconds of clean 20.0 ms frames (3200 * 20 ms = 64 s) -> old stutters evict!
        for _ in 0..3200 {
            h.push(20.0);
        }
        let m2 = h.metrics();
        assert_eq!(m2.stutters_50, 0);
        assert_eq!(m2.stutters_100, 0);
        assert!((m2.avg_ms - 20.0).abs() < 0.1);
        assert!((m2.avg_fps - 50.0).abs() < 0.2);
        assert!((m2.low_1pct_ms - 20.0).abs() < 0.1);
    }

    #[test]
    fn f3_mode_cycle_and_initial_states() {
        // Started with unset / 0 / off / false: Off -> Compact -> Full -> Off
        for raw in [None, Some(""), Some("0"), Some("off"), Some("FALSE"), Some("garbage")] {
            assert_eq!(PanelMode::parse_env(raw), PanelMode::Off, "raw={raw:?}");
        }
        let mut m = PanelMode::initial(false);
        assert_eq!(m, PanelMode::Off);
        assert!(!m.is_visible());
        m = m.next();
        assert_eq!(m, PanelMode::Compact);
        assert!(m.is_visible());
        m = m.next();
        assert_eq!(m, PanelMode::Full);
        assert!(m.is_visible());
        m = m.next();
        assert_eq!(m, PanelMode::Off);

        // Started with VICTORY_PANEL=1 / on / true / compact: Compact -> Full -> Off -> Compact
        for raw in [Some("1"), Some("on"), Some("TRUE"), Some("compact"), Some(" COMPACT ")] {
            assert_eq!(PanelMode::parse_env(raw), PanelMode::Compact, "raw={raw:?}");
        }
        let mut m1 = PanelMode::initial(true);
        assert_eq!(m1, PanelMode::Compact);
        assert!(m1.is_visible());
        m1 = m1.next();
        assert_eq!(m1, PanelMode::Full);
        m1 = m1.next();
        assert_eq!(m1, PanelMode::Off);
        m1 = m1.next();
        assert_eq!(m1, PanelMode::Compact);

        // Started with VICTORY_PANEL=full: Full -> Off -> Compact -> Full
        for raw in [Some("full"), Some("FULL"), Some(" Full ")] {
            assert_eq!(PanelMode::parse_env(raw), PanelMode::Full, "raw={raw:?}");
        }
        let mut mf = PanelMode::parse_env(Some("full"));
        assert_eq!(mf, PanelMode::Full);
        assert!(mf.is_visible());
        mf = mf.next();
        assert_eq!(mf, PanelMode::Off);
        mf = mf.next();
        assert_eq!(mf, PanelMode::Compact);
        mf = mf.next();
        assert_eq!(mf, PanelMode::Full);

        assert_eq!(PanelMode::from_u8(0), PanelMode::Off);
        assert_eq!(PanelMode::from_u8(1), PanelMode::Compact);
        assert_eq!(PanelMode::from_u8(2), PanelMode::Full);
        assert_eq!(PanelMode::from_u8(99), PanelMode::Off);
    }

    #[test]
    fn bar_segment_allocation_sums_accurately_and_never_panics() {
        // Exact full bar: 3 equal thirds across 100 px -> sums to exactly 100
        let w = allocate_bar_segments(100, 3.0, &[1.0, 1.0, 1.0]);
        assert_eq!(w.iter().sum::<u32>(), 100);
        assert_eq!(w, vec![34, 33, 33]);

        // Partial bar: 25 + 25 out of 100 -> 50 px total
        let partial = allocate_bar_segments(200, 100.0, &[25.0, 25.0]);
        assert_eq!(partial, vec![50, 50]);

        // Overflow (sum > scale): scales down cleanly and sums exactly to bar_width
        let over = allocate_bar_segments(120, 50.0, &[60.0, 60.0]);
        assert_eq!(over.iter().sum::<u32>(), 120);
        assert_eq!(over, vec![60, 60]);

        // Degenerate / invalid inputs never panic and never exceed bar_width
        assert_eq!(allocate_bar_segments(0, 100.0, &[50.0, 50.0]), vec![0, 0]);
        assert_eq!(allocate_bar_segments(100, 0.0, &[50.0, 50.0]), vec![0, 0]);
        assert_eq!(allocate_bar_segments(100, f64::NAN, &[50.0]), vec![0]);
        assert_eq!(allocate_bar_segments(100, -10.0, &[50.0]), vec![0]);
        let mixed = allocate_bar_segments(100, 100.0, &[f64::NAN, -5.0, f64::INFINITY, 40.0, 60.0]);
        assert_eq!(mixed, vec![0, 0, 0, 40, 60]);
        assert!(allocate_bar_segments(344, 1e18, &[1e18, 1e18]).iter().sum::<u32>() <= 344);
    }

    #[test]
    fn pixel_format_encoder_packs_all_dxgi_formats() {
        let rgb = 0x38BDF8;
        assert_eq!(
            pack_pixel(DXGI_FORMAT_R8G8B8A8_UNORM, rgb),
            Some(([0x38, 0xBD, 0xF8, 0xFF, 0, 0, 0, 0], 4))
        );
        assert_eq!(
            pack_pixel(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, rgb),
            Some(([0x38, 0xBD, 0xF8, 0xFF, 0, 0, 0, 0], 4))
        );
        assert_eq!(
            pack_pixel(DXGI_FORMAT_B8G8R8A8_UNORM, rgb),
            Some(([0xF8, 0xBD, 0x38, 0xFF, 0, 0, 0, 0], 4))
        );
        assert_eq!(
            pack_pixel(DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, rgb),
            Some(([0xF8, 0xBD, 0x38, 0xFF, 0, 0, 0, 0], 4))
        );
        let ten = pack_pixel(DXGI_FORMAT_R10G10B10A2_UNORM, 0xFFFFFF).unwrap();
        assert_eq!(ten.1, 4);
        assert_eq!(u32::from_le_bytes([ten.0[0], ten.0[1], ten.0[2], ten.0[3]]), 0xFFFF_FFFF);

        let f16 = pack_pixel(DXGI_FORMAT_R16G16B16A16_FLOAT, 0xFF0000).unwrap();
        assert_eq!(f16.1, 8);
        assert_eq!(&f16.0, &[0, 0x3C, 0, 0, 0, 0, 0, 0x3C]);

        assert!(pack_pixel(DXGI_FORMAT_UNKNOWN, rgb).is_none());
        assert!(panel_bpp(DXGI_FORMAT_UNKNOWN).is_none());
    }

    fn sample_snapshot() -> PanelSnapshot {
        PanelSnapshot {
            frames: FrameMetrics {
                sample_count: 1200,
                avg_fps: 48.5,
                avg_ms: 20.6,
                low_1pct_ms: 42.0,
                low_1pct_fps: 23.8,
                low_01pct_ms: 68.5,
                low_01pct_fps: 14.6,
                longest_ms: 112.4,
                stutters_50: 4,
                stutters_100: 1,
            },
            recent_ms: (0..172)
                .map(|i| match i {
                    150 => 64.0,
                    165 => 112.4,
                    _ => 18.0 + (i % 7) as f32,
                })
                .collect(),
            fps_cap: 60.0,
            fg_multiplier: 2,
            fg_label: "DLSS 2X".to_owned(),
            upscaler_label: "DLSS QUALITY K".to_owned(),
            rt_label: "HW",
            vram_used: 9_200 << 20,
            vram_kept_limit: 10_500 << 20,
            vram_budget: 11_200 << 20,
            shared_used: 420 << 20,
            shared_budget: 16_384 << 20,
            proc_ws: 9_800 << 20,
            proc_commit: 11_400 << 20,
            pc_free: 12_000 << 20,
            pc_total: 32_768 << 20,
            pc_commit_left: 18_500 << 20,
            pool_textures: 3_100 << 20,
            pool_streamed: 1_500 << 20,
            pool_geometry: 1_300 << 20,
            pool_copies: 900 << 20,
            pool_fed_heap: 256 << 20,
            pool_rt: 680 << 20,
            pool_bind: 180 << 20,
            pool_other: 120 << 20,
            heaps_free: 320 << 20,
            vram_unaccounted: 844 << 20,
            pc_pool_copies: 1_024 << 20,
            pc_pool_upload_rb: 384 << 20,
            audio_heap_bytes: 256 << 20,
            gpu_busy_pct: 91.0,
            gpu_busy_ms: 18.7,
            gpu_idle_ms: 1.9,
            gpu_wait_ms: 1.2,
            gpu_passes: Some((15.4, 2.1, 1.2)),
            gpu_prelude_ms: 0.9,
            gpu_pass_breakdown: Some(crate::panel_stats::GpuPassBreakdown {
                passes: [2.4, 4.1, 5.2, 1.3, 1.9, 1.1, 0.5, 0.8],
                prelude_ms: 0.9,
                bvh_ms: 1.4,
            }),
            upload_mb_f: 11.4,
            copy_back_mb_f: 1.8,
            pcie_mb_s: 640.0,
            pcie_is_nvml: true,
            cpu_game_pct: 52.0,
            cpu_pc_pct: 68.0,
            prep_ms: 4.3,
            texture_ms: 0.9,
            copy_ms: 1.9,
            copy_back_ms: 0.8,
            thin_ms: 1.5,
            thin_calls: 128.0,
            thin_threads: 8,
            record_ms: 2.2,
            rec_threads: 6,
            thin_on: true,
            in_flight: 2,
            draws: 4320.0,
            pso_total: 5280,
            pso_compiling: 3,
            dropped_draws: 1.5,
            stream_reqs: 12,
            stream_mb: 340.0,
            tex_due: 8,
            tex_waiting: 2,
            ls_heapfeed_on: true,
            ls_heapfeed_mb_f: 4.5,
            ls_texevents_on: true,
            ls_texevents_managed: 412,
            ls_texevents_dirty: 6,
            ls_finals_on: true,
            ls_finals_hits: 920,
            ls_slotfree_on: true,
            ls_slotfree_waiting: 148,
            ls_made_on: true,
            ls_made_allocs_f: 1.4,
            lat_valid: true,
            lat_ttp_ms: 14.2,
            lat_gpu_ms: 26.8,
            lat_disp_ms: 34.1,
            reflex_on: true,
            panel_cost_us: 14.0,
            rage_watches: vec!["CAM 102.4 88.1 12.0".to_owned()],
        }
    }

    #[test]
    fn panel_log_line_formats_all_required_fields() {
        let snap = sample_snapshot();
        let line = format_panel_log_line(&snap);
        for token in [
            "fps=48.5",
            "ms=20.6",
            "low1=23.8(42.0ms)",
            "low01=14.6(68.5ms)",
            "stut50=4",
            "stut100=1",
            "vram=",
            "ram=",
            "gpu=91%(18.7ms)",
            "gpu_p=sh:2.4,gb:4.1,lt:5.2,wt:1.3,po:1.9,dl:1.1,ui:0.5,ot:0.8,pr:0.9,bv:1.4",
            "vram_cat=tex:3100M,strm:1500M,geom:1300M,copy:900M,drv:844M,rt:680M,freeh:320M,our:300M,heap:256M",
            "ram_cat=copy:1024M,up_rb:384M,audio:256M,ours:9736M,pc_oth:9368M,free:12000M",
            "copy=13.2MB/f(640MB/s)",
            "prep=4.3ms",
            "thin=1.5ms(128)",
            "pso=5280/3",
            "drop=1.5",
            "lat=14.2/26.8/34.1ms(rfx=on)",
            "ls=hf=4.5MB/f,te=412/6,fin=920,sf=148w,made=1.4/f",
            "panel=14us",
        ] {
            assert!(line.contains(token), "missing `{token}` in `{line}`");
        }
        assert!(!line.contains("NaN") && !line.contains("inf"), "{line}");

        // Fallback when VICTORY_PASS_METER=0 (only per-list timestamps active)
        let mut fallback = sample_snapshot();
        fallback.gpu_pass_breakdown = None;
        let line_fb = format_panel_log_line(&fallback);
        assert!(
            line_fb.contains("gpu_p=title:15.4,prel:0.9,sync:2.1,chk:1.2"),
            "unexpected fallback gpu_p in `{line_fb}`"
        );
    }

    #[test]
    fn gpu_pass_bar_and_fallback_list_bar_render_cleanly() {
        let mut snap = sample_snapshot();
        snap.rage_watches.clear();

        // 1. Per-pass breakdown active -> SHAD..OTH + IDLE
        let (_, segs) = gpu_bar_segments(&snap);
        let names: Vec<&str> = segs.iter().map(|s| s.name).collect();
        assert_eq!(names.len(), 9);
        assert_eq!(names[0], "LGHT"); // largest pass (5.2ms) comes first
        assert_eq!(names[1], "GBUF"); // second largest (4.1ms)
        assert_eq!(*names.last().unwrap(), "IDLE");
        for req in ["SHAD", "GBUF", "LGHT", "WATR", "POST", "DLSS", "UI", "OTH", "IDLE"] {
            assert!(names.contains(&req), "missing GPU pass segment {req} in {names:?}");
        }
        let full_pass = render_full(&snap);
        assert_eq!(full_pass.w, PANEL_W);
        assert_eq!(full_pass.h, 492);
        assert_eq!(full_pass.missing_glyphs, 0);
        for col in [
            pal::PASS_SHADOW,
            pal::PASS_GBUFFER,
            pal::PASS_LIGHT,
            pal::PASS_WATER,
            pal::PASS_POST,
            pal::PASS_DLSS,
            pal::PASS_UI,
        ] {
            assert!(full_pass.px.contains(&col), "expected pass color {col:#x} in Full panel");
        }
        assert_eq!(panel_scale(720, full_pass.h), 1);
        assert_eq!(panel_scale(1080, full_pass.h), 2);

        // 2. VICTORY_PASS_METER=0 fallback -> TITLE, PREL, SYNC, CHK, IDLE (never empty)
        snap.gpu_pass_breakdown = None;
        let (_, fb_segs) = gpu_bar_segments(&snap);
        let fb_names: Vec<&str> = fb_segs.iter().map(|s| s.name).collect();
        assert_eq!(fb_names, vec!["TITLE", "PREL", "SYNC", "CHK", "IDLE"]);
        let full_fb = render_full(&snap);
        assert_eq!(full_fb.w, PANEL_W);
        assert_eq!(full_fb.h, 474);
        assert_eq!(full_fb.missing_glyphs, 0);
        assert!(full_fb.px.contains(&pal::GPU_PRELUDE));
    }

    #[test]
    fn vram_and_ram_bars_expose_full_categories_including_audio() {
        let snap = sample_snapshot();
        let (_, _, v_segs) = vram_bar_segments(&snap);
        let v_names: Vec<&str> = v_segs.iter().map(|s| s.name).collect();
        for req in ["TEX", "STRM", "GEOM", "COPY", "HEAP", "RT", "OUR", "FREEH", "DRV", "AVAIL"] {
            assert!(v_names.contains(&req), "missing VRAM segment {req} in {v_names:?}");
        }
        assert_eq!(*v_names.last().unwrap(), "AVAIL");

        let (_, r_segs) = ram_bar_segments(&snap);
        let r_names: Vec<&str> = r_segs.iter().map(|s| s.name).collect();
        assert_eq!(r_names, vec!["COPY", "UP/RB", "AUDIO", "OURS", "PC_OTH", "FREE"]);
        let audio_seg = r_segs.iter().find(|s| s.name == "AUDIO").unwrap();
        assert!((audio_seg.value - (256u64 << 20) as f64).abs() < 1.0);
    }

    #[test]
    fn compact_and_full_render_smoke_and_timing() {
        let snap = sample_snapshot();

        let t0 = Instant::now();
        let compact = render_compact(&snap);
        let compact_us = t0.elapsed().as_micros();
        assert_eq!(compact.w, PANEL_W);
        assert_eq!(compact.h, 78);
        assert_eq!(compact.missing_glyphs, 0, "compact rendered unknown glyph");
        assert_eq!(compact.pixel(0, 0), Some(pal::BORDER));
        assert!(compact.px.iter().any(|&p| p != pal::BG && p != pal::BORDER));

        let t1 = Instant::now();
        let full = render_full(&snap);
        let full_us = t1.elapsed().as_micros();
        assert_eq!(full.w, PANEL_W);
        assert_eq!(full.h, 513);
        assert_eq!(full.missing_glyphs, 0, "full rendered unknown glyph");
        assert_eq!(full.pixel(0, 0), Some(pal::BORDER));

        // Verify multi-color palette richness across bars, headers, and legends.
        let unique: std::collections::HashSet<u32> = full.px.iter().copied().collect();
        assert!(unique.len() >= 14, "expected rich multi-color dashboard, got {} colors", unique.len());

        // Encode into every supported DXGI format and verify 256-byte row pitch alignment.
        let mut buf = Vec::new();
        for fmt in [
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
            DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        ] {
            let (w, h, pitch) = full.encode(fmt, 2, &mut buf).expect("supported format");
            assert_eq!(w, full.w * 2);
            assert_eq!(h, full.h * 2);
            assert_eq!(pitch % 256, 0);
            assert_eq!(buf.len(), pitch as usize * h as usize);
        }
        eprintln!("S16 CPU render smoke: compact={}us full={}us", compact_us, full_us);
    }

    #[test]
    fn frame_ring_lock_free_push_and_drain() {
        let ring = FrameRing::new();
        let mut hist = FrameHistory::new();
        for i in 1..=700u32 {
            ring.push_us(16_000 + (i % 100));
        }
        // Capacity is 512: draining keeps the newest 512 without panicking or looping.
        let drained = ring.drain(&mut hist);
        assert_eq!(drained, FRAME_RING_CAP as u64);
        assert_eq!(hist.metrics().sample_count, FRAME_RING_CAP);
        assert_eq!(ring.drain(&mut hist), 0);
    }
}
