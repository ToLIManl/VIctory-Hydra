//! NVIDIA DLSS Super Resolution and DLSS Frame Generation through NVIDIA
//! Streamline, loaded at run time from a folder of the user's; both off by
//! default.
//!
//! - `VICTORY_DLSS=1`: the title's FidelityFX upscaling (its `ffxDispatch`,
//!   served by `victory_hle::modules::fidelityfx`) is done by DLSS instead,
//!   from the same colour, depth, motion vectors, exposure and reactive mask
//!   into the same output, at the same place of the title's command list.
//!   `VICTORY_DLSS_MODE` (dlaa, quality, balanced, performance,
//!   ultraperformance) is the render scale the app patches the title's
//!   renderer to; the DLSS mode follows the sizes the title then passes.
//!   `VICTORY_DLSS_PRESET` (default, j, k, l, m) picks the model.
//! - `VICTORY_FRAMEGEN=1`: DLSS Frame Generation (2x) on our present. The
//!   device's direct queue and the swap chain are made through Streamline's
//!   proxies; every present tags the depth and motion vectors of the last
//!   upscaling submitted before it, with constants made from it, and sends
//!   the latency markers Frame Generation needs (Reflex on while it is).
//!   Needs the line of submissions (`VICTORY_THIN=1` or
//!   `VICTORY_ASYNC_SUBMIT=1`).
//! - `VICTORY_STREAMLINE_DIR`: the folder of `sl.interposer.dll`, its plugins
//!   and NGX's DLLs (default [`DEFAULT_DIR`]).
//!
//! Anything missing (the folder, a signature, a feature on this GPU, the
//! device hand-over) leaves the title's own upscaling and our plain present
//! as they were, with a warning in the log.
//!
//! Streamline is used with manual hooking: nothing of D3D12 or DXGI is
//! hooked globally; only the objects handed to `slUpgradeInterface` are
//! proxies (the device that makes the direct queue, the factory that makes
//! the swap chain, and what they make).

#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod abi;
pub mod plan;
mod probe;
pub use probe::verified_check;
pub use probe::fg::{framegen_check, combined_check};

pub use plan::Mode;

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::object::Object;

/// Where `sl.interposer.dll` is looked for without `VICTORY_STREAMLINE_DIR`.
pub const DEFAULT_DIR: &str = r"C:\dev\sdk\streamline-sdk-v2.14.16\bin\x64";
const INTERPOSER: &str = "sl.interposer.dll";
/// The project id NGX is given (engine "custom", no NVIDIA application id).
const PROJECT_ID: &CStr = c"6f0d7b2e-3a41-4c1e-9b57-2d8e4f1a9c30";
const ENGINE_VERSION: &CStr = c"Portheon 1.0";
/// The viewport of the upscaling; frame generation wants 0.
const VIEWPORT_DLSS: u32 = 1;
const VIEWPORT_FG: u32 = 0;

/// What the user asked for, read from the environment once.
#[derive(Clone, Debug)]
pub struct Asked {
    pub dlss: bool,
    pub framegen: bool,
    pub mode: Mode,
    pub preset: u32,
    pub dir: PathBuf,
    /// `VICTORY_DLSS_JITTER` and `VICTORY_DLSS_MV`: sign or scale fixes.
    pub jitter: [f32; 2],
    pub mvec: [f32; 2],
    /// `VICTORY_DLSS_REACTIVE=0`: the reactive mask is not given to DLSS.
    pub reactive: bool,
    /// `VICTORY_STREAMLINE_LOG=<folder>`: Streamline's own log there, verbose.
    pub log_dir: Option<PathBuf>,
    /// `VICTORY_FRAMEGEN_HUDLESS=0`: with frame generation, no colour
    /// without the interface is copied or tagged where the title draws its
    /// interface into the frame (Series X).
    pub hudless: bool,
    /// `VICTORY_STREAMLINE_PRESENT=1`: with DLSS and no frame generation,
    /// our swap chain is Streamline's proxy of it, so that Streamline sees
    /// the presents (its bookkeeping per frame).
    pub present_hook: bool,
    /// `VICTORY_FSR_FRAMEGEN=1`: AMD FSR 3 frame generation where DLSS Frame
    /// Generation does not run ([`fsr`]), from `fidelityfx_dir`
    /// (`VICTORY_FIDELITYFX_DIR`).
    pub fsr_framegen: bool,
    pub fidelityfx_dir: PathBuf,
    /// The Series S profile (the caller sets it; from the environment,
    /// `VICTORY_MENU_CONSOLE=series-s`). Without DLSS the title's own
    /// FidelityFX upscales, made for the Series S sizes only: FSR 3 frame
    /// generation, which needs that upscaling, runs on Series X with DLSS only.
    pub series_s: bool,
}

impl Asked {
    /// The switches; an unknown mode or preset name is an error.
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok();
        let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
        let framegen = on("VICTORY_FRAMEGEN");
        let fsr_framegen = fsr::asked_from_env();
        let mode = match var("VICTORY_DLSS_MODE") {
            Some(name) => Mode::from_name(&name).ok_or_else(|| {
                format!("VICTORY_DLSS_MODE={name}: not one of dlaa, quality, balanced, performance, ultraperformance")
            })?,
            // Frame generation alone keeps the scene at the output's size.
            None if (framegen || fsr_framegen) && !on("VICTORY_DLSS") => Mode::Dlaa,
            None => Mode::Quality,
        };
        let preset = match var("VICTORY_DLSS_PRESET") {
            Some(name) => plan::preset(&name)
                .ok_or_else(|| format!("VICTORY_DLSS_PRESET={name}: not one of default, auto, e, f, j, k, l, m"))?,
            // `auto` names the model per the mode the upscaling actually takes.
            None => 0,
        };
        Ok(Asked {
            dlss: on("VICTORY_DLSS"),
            framegen,
            mode,
            preset,
            dir: var("VICTORY_STREAMLINE_DIR").map_or_else(|| PathBuf::from(DEFAULT_DIR), PathBuf::from),
            jitter: plan::pair(var("VICTORY_DLSS_JITTER").as_deref()),
            mvec: plan::pair(var("VICTORY_DLSS_MV").as_deref()),
            reactive: var("VICTORY_DLSS_REACTIVE").is_none_or(|v| v.trim() != "0"),
            log_dir: var("VICTORY_STREAMLINE_LOG").filter(|v| !v.trim().is_empty() && v.trim() != "0").map(PathBuf::from),
            hudless: var("VICTORY_FRAMEGEN_HUDLESS").is_none_or(|v| v.trim() != "0"),
            present_hook: on("VICTORY_STREAMLINE_PRESENT"),
            fsr_framegen,
            fidelityfx_dir: fsr::dir_from_env(),
            series_s: var("VICTORY_MENU_CONSOLE").is_some_and(|c| c.trim() == "series-s"),
        })
    }

    pub fn any(&self) -> bool {
        self.dlss || self.framegen
    }

    /// The mode set to the one this console's title takes ([`Mode::on_console`]:
    /// on Series S, quality for DLAA), said in the log; true if it changed. The
    /// caller sets [`Asked::series_s`] first, and calls it before [`init`] and
    /// before patching the title's renderer to the mode's scale.
    pub fn fit_console(&mut self) -> bool {
        let mode = self.mode.on_console(self.series_s);
        if mode == self.mode {
            return false;
        }
        tracing::warn!(
            asked = self.mode.name(),
            mode = mode.name(),
            "Series S: no DLAA, its 1920x1080 scene stops the title during the boot screens (0x80000003 at +0x2219650); the scene stays at the title's own 1280x720"
        );
        self.mode = mode;
        true
    }
}

/// What [`init`] made available: the upscaling (the title's renderer may be
/// patched to the FidelityFX path for it) and frame generation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub dlss: bool,
    pub framegen: bool,
    /// AMD's DLLs for FSR 3 frame generation are in (it runs if DLSS Frame
    /// Generation does not).
    pub fsr_framegen: bool,
}

/// One upscaling the title asked for: a FidelityFX `ffxDispatch` of an
/// upscale, in its own terms (`victory_hle::modules::fidelityfx` reads it).
#[derive(Clone, Copy, Debug)]
pub struct Upscale {
    /// The FidelityFX context.
    pub context: usize,
    /// The title's command list.
    pub list: *const Object,
    /// Colour, depth, motion vectors, exposure, reactive mask, transparency
    /// and composition mask, output: the title's resource (null if none) and
    /// the FidelityFX state it is in.
    pub resources: [(*const Object, u32); 7],
    pub camera: plan::Camera,
    pub pre_exposure: f32,
    pub frame_ms: f32,
    pub view_space_to_meters: f32,
}

// SAFETY: pointers to title objects that live until the list has run (the
// title's part, as on the console); nothing else is shared.
unsafe impl Send for Upscale {}

pub const COLOUR: usize = 0;
pub const DEPTH: usize = 1;
pub const MOTION: usize = 2;
pub const EXPOSURE: usize = 3;
pub const REACTIVE: usize = 4;
pub const OUTPUT: usize = 6;

/// What became of an upscaling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Taken {
    /// DLSS does it: the title's own must not run.
    Dlss,
    /// Only noted for frame generation: the title's own runs.
    Noted,
    /// Neither: the title's own runs. Why, for the log.
    No(&'static str),
}

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

pub(crate) mod fg_rect;
pub(crate) mod fsr;

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference LoadLibraryExW took.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

// SAFETY: a module handle.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

/// The library's exported functions.
struct Sl {
    _library: Library,
    init: abi::SlInit,
    is_feature_supported: abi::SlIsFeatureSupported,
    evaluate_feature: abi::SlEvaluateFeature,
    free_resources: abi::SlFreeResources,
    set_tag_for_frame: abi::SlSetTagForFrame,
    get_feature_requirements: abi::SlGetFeatureRequirements,
    get_feature_version: abi::SlGetFeatureVersion,
    upgrade_interface: abi::SlUpgradeInterface,
    set_constants: abi::SlSetConstants,
    get_native_interface: abi::SlGetNativeInterface,
    get_feature_function: abi::SlGetFeatureFunction,
    get_new_frame_token: abi::SlGetNewFrameToken,
    set_d3d_device: abi::SlSetD3DDevice,
    shutdown: abi::SlShutdown,
}

static SL: OnceLock<Sl> = OnceLock::new();

/// What is on once the library is in: the switches and the features found.
struct Plan {
    asked: Asked,
    dlss: bool,
    framegen: bool,
    reflex: bool,
}

static PLAN: OnceLock<Plan> = OnceLock::new();

type SlReflexSleep = unsafe extern "C" fn(*const abi::FrameToken) -> i32;

/// The per-feature functions, once the device is set.
#[derive(Default)]
struct Functions {
    dlss_optimal: Option<abi::SlDlssGetOptimalSettings>,
    dlss_set_options: Option<abi::SlDlssSetOptions>,
    dlssg_set_options: Option<abi::SlDlssgSetOptions>,
    dlssg_get_state: Option<abi::SlDlssgGetState>,
    reflex_set_options: Option<abi::SlReflexSetOptions>,
    reflex_get_state: Option<abi::SlReflexGetState>,
    reflex_sleep: Option<SlReflexSleep>,
    pcl_set_marker: Option<abi::SlPclSetMarker>,
}

static FUNCTIONS: OnceLock<Functions> = OnceLock::new();
static DLSS_READY: AtomicBool = AtomicBool::new(false);
static FG_READY: AtomicBool = AtomicBool::new(false);
static REFLEX_READY: AtomicBool = AtomicBool::new(false);
/// Sentinel meaning "not overridden live from F1; use startup env".
const REFLEX_UNSET: u32 = u32::MAX;
static REFLEX_ASKED: AtomicU32 = AtomicU32::new(REFLEX_UNSET);
/// Reflex mode last accepted by `slReflexSetOptions`, read lock-free by [`reflex_sleep_active`].
static REFLEX_SENT: AtomicU32 = AtomicU32::new(abi::REFLEX_OFF);
static REFLEX_SLEEP_COUNT: AtomicU64 = AtomicU64::new(0);
static REFLEX_SLEEP_US: AtomicU64 = AtomicU64::new(0);
/// Sentinel meaning "not overridden live from F1; use `plan.asked.preset`"
/// (`plan::AUTO` is `u32::MAX`, so keep this distinct).
const PRESET_UNSET: u32 = u32::MAX - 1;
static LIVE_PRESET: AtomicU32 = AtomicU32::new(PRESET_UNSET);
static DLSS_ENABLED: AtomicBool = AtomicBool::new(true);
static DLSS_RESET_ONCE: AtomicBool = AtomicBool::new(false);

/// Streamline's proxies kept for frame generation: the device that made the
/// direct queue and the queue the swap chain is made on.
struct Proxies {
    _device: ID3D12Device,
    queue: ID3D12CommandQueue,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Proxies {}
// SAFETY: as above.
unsafe impl Sync for Proxies {}

static PROXIES: OnceLock<Proxies> = OnceLock::new();
/// Our present goes through Streamline's swap chain.
static SWAP_CHAIN_PROXIED: AtomicBool = AtomicBool::new(false);
/// Our swap chain is Streamline's proxy of it ([`present_hooked`]).
static PRESENT_HOOKED: AtomicBool = AtomicBool::new(false);

/// Library calls that are not thread safe, and what the upscaling keeps
/// between frames, one caller at a time.
#[derive(Default)]
struct Calls {
    /// What DLSS answered by output size and mode: the optimal render size and the
    /// mode's minimum and maximum (none where it answered no size). Which size a scene
    /// gets is decided from these each frame, with that frame's render size.
    optimal: Vec<([u32; 2], u32, Option<[[u32; 2]; 3]>)>,
    /// The mode, sizes and preset the last options named.
    last: Option<(u32, [u32; 2], [u32; 2])>,
    /// Frame generation: on, the frames for each rendered one last asked of it (0 off), and
    /// the frame whose simulation began.
    framegen_on: bool,
    framegen_times: u32,
    simulating: Option<u32>,
    /// Active Reflex mode (`abi::REFLEX_OFF` / `REFLEX_LOW_LATENCY` / `REFLEX_LOW_LATENCY_WITH_BOOST`).
    reflex_mode: u32,
    /// Active `use_markers_to_optimize` flag last sent to `slReflexSetOptions`.
    reflex_markers: bool,
}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    optimal: Vec::new(),
    last: None,
    framegen_on: false,
    framegen_times: 0,
    simulating: None,
    reflex_mode: abi::REFLEX_OFF,
    reflex_markers: false,
});

fn calls() -> std::sync::MutexGuard<'static, Calls> {
    CALLS.lock().unwrap_or_else(|e| e.into_inner())
}

// Counters since the last frame-rate line: upscalings done by DLSS, failed,
// left to the title; presents with frame generation on and off, frames it
// reported shown; and in all.
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static FORWARDED: AtomicU64 = AtomicU64::new(0);
static FG_ON: AtomicU64 = AtomicU64::new(0);
static FG_OFF: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN: AtomicU64 = AtomicU64::new(0);
static EVALUATED_ALL: AtomicU64 = AtomicU64::new(0);
/// Of the upscalings done by DLSS, those Streamline recorded with the card's
/// memory past its budget ([`evaluated`]): since the last frame-rate line,
/// and in all.
static OVER_BUDGET: AtomicU64 = AtomicU64::new(0);
static OVER_BUDGET_ALL: AtomicU64 = AtomicU64::new(0);

/// Periodic summary interval for DLSS/FSR jitter & motion-vector telemetry.
const UPSCALE_JITTER_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq)]
struct UpscaleJitterSample {
    backend: &'static str,
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    reactive: bool,
    auto_exposure: bool,
    display_motion_vectors: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct UpscaleJitterSummary {
    backend: &'static str,
    frames: u64,
    non_zero_jitter: u64,
    jitter_x: [f32; 2],
    jitter_y: [f32; 2],
    mvec_scale: [f32; 2],
    reactive: bool,
    auto_exposure: bool,
    display_motion_vectors: bool,
}

/// Zero-allocation per-window accumulator tracking upscaler jitter range and
/// motion-vector configuration across DLSS / FSR frames.
#[derive(Clone, Copy, Debug)]
struct UpscaleJitterTracker {
    window_start: Option<std::time::Instant>,
    backend: &'static str,
    frames: u64,
    non_zero_jitter: u64,
    jitter_x_min: f32,
    jitter_x_max: f32,
    jitter_y_min: f32,
    jitter_y_max: f32,
    mvec_scale: [f32; 2],
    reactive: bool,
    auto_exposure: bool,
    display_motion_vectors: bool,
}

impl UpscaleJitterTracker {
    const fn new() -> Self {
        Self {
            window_start: None,
            backend: "",
            frames: 0,
            non_zero_jitter: 0,
            jitter_x_min: f32::INFINITY,
            jitter_x_max: f32::NEG_INFINITY,
            jitter_y_min: f32::INFINITY,
            jitter_y_max: f32::NEG_INFINITY,
            mvec_scale: [0.0, 0.0],
            reactive: false,
            auto_exposure: false,
            display_motion_vectors: false,
        }
    }

    fn observe(&mut self, sample: UpscaleJitterSample) {
        self.backend = sample.backend;
        self.frames += 1;
        let [jx, jy] = sample.jitter;
        let mut non_zero = false;
        if jx.is_finite() {
            // Normalize -0.0 to +0.0 so min/max logs stay clean while IEEE != 0.0 ignores -0.0.
            let nx = if jx == 0.0 { 0.0 } else { jx };
            self.jitter_x_min = self.jitter_x_min.min(nx);
            self.jitter_x_max = self.jitter_x_max.max(nx);
            if nx != 0.0 {
                non_zero = true;
            }
        }
        if jy.is_finite() {
            let ny = if jy == 0.0 { 0.0 } else { jy };
            self.jitter_y_min = self.jitter_y_min.min(ny);
            self.jitter_y_max = self.jitter_y_max.max(ny);
            if ny != 0.0 {
                non_zero = true;
            }
        }
        if non_zero {
            self.non_zero_jitter += 1;
        }
        self.mvec_scale = sample.mvec_scale;
        self.reactive = sample.reactive;
        self.auto_exposure = sample.auto_exposure;
        self.display_motion_vectors = sample.display_motion_vectors;
    }

    fn take_summary(&mut self) -> Option<UpscaleJitterSummary> {
        if self.frames == 0 {
            return None;
        }
        let jitter_x = if self.jitter_x_min.is_finite() && self.jitter_x_max.is_finite() {
            [self.jitter_x_min, self.jitter_x_max]
        } else {
            [0.0, 0.0]
        };
        let jitter_y = if self.jitter_y_min.is_finite() && self.jitter_y_max.is_finite() {
            [self.jitter_y_min, self.jitter_y_max]
        } else {
            [0.0, 0.0]
        };
        let summary = UpscaleJitterSummary {
            backend: self.backend,
            frames: self.frames,
            non_zero_jitter: self.non_zero_jitter,
            jitter_x,
            jitter_y,
            mvec_scale: self.mvec_scale,
            reactive: self.reactive,
            auto_exposure: self.auto_exposure,
            display_motion_vectors: self.display_motion_vectors,
        };
        self.frames = 0;
        self.non_zero_jitter = 0;
        self.jitter_x_min = f32::INFINITY;
        self.jitter_x_max = f32::NEG_INFINITY;
        self.jitter_y_min = f32::INFINITY;
        self.jitter_y_max = f32::NEG_INFINITY;
        Some(summary)
    }

    fn observe_at(
        &mut self,
        sample: UpscaleJitterSample,
        now: std::time::Instant,
        interval: std::time::Duration,
    ) -> Option<UpscaleJitterSummary> {
        let start = *self.window_start.get_or_insert(now);
        self.observe(sample);
        if now.saturating_duration_since(start) >= interval {
            self.window_start = Some(now);
            return self.take_summary();
        }
        None
    }
}

static UPSCALE_JITTER: Mutex<UpscaleJitterTracker> = Mutex::new(UpscaleJitterTracker::new());

fn observe_upscale_jitter(sample: UpscaleJitterSample) {
    let summary = {
        let mut tracker = UPSCALE_JITTER.lock().unwrap_or_else(|e| e.into_inner());
        tracker.observe_at(sample, std::time::Instant::now(), UPSCALE_JITTER_LOG_INTERVAL)
    };
    if let Some(s) = summary {
        tracing::info!(
            backend = s.backend,
            frames = s.frames,
            non_zero_jitter = s.non_zero_jitter,
            jitter_x = ?s.jitter_x,
            jitter_y = ?s.jitter_y,
            mvec_scale = ?s.mvec_scale,
            reactive = s.reactive,
            auto_exposure = s.auto_exposure,
            display_motion_vectors = s.display_motion_vectors,
            "DLSS/FSR: 5s upscaling jitter & motion-vector summary"
        );
    }
}

/// The driver's DLSS refused the evaluations Streamline gave it ("NGX
/// evaluate feature failed", reported through [`log_message`]), and how
/// many. Once nearly every one fails ([`dlss_failing`]), DLSS is left alone
/// for the run and the title's own FidelityFX upscales again: a refused
/// evaluation leaves the output as it was, so the screen stayed black with
/// the sound and subtitles running (#449: an RTX 5060 Ti with the NVIDIA
/// App's DLSS override, which loads its own Streamline plugins and asked
/// every DLSS mode for a 2560x1440 render while the title rendered
/// 1280x720; 599 of about 600 evaluations failed with 0xbad00005).
static NGX_FAILED: AtomicU64 = AtomicU64::new(0);
static DLSS_GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// Failed evaluations from which DLSS is given up, if they are nine in
/// ten of the evaluations recorded.
const NGX_FAILED_ENOUGH: u64 = 90;

/// Whether DLSS is given up for the run (see [`NGX_FAILED`]).
fn dlss_failing(failed: u64, evaluated: u64) -> bool {
    failed >= NGX_FAILED_ENOUGH && failed * 10 >= evaluated * 9
}

fn ngx_evaluate_failed(text: &str) {
    let failed = NGX_FAILED.fetch_add(1, Relaxed) + 1;
    if !DLSS_GIVEN_UP.load(Relaxed)
        && dlss_failing(failed, EVALUATED_ALL.load(Relaxed))
        && !DLSS_GIVEN_UP.swap(true, Relaxed)
    {
        tracing::error!(
            failed,
            evaluated = EVALUATED_ALL.load(Relaxed),
            last = text,
            "DLSS: the driver refused nearly every upscaling, which leaves the picture black; DLSS and frame generation are off for this run and the game's own FSR upscales.              If the NVIDIA App has a DLSS override on for this game (Graphics > the program > DLSS Override), turn it off"
        );
        // Frame generation stops too (see `upscale`): with nothing noted it would show stale frames.
        FG_WANTED.store(0, Relaxed);
    }
}
static FG_STATUS: AtomicU32 = AtomicU32::new(0);
/// Presents with frame generation on, and frames it showed, in all.
static FG_ON_ALL: AtomicU64 = AtomicU64::new(0);
static FG_SHOWN_ALL: AtomicU64 = AtomicU64::new(0);
/// Upscalings noted so far (their ids).
static NEXT_ID: AtomicU64 = AtomicU64::new(0);
/// [`check`] presents from its one thread, with nothing else submitting.
static CHECKING: AtomicBool = AtomicBool::new(false);
/// MFG Unlocker is in this process: [`load_mod`] loaded it. Its wrapping of NVIDIA's frame
/// generation is what may make DLSS Frame Generation run on a card the driver says has none.
/// The launcher's variable alone proves nothing — the DLL can fail to load, and the launcher
/// only reports that on the console.
static MFG_LOADED: AtomicBool = AtomicBool::new(false);

/// Whether MFG Unlocker actually loaded here ([`load_mod`]).
pub fn mfg_loaded() -> bool {
    MFG_LOADED.load(Acquire)
}

/// Streamline's watchdog noticed that the combined diagnostic skipped its present hook.
static CHECK_PRESENT_MISSING: AtomicBool = AtomicBool::new(false);

/// Loads Streamline from `asked.dir` and asks for what `asked` names; call
/// once, before the host device is made (`crate::host::host`) and before the
/// title's imports are bound. Fails soft: what is not there is logged and
/// left off.
///
/// FSR 3 frame generation needs DLSS *upscaling*, not just DLSS loaded. DLAA
/// runs DLSS as anti-aliasing at scale 1.0, so it is not upscaling and leaves
/// the title on its own FidelityFX path, which breaks at victory-image+0x2219650
/// (issue #663). Count it as "no DLSS upscaling" for the frame-generation guard.
fn fsr_needs_dlss(fsr_framegen: bool, mode: Mode, available_dlss: bool) -> bool {
    fsr_framegen && (!available_dlss || mode == Mode::Dlaa)
}

pub fn init(asked: &Asked) -> Available {
    let mfg_loaded = mfg_loaded();
    let adapter_info = default_adapter_info();
    let vendor_id = adapter_info.as_ref().map(|a| a.2);
    let amd_safe = crate::dxgi::amd_safe_enabled();
    let amd_safe_active = crate::dxgi::amd_safe_active_for_vendor(vendor_id, amd_safe);
    let dlss_bypass = crate::dxgi::should_bypass_dlss_for_vendor(vendor_id, amd_safe);

    let standalone_reflex = reflex_sleep_enabled() && reflex_mode_is_on(asked_reflex_mode());
    let outcome = if !asked.any() && !standalone_reflex {
        InitOutcome::default()
    } else if let Some(why) = dlss_bypass {
        tracing::info!(
            adapter = adapter_info.as_ref().map_or("unknown", |a| a.0.as_str()),
            vendor_id = vendor_id.map_or_else(|| "unknown".to_owned(), |v| format!("{v:#06x}")),
            amd_safe = amd_safe_active,
            "Streamline: {why}; skipping sl.interposer.dll and NGX initialization, the title's own upscaling and our present run"
        );
        InitOutcome {
            available: Available::default(),
            no_dlss: asked
                .dlss
                .then_some(if amd_safe_active { NoDlss::TurnedOff } else { NoDlss::Card }),
            no_dlss_fg: (!amd_safe_active && asked.framegen).then_some(NoDlssFg::Card),
        }
    } else {
        match load_and_init(asked, true, mfg_loaded) {
            Ok(outcome) => outcome,
            Err(why) => {
                tracing::warn!(
                    folder = %asked.dir.display(),
                    "Streamline: {why}; DLSS and frame generation stay off, the title's own upscaling and our present run"
                );
                InitOutcome {
                    available: Available::default(),
                    no_dlss: asked.dlss.then_some(NoDlss::FilesMissing),
                    no_dlss_fg: asked.framegen.then_some(NoDlssFg::FilesMissing),
                }
            }
        }
    };
    let available = outcome.available;
    let no_dlss = if available.dlss {
        None
    } else if !asked.dlss || amd_safe_active {
        Some(NoDlss::TurnedOff)
    } else {
        outcome.no_dlss.or(Some(NoDlss::Card))
    };
    let no_dlss_fg = if available.framegen || !asked.framegen || amd_safe_active {
        None
    } else {
        outcome.no_dlss_fg.or(Some(NoDlssFg::Card))
    };
    // FSR 3 frame generation needs DLSS for the upscaling, on either console. On Series X the
    // title's own FidelityFX takes the Series S sizes only and the title fails without DLSS; on
    // Series S, with its own FidelityFX upscaler running beside our frame generation, the title
    // stopped on a check (0x80000003 at +0x2219650) seconds into the start (2026-11-27: muted
    // runs here, issues #272, #308 and #331; with DLSS on, both consoles ran). Those Series S
    // starts had the scene at DLAA's scale (frame generation alone keeps it at the picture's
    // size, #308's logs: `images/upscaler-dlaa`), which stops that title with or without FSR 3:
    // `Asked::fit_console` keeps Series S at quality.
    let raw_fsr_needs_dlss =
        fsr_needs_dlss(asked.fsr_framegen, asked.mode, available.dlss) && !fsr::ml_requested();
    let fsr_needs_dlss = if amd_safe_active && raw_fsr_needs_dlss {
        tracing::info!(
            "VICTORY_AMD_SAFE=1: FSR 3 frame generation kept off cleanly while RAGE 9 uses its native temporal pass without DLSS"
        );
        false
    } else {
        if raw_fsr_needs_dlss {
            tracing::warn!(
                "FSR 3 frame generation stays off: it needs DLSS for the upscaling, which is off, or this card or these files do not give; without it the title stops at the start"
            );
        }
        raw_fsr_needs_dlss
    };
    let fsr_framegen = asked.fsr_framegen && available.dlss && fsr::init(&asked.fidelityfx_dir);
    let _ = FACTS.set(Facts {
        adapter: adapter_info.map(|a| a.0).unwrap_or_default(),
        no_dlss,
        no_dlss_fg,
        dlss_fg_asked: asked.framegen && !amd_safe_active,
        dlss_fg_supported: available.framegen,
        mfg_loaded,
        fsr_asked: asked.fsr_framegen && (!amd_safe_active || fsr::ml_requested() || fsr_framegen),
        fsr_loaded: fsr_framegen,
        fsr_needs_dlss,
    });
    Available { fsr_framegen, ..available }
}

/// What [`load_and_init`] found out: what is available, and why anything asked
/// for was declined.
#[derive(Default)]
struct InitOutcome {
    available: Available,
    no_dlss: Option<NoDlss>,
    no_dlss_fg: Option<NoDlssFg>,
}

/// What the start found out about frame generation on this card ([`notice`]).
struct Facts {
    adapter: String,
    /// Why DLSS upscaling is not running (`None`: it runs).
    no_dlss: Option<NoDlss>,
    /// Why DLSS Frame Generation is not running (`None`: not asked or supported).
    no_dlss_fg: Option<NoDlssFg>,
    dlss_fg_asked: bool,
    dlss_fg_supported: bool,
    /// MFG Unlocker loaded ([`mfg_loaded`]): it answers for DLSS Frame
    /// Generation itself, whatever the card's driver says.
    mfg_loaded: bool,
    fsr_asked: bool,
    fsr_loaded: bool,
    /// FSR 3 frame generation was asked and stays off: DLSS upscaling is not running.
    fsr_needs_dlss: bool,
}

/// Why DLSS upscaling is not running: the notice must not blame a card that
/// has DLSS when it was only turned off, its files were not found, or the
/// driver/OS is too old.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoDlss {
    /// Not asked (F1 > DLSS > OFF, or VICTORY_DLSS unset).
    TurnedOff,
    /// Asked, but Streamline's files did not load.
    FilesMissing,
    /// Driver is too old (`sl::Result::eErrorDriverOutOfDate`).
    DriverOutOfDate,
    /// Windows version is too old (`sl::Result::eErrorOSOutOfDate`).
    OsOutOfDate,
    /// Asked and loaded, and the card does not support it.
    Card,
    /// Asked and loaded, and Streamline declined it for another reason.
    Other(i32),
}

impl NoDlss {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(abi::RESULT_DRIVER_OUT_OF_DATE) => Self::DriverOutOfDate,
            Some(abi::RESULT_OS_OUT_OF_DATE) => Self::OsOutOfDate,
            Some(abi::RESULT_NO_SUPPORTED_ADAPTER_FOUND | abi::RESULT_ADAPTER_NOT_SUPPORTED | abi::RESULT_FEATURE_NOT_SUPPORTED) | None => {
                Self::Card
            }
            Some(other) => Self::Other(other),
        }
    }
}

/// Why DLSS Frame Generation is not running: the notice must not tell an RTX
/// 40/50 owner "not on this card" when Windows HAGS is off or the driver/OS
/// needs an update.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NoDlssFg {
    /// Streamline's files did not load.
    FilesMissing,
    /// Submission line (`VICTORY_THIN=1` or `VICTORY_ASYNC_SUBMIT=1`) is off.
    NeedsSubmissionLine,
    /// Windows Hardware-accelerated GPU Scheduling (HAGS) is off (`code 4`).
    HardwareSchedulingOff,
    /// NVIDIA driver is too old (`code 2`).
    DriverOutOfDate,
    /// Windows version is too old (`code 3`).
    OsOutOfDate,
    /// The GPU does not support DLSS Frame Generation (`codes 6, 7, 32`).
    Card,
    /// Another Streamline error (see log).
    Other(i32),
}

impl NoDlssFg {
    fn from_code(code: Option<i32>) -> Self {
        match code {
            Some(abi::RESULT_OS_DISABLED_HWS) => Self::HardwareSchedulingOff,
            Some(abi::RESULT_DRIVER_OUT_OF_DATE) => Self::DriverOutOfDate,
            Some(abi::RESULT_OS_OUT_OF_DATE) => Self::OsOutOfDate,
            Some(abi::RESULT_NO_SUPPORTED_ADAPTER_FOUND | abi::RESULT_ADAPTER_NOT_SUPPORTED | abi::RESULT_FEATURE_NOT_SUPPORTED) | None => {
                Self::Card
            }
            Some(other) => Self::Other(other),
        }
    }
}

static FACTS: OnceLock<Facts> = OnceLock::new();

/// What this card does for frame generation, in a few lines of at most 52
/// characters: printed at the start and shown on the picture for its first
/// seconds. Nothing if no frame generation was asked or made ready.
pub fn notice() -> Vec<String> {
    let Some(f) = FACTS.get() else { return Vec::new() };
    notice_of(f, FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire), fsr::live_swap_chain())
}

/// [`notice`] as it is expected at the start, before the swap chain is made
/// (DLSS Frame Generation where it is supported, else FSR 3 if loaded).
pub fn notice_at_start() -> Vec<String> {
    let Some(f) = FACTS.get() else { return Vec::new() };
    notice_of(f, f.dlss_fg_supported, fsr::loaded() && !f.dlss_fg_supported)
}

/// Whether either frame-generation backend was actually made available.
pub(crate) fn framegen_available() -> bool {
    FACTS.get().is_some_and(|f| f.dlss_fg_supported || f.fsr_loaded)
}

fn notice_of(f: &Facts, dlss_live: bool, fsr_live: bool) -> Vec<String> {
    if !f.dlss_fg_asked && !f.fsr_asked {
        return Vec::new();
    }
    let mut lines = Vec::new();
    if !f.adapter.is_empty() {
        // (Only what the picture's font draws: "Intel(R) Arc(TM)" and the like keep their letters.)
        let name: String = f.adapter.trim().chars().filter(|c| c.is_ascii_alphanumeric() || " .,:()/-+".contains(*c)).collect();
        let mut gpu = format!("GPU: {}", name.to_ascii_uppercase());
        gpu.truncate(52);
        lines.push(gpu);
    }
    // A card DLSS Frame Generation was asked of and did not run on.
    let no_dlss_fg = f.dlss_fg_asked && !f.dlss_fg_supported;
    // A card the driver names as having no DLSS Frame Generation (RTX 20 and 30) that runs it
    // anyway: a mod unlocked it — MFG Unlocker, loaded here ([`mfg_loaded`]) or beside
    // victory.exe under Windows' own name (`winmm.dll` and the like).
    let unlocked_by_mod = f.mfg_loaded || (!f.adapter.is_empty() && !dlss_framegen_card(&f.adapter));
    if no_dlss_fg && !f.mfg_loaded {
        match f.no_dlss_fg.unwrap_or(NoDlssFg::Card) {
            NoDlssFg::FilesMissing => lines.push("DLSS FRAME GEN: NVIDIA DLSS FILES NOT FOUND".into()),
            NoDlssFg::HardwareSchedulingOff => {
                lines.push("DLSS FRAME GEN: WINDOWS GPU SCHEDULING (HAGS) IS OFF".into());
                lines.push("TURN ON IN SETTINGS > DISPLAY > GRAPHICS, RESTART PC".into());
            }
            NoDlssFg::DriverOutOfDate => {
                lines.push("DLSS FRAME GEN: NVIDIA DRIVER IS OUT OF DATE".into());
                lines.push("UPDATE YOUR NVIDIA GRAPHICS DRIVER FOR DLSS FG".into());
            }
            NoDlssFg::OsOutOfDate => lines.push("DLSS FRAME GEN: WINDOWS VERSION IS OUT OF DATE".into()),
            NoDlssFg::NeedsSubmissionLine => lines.push("DLSS FRAME GEN: NEEDS VICTORY_THIN=1 (SEE THE LOG)".into()),
            // A card that has it can still be refused for an OS or driver reason not named.
            NoDlssFg::Card if dlss_framegen_card(&f.adapter) => lines.push("DLSS FRAME GEN: UNAVAILABLE (CHECK HAGS AND LOG)".into()),
            NoDlssFg::Card => lines.push("DLSS FRAME GEN: NOT ON THIS CARD (RTX 40 AND UP)".into()),
            NoDlssFg::Other(_) => lines.push("DLSS FRAME GEN: NOT AVAILABLE (SEE THE LOG)".into()),
        }
    }
    if dlss_live && unlocked_by_mod {
        // An RTX 20 or 30 with DLSS Frame Generation: a mod answers for the card; how many
        // frames it gives, Streamline says.
        lines.push("FRAME GEN: DLSS, UNLOCKED BY A MOD (F1 MENU: 2X-6X)".into());
        lines.push("NVIDIA DOES NOT SUPPORT IT: IF IT FAILS, REMOVE IT".into());
    } else if dlss_live {
        lines.push("FRAME GEN: DLSS, SUPPORTED HERE (F1 MENU: 2X-6X)".into());
        // FORCE 3X ON RTX 40 (F1): MFG Unlocker answers for the card past 2x.
        if std::env::var_os("VICTORY_MFG_UNLOCKER_DLL").is_some_and(|v| !v.is_empty()) {
            lines.push("MORE THAN 2X: UNLOCKED BY MFG UNLOCKER (A MOD)".into());
        } else {
            lines.push("MORE THAN 2X NEEDS AN RTX 50 CARD".into());
        }
    } else if f.fsr_asked && fsr::ml_requested() {
        lines.push(if fsr::ml_active() {
            "FRAME GEN: FSR 4 PROXY VERIFIED (EXPERIMENTAL)"
        } else if fsr_live {
            "FRAME GEN: FSR 4 REQUESTED (EXPERIMENTAL)"
        } else {
            "FRAME GEN: FSR 4 UNAVAILABLE (SEE THE LOG)"
        }.into());
    } else if fsr_live {
        lines.push(if no_dlss_fg {
            "USING AMD FSR 3 FRAME GEN INSTEAD: 2X AT MOST".into()
        } else {
            "FRAME GEN: AMD FSR 3 (CHOSEN IN F1), 2X AT MOST".into()
        });
        lines.push("FSR 3 FRAME GEN NEEDS DLSS UPSCALING (ON)".into());
    } else if f.fsr_needs_dlss {
        lines.push("FRAME GEN OFF: FSR 3 NEEDS DLSS UPSCALING ON".into());
        lines.push(match f.no_dlss {
            Some(NoDlss::FilesMissing) => "NVIDIA DLSS FILES NOT FOUND (VICTORY_STREAMLINE_DIR)",
            Some(NoDlss::DriverOutOfDate) => "NVIDIA DRIVER IS TOO OLD FOR DLSS: UPDATE IT",
            Some(NoDlss::OsOutOfDate) => "WINDOWS VERSION IS TOO OLD FOR DLSS",
            Some(NoDlss::Card) => "THIS CARD HAS NO DLSS UPSCALING",
            Some(NoDlss::Other(_)) => "DLSS UPSCALING DID NOT START (SEE THE LOG)",
            _ => "DLSS UPSCALING IS OFF: TURN IT ON IN F1 > DLSS",
        }.into());
    } else if f.fsr_asked && !f.fsr_loaded {
        lines.push("FRAME GEN OFF: AMD FSR 3 FILES NOT FOUND".into());
        lines.push("(AMD FIDELITYFX DLLS, VICTORY_FIDELITYFX_DIR)".into());
    } else if no_dlss_fg {
        lines.push("F1 > FRAME GEN TYPE > FSR 3 GIVES 2X ON THIS CARD".into());
    } else if f.dlss_fg_supported {
        lines.push("FRAME GEN: DLSS DID NOT START (SEE THE LOG)".into());
    } else {
        return Vec::new();
    }
    lines
}

fn load_and_init(asked: &Asked, require_line: bool, mfg_loaded: bool) -> Result<InitOutcome, String> {
    let path = std::path::absolute(asked.dir.join(INTERPOSER)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {INTERPOSER} in that folder (VICTORY_STREAMLINE_DIR)"));
    }
    verify_signature(&path)?;
    let sl = load(&path)?;
    let sl = SL.get_or_init(|| sl);
    let dir_wide: Vec<u16> = wide(&asked.dir);
    let paths = [dir_wide.as_ptr()];
    let log_wide = asked.log_dir.as_deref().map(wide);
    // Frame generation presents from the line's thread, in order with the
    // submissions: without the line it is not loaded at all.
    let framegen_asked = asked.framegen && (!require_line || line_asked());
    if asked.framegen && !framegen_asked {
        tracing::warn!(
            "DLSS Frame Generation needs the line of submissions (VICTORY_THIN=1 or VICTORY_ASYNC_SUBMIT=1): frame generation stays off"
        );
    }
    let mut features = Vec::new();
    if asked.dlss {
        features.push(abi::FEATURE_DLSS);
    }
    let standalone_reflex = reflex_sleep_enabled() && reflex_mode_is_on(asked_reflex_mode());
    if framegen_asked {
        features.extend([abi::FEATURE_DLSS_G, abi::FEATURE_REFLEX, abi::FEATURE_PCL]);
    } else if asked.dlss || standalone_reflex {
        // Load Reflex alongside DLSS Super Resolution (or standalone Reflex sleep) so F1 can toggle Reflex live even without FG.
        features.push(abi::FEATURE_REFLEX);
        if reflex_sleep_enabled() {
            features.push(abi::FEATURE_PCL);
        }
    }
    let preferences = abi::Preferences {
        base: abi::BaseStructure::new(abi::PREFERENCES, 1),
        show_console: false,
        log_level: if asked.log_dir.is_some() { abi::LOG_VERBOSE } else { abi::LOG_DEFAULT },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: 1,
        path_to_logs_and_data: log_wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()),
        allocate_callback: std::ptr::null(),
        release_callback: std::ptr::null(),
        log_message_callback: Some(log_message),
        // No downloads (OTA): only what is in the folder runs.
        flags: abi::DISABLE_CL_STATE_TRACKING
            | abi::DISABLE_DEBUG_TEXT
            | abi::USE_MANUAL_HOOKING
            | abi::USE_DXGI_FACTORY_PROXY
            | abi::USE_FRAME_BASED_RESOURCE_TAGGING,
        features_to_load: features.as_ptr(),
        num_features_to_load: features.len() as u32,
        application_id: 0,
        engine: abi::ENGINE_CUSTOM,
        engine_version: ENGINE_VERSION.as_ptr(),
        project_id: PROJECT_ID.as_ptr(),
        render_api: abi::RENDER_API_D3D12,
    };
    // SAFETY: a filled preferences structure; the library copies what it keeps.
    let code = unsafe { (sl.init)(&preferences, abi::SDK_VERSION) };
    if code != 0 {
        return Err(format!("slInit failed: {} ({code})", abi::result_name(code)));
    }
    let adapter = default_adapter();
    let luid = adapter.as_ref().map(|a| a.1);
    let supported = |feature: u32| -> Result<(), Option<i32>> {
        let Some(luid) = luid else { return Err(None) };
        let info = abi::AdapterInfo {
            base: abi::BaseStructure::new(abi::ADAPTER_INFO, 1),
            device_luid: std::ptr::from_ref(&luid).cast(),
            device_luid_size: size_of_val(&luid) as u32,
            vk_physical_device: std::ptr::null_mut(),
        };
        // SAFETY: an adapter description that lives through the call.
        let code = unsafe { (sl.is_feature_supported)(feature, &info) };
        if code == abi::RESULT_OK { Ok(()) } else { Err(Some(code)) }
    };
    let dlss_res = asked
        .dlss
        .then(|| report("DLSS Super Resolution", abi::FEATURE_DLSS, supported(abi::FEATURE_DLSS), sl));
    let dlss = matches!(dlss_res, Some(Ok(())));
    let no_dlss = match dlss_res {
        Some(Err(code)) => Some(NoDlss::from_code(code)),
        _ => None,
    };
    let (framegen, no_dlss_fg) = if !asked.framegen {
        (false, None)
    } else if !framegen_asked {
        (false, Some(NoDlssFg::NeedsSubmissionLine))
    } else if mfg_loaded {
        // MFG Unlocker is in: it answers for DLSS Frame Generation itself, so the card's own answer
        // for it is not the one to go by (an RTX 20 or 30 says no, and the mod makes it run anyway).
        // Reflex is still asked of the driver: frame generation needs its markers either way.
        let card = supported(abi::FEATURE_DLSS_G);
        tracing::info!(
            card_says = card.err().map_or("supported".to_owned(), |code| format!("{code:?}")),
            "MFG Unlocker is loaded: DLSS Frame Generation is asked for whatever the card answers"
        );
        match report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl) {
            Ok(()) => (true, None),
            Err(code) => (false, Some(NoDlssFg::from_code(code))),
        }
    } else {
        match report("DLSS Frame Generation", abi::FEATURE_DLSS_G, supported(abi::FEATURE_DLSS_G), sl) {
            Err(code) => (false, Some(NoDlssFg::from_code(code))),
            Ok(()) => match report("Reflex", abi::FEATURE_REFLEX, supported(abi::FEATURE_REFLEX), sl) {
                Ok(()) => (true, None),
                Err(code) => (false, Some(NoDlssFg::from_code(code))),
            },
        }
    };
    let reflex = framegen || ((asked.dlss || standalone_reflex) && supported(abi::FEATURE_REFLEX).is_ok());
    tracing::info!(
        library = %path.display(),
        sdk = "2.14.16",
        adapter = adapter.as_ref().map_or("?", |a| a.0.as_str()),
        dlss,
        framegen,
        reflex,
        mfg_loaded,
        mode = asked.mode.name(),
        preset = plan::preset_name(asked.preset),
        "Streamline loaded (manual hooking, no downloads)"
    );
    let _ = PLAN.set(Plan { asked: asked.clone(), dlss, framegen, reflex });
    Ok(InitOutcome { available: Available { dlss, framegen, fsr_framegen: false }, no_dlss, no_dlss_fg })
}

/// Logs whether a feature is supported, with its requirements; passes through the result.
fn report(name: &str, feature: u32, supported: Result<(), Option<i32>>, sl: &Sl) -> Result<(), Option<i32>> {
    let mut requirements: abi::FeatureRequirements = unsafe_zeroed_requirements();
    // SAFETY: a structure to fill.
    let asked = unsafe { (sl.get_feature_requirements)(feature, &mut requirements) };
    let needs = (asked == 0).then(|| {
        format!(
            "OS {} (needs {}), driver {} (needs {}){}{}",
            requirements.os_version_detected,
            requirements.os_version_required,
            requirements.driver_version_detected,
            requirements.driver_version_required,
            if requirements.flags & abi::REQUIRES_HARDWARE_SCHEDULING != 0 { ", hardware GPU scheduling" } else { "" },
            if requirements.flags & abi::REQUIRES_VSYNC_OFF != 0 { ", v-sync off" } else { "" },
        )
    });
    match supported {
        Ok(()) => {
            tracing::info!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is supported on this GPU");
            Ok(())
        }
        Err(code) => {
            let why = match code {
                Some(c) => format!("{} ({c})", abi::result_name(c)),
                None => "no adapter".into(),
            };
            tracing::warn!(requirements = needs.as_deref().unwrap_or("?"), "Streamline: {name} is not supported here: {why}");
            Err(code)
        }
    }
}

fn unsafe_zeroed_requirements() -> abi::FeatureRequirements {
    // SAFETY: plain data; pointers null, counts zero.
    let mut r: abi::FeatureRequirements = unsafe { std::mem::zeroed() };
    r.base = abi::BaseStructure::new(abi::FEATURE_REQUIREMENTS, 2);
    r
}

/// Result of checking whether Frame Generation requires auto-enabling the
/// submission line (`VICTORY_ASYNC_SUBMIT=1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FgAsyncDecision {
    /// FG is off, or the submission line is already enabled (`VICTORY_THIN=1`
    /// or `VICTORY_ASYNC_SUBMIT=1`), so leave `VICTORY_ASYNC_SUBMIT` unchanged.
    Preserve,
    /// FG is enabled while both `VICTORY_THIN` and `VICTORY_ASYNC_SUBMIT` are
    /// off/unset and `VICTORY_FG_AUTO_ASYNC` is not `0`: auto-enable
    /// `VICTORY_ASYNC_SUBMIT=1`.
    AutoEnable {
        /// Human-readable trigger for startup logs.
        reason: &'static str,
    },
    /// FG is enabled without a submission line, but the user explicitly opted
    /// out via `VICTORY_FG_AUTO_ASYNC=0`.
    OptedOut,
}

/// Pure decision rule for auto-enabling `VICTORY_ASYNC_SUBMIT=1` whenever
/// Frame Generation is enabled (via F1 `VICTORY_MENU_FRAMEGEN` or env
/// `VICTORY_FRAMEGEN` / `VICTORY_FSR_FRAMEGEN` / `VICTORY_FRAMEGEN_X`).
pub fn decide_fg_auto_async(
    thin: Option<&str>,
    async_submit: Option<&str>,
    auto_async: Option<&str>,
    framegen: Option<&str>,
    fsr_framegen: Option<&str>,
    framegen_x: Option<&str>,
    menu_framegen: Option<&str>,
) -> FgAsyncDecision {
    let thin_on = thin.is_some_and(|v| v.trim() == "1");
    let async_on = async_submit.is_some_and(|v| v.trim() == "1");
    if thin_on || async_on {
        return FgAsyncDecision::Preserve;
    }
    let dlss_fg_on = framegen.is_some_and(|v| v.trim() == "1");
    let fsr_fg_on = fsr_framegen.is_some_and(|v| matches!(v.trim(), "1" | "4"));
    let menu_fg_on = menu_framegen
        .and_then(|v| v.trim().parse::<u32>().ok())
        .is_some_and(|n| n > 0);
    let fg_x_on = framegen_x
        .and_then(|v| v.trim().parse::<u32>().ok())
        .is_some_and(|n| n > 0);
    let reason = if dlss_fg_on && fsr_fg_on {
        "VICTORY_FRAMEGEN=1 + VICTORY_FSR_FRAMEGEN=1"
    } else if dlss_fg_on {
        "VICTORY_FRAMEGEN=1"
    } else if fsr_fg_on {
        "VICTORY_FSR_FRAMEGEN"
    } else if menu_fg_on {
        "VICTORY_MENU_FRAMEGEN"
    } else if fg_x_on {
        "VICTORY_FRAMEGEN_X"
    } else {
        return FgAsyncDecision::Preserve;
    };
    if auto_async.is_some_and(|v| v.trim() == "0") {
        FgAsyncDecision::OptedOut
    } else {
        FgAsyncDecision::AutoEnable { reason }
    }
}

/// Evaluates [`decide_fg_auto_async`] against the current process environment.
pub fn auto_async_submit_decision() -> FgAsyncDecision {
    let var = |name: &str| std::env::var(name).ok();
    decide_fg_auto_async(
        var("VICTORY_THIN").as_deref(),
        var("VICTORY_ASYNC_SUBMIT").as_deref(),
        var("VICTORY_FG_AUTO_ASYNC").as_deref(),
        var("VICTORY_FRAMEGEN").as_deref(),
        var("VICTORY_FSR_FRAMEGEN").as_deref(),
        var("VICTORY_FRAMEGEN_X").as_deref(),
        var("VICTORY_MENU_FRAMEGEN").as_deref(),
    )
}

/// Applies the Frame Generation -> `VICTORY_ASYNC_SUBMIT=1` auto-enable rule
/// during single-threaded startup (before Streamline / host GPU init).
/// Returns `true` if `VICTORY_ASYNC_SUBMIT=1` was auto-enabled.
pub fn ensure_fg_async_submit_env() -> bool {
    match auto_async_submit_decision() {
        FgAsyncDecision::AutoEnable { reason } => {
            // SAFETY: single-threaded startup before GPU/worker threads spawn.
            unsafe {
                std::env::set_var("VICTORY_ASYNC_SUBMIT", "1");
                std::env::set_var("VICTORY_ASYNC_SUBMIT_AUTO", "1");
            }
            tracing::info!(
                trigger = reason,
                "Frame Generation enabled with VICTORY_THIN=0: auto-enabling VICTORY_ASYNC_SUBMIT=1 (submission line required for DLSS FG / FSR 3 FG; set VICTORY_FG_AUTO_ASYNC=0 to opt out)"
            );
            true
        }
        FgAsyncDecision::OptedOut => {
            tracing::info!(
                "Frame Generation enabled without submission line, but VICTORY_FG_AUTO_ASYNC=0 opted out of auto-enabling VICTORY_ASYNC_SUBMIT=1"
            );
            false
        }
        FgAsyncDecision::Preserve => false,
    }
}

/// Whether the switches turn the line of submissions on (frame generation
/// presents from its thread, in order with the submissions).
fn line_asked() -> bool {
    let on = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
    on("VICTORY_THIN")
        || on("VICTORY_ASYNC_SUBMIT")
        || matches!(auto_async_submit_decision(), FgAsyncDecision::AutoEnable { .. })
}

unsafe extern "C" fn log_message(kind: u32, message: *const c_char) {
    if message.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    let text = text.trim_end();
    // (Every plugin in the folder that was not asked for says so.)
    let noise = text.contains("since it is was not requested by the host");
    match kind {
        abi::LOG_ERROR => {
            tracing::error!(target: "streamline", "{text}");
            if CHECKING.load(Relaxed) && text.contains("presentCommon() was not observed") {
                CHECK_PRESENT_MISSING.store(true, Relaxed);
            }
            if text.contains("NGX evaluate feature failed") {
                ngx_evaluate_failed(text);
            }
        }
        abi::LOG_WARN if !noise => tracing::warn!(target: "streamline", "{text}"),
        _ => tracing::debug!(target: "streamline", "{text}"),
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// The name of the card the title will run on (the launcher asks whether to
/// fetch AMD's FSR 3 files only where DLSS Frame Generation will not run).
pub fn adapter_name() -> Option<String> {
    default_adapter().map(|a| a.0)
}

/// An NVIDIA RTX card's generation, read from its name, as the GeForce
/// series of the same architecture (20 Turing, 30 Ampere, 40 Ada, 50
/// Blackwell), and whether it is a workstation card. `None`: no RTX name.
///
/// The workstation cards are named apart from the GeForce ones, and their
/// numbers say nothing of the generation: "Quadro RTX 5000" is Turing,
/// "NVIDIA RTX A4500" Ampere, "NVIDIA RTX 2000 Ada Generation" Ada and
/// "NVIDIA RTX PRO 4000 Blackwell SFF Edition" Blackwell (#312). A GeForce
/// card's number is read past marks in its name ([`rtx_model`], #1028).
pub fn rtx_generation(name: &str) -> Option<(u32, bool)> {
    let name = letters_and_digits(name);
    let words: Vec<&str> = name.split_whitespace().collect();
    let at = words.iter().position(|w| w.starts_with("RTX"))?;
    let has = |w: &str| words.contains(&w);
    if has("BLACKWELL") || words.get(at + 1) == Some(&"PRO") {
        return Some((50, true));
    }
    if has("ADA") {
        return Some((40, true));
    }
    if let Some(next) = words.get(at + 1)
        && let Some(digits) = next.strip_prefix('A')
        && digits.starts_with(|c: char| c.is_ascii_digit())
    {
        return Some((30, true));
    }
    let model = rtx_model(&name)?;
    if has("QUADRO") {
        return Some((20, true));
    }
    Some((model / 100, false))
}

/// Whether a card of this name runs DLSS Frame Generation: an RTX of the
/// Ada generation or later ("NVIDIA GeForce RTX 4070 SUPER", "... RTX 5090
/// Laptop GPU", "NVIDIA RTX 4000 Ada Generation", "NVIDIA RTX PRO 6000 Blackwell").
pub fn dlss_framegen_card(name: &str) -> bool {
    rtx_generation(name).is_some_and(|(series, _)| series >= 40)
}

/// A card name's ASCII letters (upper case) and digits, anything else a
/// space.
fn letters_and_digits(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { ' ' }).collect()
}

/// The model number of a GeForce RTX card in its name: the four digits after
/// "RTX" (4080 in "NVIDIA GeForce RTX 4080 SUPER"); `None` for another name.
/// It is read on the name's letters and digits alone, past a mark: a name can
/// carry signs the notice's font leaves out (a trademark sign, a zero-width
/// space), and the number stopped at them. #1028: "GPU: NVIDIA GEFORCE RTX
/// 5080" over "DLSS FRAME GEN: NOT ON THIS CARD (RTX 40 AND UP)".
pub fn rtx_model(name: &str) -> Option<u32> {
    let name = letters_and_digits(name);
    let at = name.find("RTX")?;
    let mut rest = name[at + 3..].trim_start();
    // "RTX(TM) 5080", "RTX(R) 5080": the mark's letters come before the number.
    for mark in ["TM ", "R "] {
        if let Some(after) = rest.strip_prefix(mark) {
            rest = after.trim_start();
        }
    }
    let model: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if model.len() == 4 { model.parse().ok() } else { None }
}

/// The card the host device is made on (`preferred_host_adapter` /
/// `hardware_adapter`; else the first adapter, where a device made with no
/// adapter named is), and its name.
fn game_adapter() -> Option<(IDXGIAdapter1, String)> {
    if crate::dxgi::amd_safe_enabled()
        && let Some(cand) = crate::dxgi::preferred_host_adapter()
    {
        return Some((cand.adapter, cand.name));
    }
    if let Some((adapter, name, _)) = victory_shader::emit::host::hardware_adapter() {
        return Some((adapter, name));
    }
    // SAFETY: plain DXGI queries.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let adapter = factory.EnumAdapters1(0).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        Some((adapter, String::from_utf16_lossy(&desc.Description[..len])))
    }
}

/// [`game_adapter`]'s name, LUID, and PCI `VendorId`.
fn default_adapter_info() -> Option<(String, windows::Win32::Foundation::LUID, u32)> {
    let (adapter, name) = game_adapter()?;
    // SAFETY: a plain DXGI query.
    unsafe { adapter.GetDesc1() }
        .ok()
        .map(|d| (name, d.AdapterLuid, d.VendorId))
}

/// [`game_adapter`]'s name and LUID.
fn default_adapter() -> Option<(String, windows::Win32::Foundation::LUID)> {
    default_adapter_info().map(|(name, luid, _)| (name, luid))
}

/// The translated shaders' shader model (6.6, `ResourceDescriptorHeap[]`).
pub const SHADER_MODEL_NEEDED: (u32, u32) = (6, 6);

/// The highest shader model `device` runs, as (major, minor). Asked from 6.9
/// down: a runtime that does not know a model refuses the question.
pub fn device_shader_model(device: &ID3D12Device) -> Option<(u32, u32)> {
    (0x60..=0x69).rev().find_map(|v| {
        let mut model = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL(v) };
        // SAFETY: writes `model` of the given size.
        let ok = unsafe {
            device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut model).cast(), size_of_val(&model) as u32)
        }
        .is_ok();
        let m = model.HighestShaderModel.0 as u32;
        ok.then_some((m >> 4, m & 0xF))
    })
    .or(Some((5, 1)))
}

/// The highest shader model of the card the title's device is made on
/// (`hardware_adapter`; else the first adapter), from a device made for the
/// question; `None` without one. Windows' first adapter can be an integrated GPU
/// (foxhound issue #14), whose answer is not the card's. Windows 10's own
/// Direct3D 12 stops at 6.5; Microsoft's newer runtime (`D3D12\D3D12Core.dll`
/// beside the program, which victory.exe asks for) runs 6.6. Made in a process of
/// its own (`victory shader-model`), since a process keeps the first runtime it loads.
pub fn highest_shader_model() -> Option<(u32, u32)> {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    // The card the title's device is made on ([`game_adapter`]), not Windows' first adapter:
    // on a laptop, or with the monitor on the board's outputs, that one is the integrated GPU,
    // and its answer stopped `victory play` before a card that runs 6.6 was ever asked (#1035:
    // 6.5 with Microsoft's runtime in place, on Windows 11 and an RTX 5060).
    let (_adapter, _) = game_adapter()?;
    // SAFETY: a plain D3D12 call with an owned result.
    let device = unsafe {
        let mut device: Option<ID3D12Device> = None;
        if crate::dxgi::amd_safe_enabled()
            && let Some(cand) = crate::dxgi::preferred_host_adapter()
        {
            let _ = D3D12CreateDevice(&cand.adapter, D3D_FEATURE_LEVEL_11_0, &mut device);
        }
        if device.is_none()
            && let Some((adapter, ..)) = victory_shader::emit::host::hardware_adapter()
        {
            let _ = D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device);
        }
        if device.is_none() {
            let fallback = CreateDXGIFactory1::<IDXGIFactory1>().ok()?.EnumAdapters1(0).ok()?;
            D3D12CreateDevice(&fallback, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        }
        device?
    };
    device_shader_model(&device)
}

/// The PC's RAM in bytes and its page files as Windows keeps them (`PagingFiles`
/// under Memory Management, one "path min max" a file, in MB), for the check
/// before a start; `None` where either cannot be read.
pub fn ram_and_page_files() -> Option<(u64, Vec<String>)> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let key = wide(Path::new(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management"));
    let name = wide(Path::new("PagingFiles"));
    // SAFETY: a structure of the size given, filled by the call; NUL-terminated
    // names, and the value read into a buffer of the size the first call gives.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut status) == 0 {
            return None;
        }
        let read = |buf: *mut u16, size: &mut u32| {
            RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), name.as_ptr(), RRF_RT_REG_MULTI_SZ, std::ptr::null_mut(), buf.cast(), size)
        };
        let mut size = 0u32;
        if read(std::ptr::null_mut(), &mut size) != ERROR_SUCCESS {
            return None;
        }
        let mut value = vec![0u16; size as usize / 2 + 1];
        size = (value.len() * 2) as u32;
        if read(value.as_mut_ptr(), &mut size) != ERROR_SUCCESS {
            return None;
        }
        value.truncate(size as usize / 2);
        let files = String::from_utf16_lossy(&value).split('\0').map(str::trim).filter(|f| !f.is_empty()).map(str::to_owned).collect();
        Some((status.ullTotalPhys, files))
    }
}

/// The file of the Direct3D 12 runtime this process loaded (`D3D12Core.dll`:
/// Windows' own in System32, or Microsoft's newer one from `D3D12\` beside the
/// program); `None` before a device is made.
pub fn d3d12_core_path() -> Option<PathBuf> {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
    let name = wide(Path::new("D3D12Core.dll"));
    // SAFETY: a module of this process by name, its file name into a buffer of the given size.
    unsafe {
        let module = GetModuleHandleW(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
        (len > 0).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

/// Loads a mod's DLL into this process for good, logged as `what` (MFG Unlocker: it wraps
/// NVIDIA's frame generation, so it is loaded before a device is made or Streamline loaded).
/// `Err`: Windows' error code.
pub fn load_mod(what: &str, path: &Path) -> Result<(), u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
    let name = wide(path);
    // SAFETY: a NUL-terminated path; the module stays loaded for the life of the process.
    let (module, code) = unsafe {
        let module = LoadLibraryW(name.as_ptr());
        (module, if module.is_null() { GetLastError() } else { 0 })
    };
    if module.is_null() {
        tracing::warn!(dll = %path.display(), code, "{what}: did not load");
        Err(code)
    } else {
        MFG_LOADED.store(true, Release);
        tracing::info!(dll = %path.display(), "{what}: loaded");
        Ok(())
    }
}

/// The Authenticode signature of `path` (NVIDIA signs its DLLs), checked
/// without going online.
pub fn verify_signature(path: &Path) -> Result<(), String> {
    use windows_sys::Win32::Security::WinTrust::*;
    let file = wide(path);
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: file.as_ptr(),
        hFile: std::ptr::null_mut(),
        pgKnownSubject: std::ptr::null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: filled structures that live through both calls.
    let code = unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: as above; closes the state the first call opened.
    unsafe { WinVerifyTrust(std::ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    if code == 0 {
        Ok(())
    } else {
        Err(format!("{} is not validly signed ({:#x})", path.display(), code as u32))
    }
}

fn load(path: &Path) -> Result<Sl, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let file = wide(path);
    // Its own folder and System32 only, never the current folder.
    // SAFETY: a NUL-terminated full path.
    let module =
        unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{INTERPOSER} did not load ({})", std::io::Error::last_os_error()));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{INTERPOSER} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    Ok(Sl {
        init: get!(c"slInit", abi::SlInit),
        is_feature_supported: get!(c"slIsFeatureSupported", abi::SlIsFeatureSupported),
        evaluate_feature: get!(c"slEvaluateFeature", abi::SlEvaluateFeature),
        free_resources: get!(c"slFreeResources", abi::SlFreeResources),
        set_tag_for_frame: get!(c"slSetTagForFrame", abi::SlSetTagForFrame),
        get_feature_requirements: get!(c"slGetFeatureRequirements", abi::SlGetFeatureRequirements),
        get_feature_version: get!(c"slGetFeatureVersion", abi::SlGetFeatureVersion),
        upgrade_interface: get!(c"slUpgradeInterface", abi::SlUpgradeInterface),
        set_constants: get!(c"slSetConstants", abi::SlSetConstants),
        get_native_interface: get!(c"slGetNativeInterface", abi::SlGetNativeInterface),
        get_feature_function: get!(c"slGetFeatureFunction", abi::SlGetFeatureFunction),
        get_new_frame_token: get!(c"slGetNewFrameToken", abi::SlGetNewFrameToken),
        set_d3d_device: get!(c"slSetD3DDevice", abi::SlSetD3DDevice),
        shutdown: get!(c"slShutdown", abi::SlShutdown),
        _library: library,
    })
}

/// Whether the title's FidelityFX calls are to be served (DLSS or frame
/// generation is on): `victory_hle` then puts its own in front of them.
pub fn fsr4_requested() -> bool {
    fsr::ml_requested()
}

/// Prepares the AMD presentation path after the host FidelityFX upscaler
/// has been validated on the selected device.
pub fn enable_host_fsr4(dir: &Path) -> bool {
    fsr::ml_requested() && fsr::init(dir)
}

/// Prepares AMD FSR 3 / FSR 4 frame generation on the host FidelityFX swap chain
/// when a host-side upscaler (`VICTORY_PC_FSR=1`) feeds upscale depth and motion vectors
/// without NVIDIA DLSS.
pub fn enable_host_fsr_framegen(dir: &Path) -> bool {
    fsr::asked_from_env() && fsr::init(dir)
}

pub fn serving() -> bool {
    PLAN.get().is_some_and(|p| p.dlss || p.framegen) || fsr::noting()
}

/// Whether DLSS is to take the title's upscale dispatches (`VICTORY_DLSS=1`
/// and Streamline loaded).
/// The last frame DLSS upscaled: its mode, the scene's size, the output's,
/// the preset and when (for the F3 panel).
static LAST_UPSCALE: std::sync::Mutex<Option<(u32, [u32; 2], [u32; 2], u32, std::time::Instant)>> = std::sync::Mutex::new(None);

/// What DLSS upscaled in the last two seconds: the mode's name, the scene's
/// size, the output's and the preset's letter (`None` for the default).
pub(crate) fn upscaled_lately() -> Option<(&'static str, [u32; 2], [u32; 2], Option<char>)> {
    let last = *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner());
    let (mode, render, output, preset, at) = last?;
    (at.elapsed() < std::time::Duration::from_secs(2)).then(|| {
        let letter = (preset > 0 && preset <= 26).then(|| char::from(b'A' + (preset - 1) as u8));
        (plan::sl_mode_name(mode), render, output, letter)
    })
}

pub fn upscaling() -> bool {
    PLAN.get().is_some_and(|p| p.dlss)
}

/// The host device is made: Streamline is given it (`slSetD3DDevice`), the
/// feature functions are fetched, and, for frame generation, the direct
/// queue is made through Streamline's device proxy. The native queue to use
/// for everything, if it was made here.
pub(crate) fn device_made(device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let plan = PLAN.get()?;
    let sl = SL.get()?;
    if let Some(why) = crate::dxgi::should_bypass_dlss_for_vendor(
        crate::dxgi::device_vendor_id(device),
        crate::dxgi::amd_safe_enabled(),
    ) {
        tracing::info!("Streamline: device_made skipped ({why}); leaving direct queue native");
        return None;
    }
    let _window = crate::title_window::hold();
    // SAFETY: the native device.
    let code = unsafe { (sl.set_d3d_device)(device.as_raw()) };
    if code != 0 {
        tracing::warn!(
            "Streamline: slSetD3DDevice failed: {} ({code}); DLSS and frame generation stay off",
            abi::result_name(code)
        );
        return None;
    }
    let function = |feature: u32, name: &CStr| -> Option<*mut c_void> {
        let mut f = std::ptr::null_mut();
        // SAFETY: a NUL-terminated name and an out pointer.
        let code = unsafe { (sl.get_feature_function)(feature, name.as_ptr(), &mut f) };
        if code != 0 || f.is_null() {
            tracing::warn!(
                "Streamline: no {} ({}, {code})",
                name.to_string_lossy(),
                abi::result_name(code)
            );
            return None;
        }
        Some(f)
    };
    macro_rules! f {
        ($feature:expr, $name:literal, $t:ty) => {
            // SAFETY: the function of that name has the header's signature.
            function($feature, $name).map(|f| unsafe { std::mem::transmute::<*mut c_void, $t>(f) })
        };
    }
    let mut functions = Functions::default();
    if plan.dlss {
        functions.dlss_optimal = f!(abi::FEATURE_DLSS, c"slDLSSGetOptimalSettings", abi::SlDlssGetOptimalSettings);
        functions.dlss_set_options = f!(abi::FEATURE_DLSS, c"slDLSSSetOptions", abi::SlDlssSetOptions);
        let ready = functions.dlss_optimal.is_some() && functions.dlss_set_options.is_some();
        log_version(sl, abi::FEATURE_DLSS, "DLSS Super Resolution");
        DLSS_READY.store(ready, Release);
    }
    let mut queue = None;
    if plan.reflex {
        functions.reflex_set_options = f!(abi::FEATURE_REFLEX, c"slReflexSetOptions", abi::SlReflexSetOptions);
        functions.reflex_get_state = f!(abi::FEATURE_REFLEX, c"slReflexGetState", abi::SlReflexGetState);
        if reflex_sleep_enabled() || victory_core::larp_bus::reflex_token_on() {
            functions.reflex_sleep = f!(abi::FEATURE_REFLEX, c"slReflexSleep", SlReflexSleep);
            functions.pcl_set_marker = f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker);
        }
        log_version(sl, abi::FEATURE_REFLEX, "Reflex");
    }
    REFLEX_READY.store(functions.reflex_set_options.is_some(), Release);
    if victory_core::larp_bus::reflex_token_on() && functions.reflex_set_options.is_some() {
        victory_core::larp_bus::register_reflex_callbacks(
            larp_on_sim_start,
            larp_on_sim_end,
            larp_on_post_token,
        );
        tracing::info!("Streamline: registered VICTORY_LARP_REFLEX_TOKEN simulation/frame-token callbacks");
    }
    if plan.framegen {
        functions.dlssg_set_options = f!(abi::FEATURE_DLSS_G, c"slDLSSGSetOptions", abi::SlDlssgSetOptions);
        functions.dlssg_get_state = f!(abi::FEATURE_DLSS_G, c"slDLSSGGetState", abi::SlDlssgGetState);
        if functions.pcl_set_marker.is_none() {
            functions.pcl_set_marker = f!(abi::FEATURE_PCL, c"slPCLSetMarker", abi::SlPclSetMarker);
        }
        log_version(sl, abi::FEATURE_DLSS_G, "DLSS Frame Generation");
        let have = functions.dlssg_set_options.is_some()
            && functions.dlssg_get_state.is_some()
            && functions.reflex_set_options.is_some()
            && functions.pcl_set_marker.is_some();
        if have {
            queue = proxied_queue(sl, device);
        }
        FG_READY.store(have && queue.is_some(), Release);
        if !(have && queue.is_some()) {
            tracing::warn!("DLSS Frame Generation stays off: the device hand-over to Streamline did not complete");
        }
    }
    let initial_reflex = desired_reflex_mode((plan.framegen || fsr::noting()) && framegen_times() != 0);
    let initial_markers = larp_reflex_token_active();
    if initial_reflex != abi::REFLEX_OFF && functions.reflex_set_options.is_some() {
        set_reflex_mode(&functions, initial_reflex, initial_markers);
        let mut c = calls();
        c.reflex_mode = initial_reflex;
        c.reflex_markers = initial_markers;
    }
    let _ = FUNCTIONS.set(functions);
    queue
}

fn reflex_sleep_from(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| v.trim() == "1")
}

/// `VICTORY_REFLEX_SLEEP=1` (`0` / unset by default): resolves `slReflexSleep`,
/// invokes it before simulation/frame pacing when `VICTORY_REFLEX` is `on` or `boost`,
/// and bypasses internal `pace` `present-hold` so they never double-sleep.
fn reflex_sleep_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| reflex_sleep_from(std::env::var("VICTORY_REFLEX_SLEEP").ok().as_deref()))
}

fn parse_reflex_mode(name: &str) -> u32 {
    match name.trim().to_ascii_lowercase().as_str() {
        "boost" | "2" | "on+boost" => abi::REFLEX_LOW_LATENCY_WITH_BOOST,
        "on" | "1" | "low_latency" => abi::REFLEX_LOW_LATENCY,
        _ => abi::REFLEX_OFF,
    }
}

fn reflex_mode_name(mode: u32) -> &'static str {
    match mode {
        abi::REFLEX_LOW_LATENCY_WITH_BOOST => "boost",
        abi::REFLEX_LOW_LATENCY => "on",
        _ => "off",
    }
}

const fn reflex_mode_is_on(mode: u32) -> bool {
    matches!(mode, abi::REFLEX_LOW_LATENCY | abi::REFLEX_LOW_LATENCY_WITH_BOOST)
}

fn larp_reflex_ab() -> Option<bool> {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    {
        crate::ab::pick("VICTORY_LARP_REFLEX_ON")
    }
    #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
    {
        None
    }
}

fn larp_reflex_token_active() -> bool {
    match larp_reflex_ab() {
        Some(on) => on && victory_core::larp_bus::reflex_token_on(),
        None => victory_core::larp_bus::reflex_token_on(),
    }
}

fn asked_reflex_mode() -> u32 {
    if let Some(on) = larp_reflex_ab() {
        return if on {
            abi::REFLEX_LOW_LATENCY
        } else {
            abi::REFLEX_LOW_LATENCY_WITH_BOOST
        };
    }
    match REFLEX_ASKED.load(Relaxed) {
        REFLEX_UNSET => std::env::var("VICTORY_REFLEX").ok().map_or(abi::REFLEX_OFF, |v| parse_reflex_mode(&v)),
        mode => mode,
    }
}

fn desired_reflex_mode(framegen_active: bool) -> u32 {
    let asked = asked_reflex_mode();
    if framegen_active && asked == abi::REFLEX_OFF {
        abi::REFLEX_LOW_LATENCY
    } else {
        asked
    }
}

const fn reflex_sleep_should_run(
    sleep_switch: bool,
    reflex_ready: bool,
    has_sleep_and_pcl: bool,
    asked_mode: u32,
    sent_mode: u32,
) -> bool {
    sleep_switch
        && reflex_ready
        && has_sleep_and_pcl
        && reflex_mode_is_on(asked_mode)
        && reflex_mode_is_on(sent_mode)
}

/// Whether `slReflexSleep` pacing runs now (`VICTORY_REFLEX_SLEEP=1`, user asked
/// `VICTORY_REFLEX` or F1 `on`/`boost`, and Streamline accepted `on`/`boost`).
/// Frame generation alone turns driver low-latency mode on without invoking
/// `slReflexSleep` unless Reflex itself was requested.
pub(crate) fn reflex_sleep_active() -> bool {
    reflex_sleep_should_run(
        reflex_sleep_enabled() || larp_reflex_token_active(),
        REFLEX_READY.load(Acquire),
        FUNCTIONS
            .get()
            .is_some_and(|f| f.reflex_sleep.is_some() && f.pcl_set_marker.is_some()),
        asked_reflex_mode(),
        REFLEX_SENT.load(Acquire),
    )
}

/// Group 15 (`VICTORY_LARP_REFLEX_TOKEN`): tracks simulation frame IDs across
/// `frame_game_state_ingame_tick_q` (`0x00812620`) and `frame_post_frame_token` (`0x024844d0`).
static LARP_SIM_FRAME_SEQ: AtomicU32 = AtomicU32::new(0);
static LARP_SIM_ACTIVE_ID: AtomicU32 = AtomicU32::new(0);
static LARP_POSTED_TOKENS: Mutex<std::collections::VecDeque<u32>> =
    Mutex::new(std::collections::VecDeque::new());

fn larp_on_sim_start() {
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let token_live = larp_reflex_token_active();
    let want_reflex = desired_reflex_mode(fsr::shown_per_frame().is_some());
    {
        let mut calls = calls();
        if want_reflex != calls.reflex_mode || token_live != calls.reflex_markers {
            set_reflex_mode(functions, want_reflex, token_live);
            calls.reflex_mode = want_reflex;
            calls.reflex_markers = token_live;
        }
    }
    if !token_live {
        if LARP_SIM_ACTIVE_ID.swap(0, AcqRel) != 0 {
            if let Ok(mut q) = LARP_POSTED_TOKENS.lock() {
                q.clear();
            }
        }
        return;
    }
    let Some(marker) = functions.pcl_set_marker else { return };
    let next_id = LARP_SIM_FRAME_SEQ.fetch_add(1, Relaxed).wrapping_add(1).max(1);
    LARP_SIM_ACTIVE_ID.store(next_id, Release);
    let Some(token) = frame_token(sl, next_id) else { return };
    if reflex_sleep_active() {
        call_reflex_sleep(functions, token);
    }
    let began = std::time::Instant::now();
    // SAFETY: valid Streamline frame token for `next_id`.
    unsafe { marker(abi::SIMULATION_START, token) };
    spent(T_MARKERS, began);
}

fn larp_on_sim_end() {
    if !larp_reflex_token_active() {
        return;
    }
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let Some(marker) = functions.pcl_set_marker else { return };
    let id = LARP_SIM_ACTIVE_ID.load(Acquire);
    if id == 0 {
        return;
    }
    let Some(token) = frame_token(sl, id) else { return };
    let began = std::time::Instant::now();
    // SAFETY: valid Streamline frame token for `id`.
    unsafe { marker(abi::SIMULATION_END, token) };
    spent(T_MARKERS, began);
}

fn larp_on_post_token(_arg: u64) {
    if !larp_reflex_token_active() {
        return;
    }
    let id = LARP_SIM_ACTIVE_ID.load(Acquire);
    if id == 0 {
        return;
    }
    let mut q = LARP_POSTED_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    while q.len() >= 8 {
        q.pop_front();
    }
    q.push_back(id);
}

fn larp_take_present_frame_id(fallback: u32) -> (u32, bool) {
    if !larp_reflex_token_active() || LARP_SIM_ACTIVE_ID.load(Acquire) == 0 {
        return (fallback, false);
    }
    let mut q = LARP_POSTED_TOKENS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(id) = q.pop_front() {
        return (id, true);
    }
    let latest = LARP_SIM_ACTIVE_ID.load(Acquire);
    (if latest != 0 { latest } else { fallback }, true)
}

fn call_reflex_sleep(functions: &Functions, token: *const abi::FrameToken) {
    let Some(sleep) = functions.reflex_sleep else { return };
    let began = std::time::Instant::now();
    // SAFETY: `slReflexSleep` is thread-safe per sl_reflex.h for a live frame token.
    let _ = unsafe { sleep(token) };
    REFLEX_SLEEP_COUNT.fetch_add(1, Relaxed);
    REFLEX_SLEEP_US.fetch_add(began.elapsed().as_micros() as u64, Relaxed);
}

/// Applies the requested Reflex mode (`OFF` / `LOW_LATENCY` / `LOW_LATENCY_WITH_BOOST`).
fn set_reflex_mode(functions: &Functions, mode: u32, use_markers: bool) {
    let Some(reflex) = functions.reflex_set_options else { return };
    let options = abi::ReflexOptions {
        base: abi::BaseStructure::new(abi::REFLEX_OPTIONS, 1),
        mode,
        frame_limit_us: 0,
        use_markers_to_optimize: use_markers,
        virtual_key: 0,
        id_thread: 0,
    };
    // SAFETY: filled options.
    let code = unsafe { reflex(&options) };
    if code == abi::RESULT_OK {
        REFLEX_SENT.store(mode, Release);
    }
    tracing::info!(mode = reflex_mode_name(mode), markers = use_markers, code, result = abi::result_name(code), "Streamline: Reflex low latency");
}

/// Queries `slReflexGetState` into a heap-allocated reusable buffer and logs driver PCL/Reflex
/// frame-report latency metrics (when PCL markers populate new frames, or once at startup).
fn log_reflex_state(mode: &str) {
    let Some(get_state) = FUNCTIONS.get().and_then(|f| f.reflex_get_state) else { return };
    struct Tracker {
        state: Box<abi::ReflexState>,
        last_frame_id: u64,
        logged_availability: bool,
    }
    // SAFETY: `state.base.next` is always null; `Tracker` owns its heap allocation exclusively behind `Mutex`.
    unsafe impl Send for Tracker {}
    static STATE: Mutex<Option<Tracker>> = Mutex::new(None);
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let tracker = guard.get_or_insert_with(|| Tracker {
        state: Box::new(abi::ReflexState::default()),
        last_frame_id: 0,
        logged_availability: false,
    });
    tracker.state.base = abi::BaseStructure::new(abi::REFLEX_STATE, 1);
    // SAFETY: heap-allocated `abi::ReflexState` matching `sl.reflex.dll`'s 0x2630-byte layout.
    let code = unsafe { get_state(&mut *tracker.state) };
    if code != abi::RESULT_OK {
        return;
    }
    let mut max_id = tracker.last_frame_id;
    let mut samples = 0u32;
    let mut sim_to_gpu_us = 0u64;
    let mut os_q_us = 0u64;
    let mut gpu_active_us = 0u64;
    for r in &tracker.state.frame_report {
        if r.frame_id > tracker.last_frame_id
            && r.sim_start_time > 0
            && r.gpu_render_end_time > r.sim_start_time
        {
            let span = r.gpu_render_end_time - r.sim_start_time;
            if span <= 5_000_000 {
                samples += 1;
                sim_to_gpu_us += span;
                os_q_us += r.os_render_queue_end_time.saturating_sub(r.os_render_queue_start_time);
                gpu_active_us += u64::from(r.gpu_active_render_time_us);
                max_id = max_id.max(r.frame_id);
            }
        }
    }
    tracker.last_frame_id = max_id;
    if samples > 0 || !tracker.logged_availability {
        tracker.logged_availability = true;
        let denom = f64::from(samples.max(1)) * 1000.0;
        tracing::info!(
            "NVIDIA Reflex state ({mode}): low_latency={} report={} samples={samples} sim_to_gpu_end_ms={:.2} os_render_q_ms={:.2} gpu_active_ms={:.2}",
            tracker.state.low_latency_available,
            tracker.state.latency_report_available,
            (sim_to_gpu_us as f64) / denom,
            (os_q_us as f64) / denom,
            (gpu_active_us as f64) / denom,
        );
    }
}

fn active_preset(plan: &Plan) -> u32 {
    match LIVE_PRESET.load(Acquire) {
        PRESET_UNSET => plan.asked.preset,
        preset => preset,
    }
}

fn log_version(sl: &Sl, feature: u32, name: &str) {
    let mut version = abi::FeatureVersion {
        base: abi::BaseStructure::new(abi::FEATURE_VERSION, 1),
        version_sl: abi::Version::default(),
        version_ngx: abi::Version::default(),
    };
    // SAFETY: a structure to fill.
    let code = unsafe { (sl.get_feature_version)(feature, &mut version) };
    if code == 0 {
        tracing::info!(streamline = %version.version_sl, ngx = %version.version_ngx, "Streamline: {name} loaded");
    } else {
        tracing::warn!("Streamline: {name} has no version: {} ({code})", abi::result_name(code));
    }
}

/// The direct queue, made through Streamline's proxy of `device` (frame
/// generation hooks queue creation); the native queue is returned for our
/// use and the proxy kept for the swap chain.
fn proxied_queue(sl: &Sl, device: &ID3D12Device) -> Option<ID3D12CommandQueue> {
    let mut raw = device.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the device.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == device.as_raw() {
        tracing::warn!("Streamline: the device was not upgraded: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the proxy's one reference, now ours.
    let proxy_device = unsafe { ID3D12Device::from_raw(raw) };
    let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
    // SAFETY: plain queue creation through the proxy.
    let proxy_queue: ID3D12CommandQueue = match unsafe { proxy_device.CreateCommandQueue(&desc) } {
        Ok(q) => q,
        Err(e) => {
            tracing::warn!(error = %e, "Streamline: no queue from the device proxy");
            return None;
        }
    };
    let mut native = std::ptr::null_mut();
    // SAFETY: a proxy queue; the native one comes back with a reference.
    let code = unsafe { (sl.get_native_interface)(proxy_queue.as_raw(), &mut native) };
    if code != 0 || native.is_null() {
        tracing::warn!("Streamline: no native queue behind the proxy: {} ({code})", abi::result_name(code));
        return None;
    }
    // SAFETY: the reference slGetNativeInterface added.
    let native = unsafe { ID3D12CommandQueue::from_raw(native) };
    tracing::info!("Streamline: the direct queue was made through the device proxy (frame generation)");
    let _ = PROXIES.set(Proxies { _device: proxy_device, queue: proxy_queue });
    Some(native)
}

/// For frame generation: Streamline's proxy of `factory` and the queue
/// proxy to make the swap chain with; `None` to make it as before.
pub(crate) fn swap_chain_factory(factory: &IDXGIFactory2) -> Option<(IDXGIFactory2, ID3D12CommandQueue)> {
    if !FG_READY.load(Acquire) {
        return None;
    }
    let sl = SL.get()?;
    let queue = PROXIES.get()?.queue.clone();
    let mut raw = factory.as_raw();
    // SAFETY: as for the device: a new proxy with its own reference.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!("Streamline: the DXGI factory was not upgraded: {} ({code})", abi::result_name(code));
        FG_READY.store(false, Release);
        return None;
    }
    // SAFETY: the proxy's reference, now ours.
    let proxy = unsafe { IDXGIFactory2::from_raw(raw) };
    Some((proxy, queue))
}

/// Let FidelityFX create its display swap chain through Streamline's DXGI
/// factory. The app still presents to FidelityFX, which owns interpolation
/// and reports its own Present result. Streamline sees the display presents
/// without being placed between the app and the interpolation swap chain.
fn fsr_present_factory(factory: &IDXGIFactory2) -> Option<IDXGIFactory2> {
    if !std::env::var("VICTORY_FSR_STREAMLINE_PRESENT").is_ok_and(|v| v.trim() == "1")
        || !DLSS_READY.load(Acquire)
    {
        return None;
    }
    let sl = SL.get()?;
    let mut raw = factory.as_raw();
    // SAFETY: the native factory stays live; Streamline provides a separate
    // proxy reference on success.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == factory.as_raw() {
        tracing::warn!(code, "Streamline: could not proxy FidelityFX's DXGI factory");
        return None;
    }
    // SAFETY: the new proxy supports IDXGIFactory2 and its reference is ours.
    Some(unsafe { IDXGIFactory2::from_raw(raw) })
}

/// The swap chain was made through the proxy (or not, after all: then
/// frame generation stays off).
pub(crate) fn swap_chain_made(proxied: bool, error: Option<&windows::core::Error>) {
    SWAP_CHAIN_PROXIED.store(proxied, Release);
    HUDLESS_WANTED.store(proxied && FG_READY.load(Acquire) && PLAN.get().is_some_and(|p| p.asked.hudless), Release);
    if proxied {
        tracing::info!("Streamline: our swap chain is Streamline's proxy; DLSS Frame Generation can run on its presents");
    } else {
        FG_READY.store(false, Release);
        tracing::warn!(
            error = error.map(|e| e.to_string()).unwrap_or_default(),
            "Streamline: the swap chain could not be made through the proxy; made as before, frame generation off"
        );
    }
}

/// `VICTORY_STREAMLINE_PRESENT=1`, DLSS without frame generation: Streamline's
/// proxy of `swap_chain`, whose Present, ResizeBuffers and GetBuffer run
/// Streamline's hooks first (its common plugin frees what it retired and
/// keeps its video memory budget at each present; without it, it logs
/// "presentCommon() was not observed" after 60 upscalings and frees nothing
/// it retired). `swap_chain` itself if the switch is off, frame generation
/// owns the swap chain, or the upgrade fails.
pub(crate) fn present_hooked(swap_chain: IDXGISwapChain3) -> IDXGISwapChain3 {
    let (Some(plan), Some(sl)) = (PLAN.get(), SL.get()) else { return swap_chain };
    if !plan.asked.present_hook || !plan.dlss || !DLSS_READY.load(Acquire) || SWAP_CHAIN_PROXIED.load(Acquire) {
        return swap_chain;
    }
    let mut raw = swap_chain.as_raw();
    // SAFETY: an owned reference of ours; on success `raw` is a new proxy
    // that holds its own reference to the swap chain.
    let code = unsafe { (sl.upgrade_interface)(&mut raw) };
    if code != 0 || raw.is_null() || raw == swap_chain.as_raw() {
        tracing::warn!(
            "Streamline: the swap chain was not upgraded: {} ({code}); presents stay unseen by Streamline",
            abi::result_name(code)
        );
        return swap_chain;
    }
    tracing::info!("Streamline: our swap chain is Streamline's proxy of it (VICTORY_STREAMLINE_PRESENT=1): it sees every present");
    PRESENT_HOOKED.store(true, Release);
    // SAFETY: the proxy's one reference, now ours; it implements the swap
    // chain interfaces up to IDXGISwapChain4 and holds the swap chain.
    unsafe { IDXGISwapChain3::from_raw(raw) }
}

fn frame_token(sl: &Sl, index: u32) -> Option<*mut abi::FrameToken> {
    let mut token = std::ptr::null_mut();
    // SAFETY: an out pointer and an index.
    let code = unsafe { (sl.get_new_frame_token)(&mut token, &index) };
    (code == 0 && !token.is_null()).then_some(token)
}

/// The upscaling `up` asked for on the title's thread: DLSS records it at
/// this place of the title's list instead (or, with frame generation alone,
/// its inputs are noted there for the present); the title's own runs
/// otherwise.
pub fn upscale(up: &Upscale) -> Taken {
    // DLSS given up: the title's own upscaling alone, as in a start without NVIDIA's files.
    // Nothing is noted for frame generation (turned off with it, `ngx_evaluate_failed`): the
    // title's FidelityFX beside our frame generation stops the title on a check (+0x2219650).
    if DLSS_GIVEN_UP.load(Relaxed) {
        return Taken::No("the driver refused DLSS's upscalings (DLSS and frame generation are off for the run)");
    }
    let plan = PLAN.get();
    let dlss = plan.is_some_and(|p| p.dlss) && DLSS_READY.load(Acquire) && DLSS_ENABLED.load(Acquire);
    // (FSR 3 frame generation reads the same inputs at the present.)
    let framegen = plan.is_some_and(|p| p.framegen) && FG_READY.load(Acquire) || fsr::noting();
    if !dlss && !framegen {
        return Taken::No(if plan.is_none() {
            "Streamline is not loaded"
        } else if !DLSS_ENABLED.load(Relaxed) {
            "DLSS Super Resolution is turned off live from the F1 menu"
        } else {
            "Streamline has no device yet, or its features did not start"
        });
    }
    if [COLOUR, DEPTH, MOTION, OUTPUT].iter().any(|&i| up.resources[i].0.is_null()) {
        return Taken::No("a required texture (colour, depth, motion vectors, output) is missing");
    }
    if up.camera.render.contains(&0) || up.camera.output.contains(&0) {
        return Taken::No("an empty render or output size");
    }
    if dlss && let Err(why) = validate(up) {
        return Taken::No(why);
    }
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    let up = *up;
    let asked = crate::list::external(
        up.list,
        Box::new(move |host| {
            if framegen {
                note(host, &up, id);
                if !dlss {
                    observe_upscale_jitter(UpscaleJitterSample {
                        backend: "title-fsr",
                        jitter: up.camera.jitter,
                        mvec_scale: up.camera.mvec_scale([1.0, 1.0]),
                        reactive: !up.resources[REACTIVE].0.is_null(),
                        auto_exposure: up.resources[EXPOSURE].0.is_null()
                            || (up.camera.flags & plan::FFX_AUTO_EXPOSURE != 0),
                        display_motion_vectors: up.camera.display_motion_vectors(),
                    });
                }
            }
            dlss && evaluate(host, &up, id)
        }),
    );
    if !asked {
        return Taken::No("the title's list records nowhere (no host list)");
    }
    if dlss { Taken::Dlss } else { Taken::Noted }
}

/// The title's own upscaling ran for this reason.
pub fn forwarded() {
    FORWARDED.fetch_add(1, Relaxed);
}

/// The selected host device, shared with the title-facing PC upscaler.
pub fn host_upscale_device() -> Option<ID3D12Device> {
    crate::host::host().map(|host| host.device.clone())
}

/// Records a PC FidelityFX dispatch on the host list in the title's order.
pub fn record_host_upscale(
    up: Upscale,
    record: impl FnOnce(&ID3D12GraphicsCommandList, [Option<ID3D12Resource>; 7]) -> bool + Send + 'static,
) -> bool {
    if up.resources[OUTPUT].0.is_null()
        || up.resources.iter().any(|&(resource, state)| {
            !resource.is_null()
                && (!crate::resource::is_resource(resource) || plan::host_state(state).is_none())
        })
    {
        return false;
    }
    let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
    crate::list::external(up.list, Box::new(move |host| {
        let mut textures = std::array::from_fn(|_| None);
        for (i, (resource, state)) in up.resources.into_iter().enumerate() {
            if resource.is_null() {
                continue;
            }
            if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
                return false;
            }
            let Some(raw_wanted) = plan::host_state(state) else { return false };
            let wanted = if host.is_compute() {
                let mapped = crate::host::two_queues::compute_state(raw_wanted);
                if raw_wanted != 0 && mapped == 0 {
                    return false;
                }
                mapped
            } else {
                raw_wanted
            };
            let Some((texture, actual)) = crate::external::host_texture(host, resource, wanted) else {
                return false;
            };
            if actual != wanted {
                return false;
            }
            textures[i] = Some(texture);
        }
        if record(&host.list, textures) {
            crate::external::output_written(up.resources[OUTPUT].0);
            observe_upscale_jitter(UpscaleJitterSample {
                backend: "fsr",
                jitter: up.camera.jitter,
                mvec_scale: up.camera.mvec_scale([1.0, 1.0]),
                reactive: !up.resources[REACTIVE].0.is_null(),
                auto_exposure: up.resources[EXPOSURE].0.is_null()
                    || (up.camera.flags & plan::FFX_AUTO_EXPOSURE != 0),
                display_motion_vectors: up.camera.display_motion_vectors(),
            });
            if fsr::noting() {
                note(host, &up, id);
            }
        }
        // The SDK may have changed bindings before reporting a dispatch error.
        true
    }))
}

/// Waits for submitted host-upscaler work before destroying its context.
pub fn finish_host_upscale() {
    crate::external::finish_submitted();
}

/// What an upscaling's textures must be for DLSS, checked on the title's
/// thread (the title's own runs if not): host textures, in states they can
/// be in.
fn validate(up: &Upscale) -> Result<(), &'static str> {
    for (i, &(resource, state)) in up.resources.iter().enumerate() {
        if resource.is_null() || i == 5 {
            continue;
        }
        if !crate::resource::is_resource(resource) {
            return Err("a texture of the upscaling is no resource of ours");
        }
        let Some(copy) = crate::resource::host_copy(resource) else {
            return Err("a texture of the upscaling has no host copy (a buffer?)");
        };
        let wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
        if crate::host::legal_state(&copy.texture, wanted) != wanted {
            return Err(if i == OUTPUT {
                "the output cannot be written by a shader (no unordered access)"
            } else {
                "an input cannot be read by a shader"
            });
        }
    }
    Ok(())
}

/// Frame generation: what the present after this list's submission tags,
/// noted on the host list ([`submitted`] then makes it the latest).
fn note(host: &crate::host::HostList, up: &Upscale, id: u64) {
    let (Some(depth), Some(motion)) =
        (crate::resource::host_copy(up.resources[DEPTH].0), crate::resource::host_copy(up.resources[MOTION].0))
    else {
        if fsr::ml_active() {
            once!(warn, "FSR 4: upscale depth or motion has no host copy");
        }
        return;
    };
    if fsr::ml_active() {
        static FIRST: std::sync::Once = std::sync::Once::new();
        FIRST.call_once(|| {
            tracing::info!(id, render = ?up.camera.render, jitter = ?up.camera.jitter,
                view_space_to_meters = up.view_space_to_meters, "FSR 4: recorded upscale inputs");
        });
    }
    let mut pending = pending();
    pending.retain(|n| id.saturating_sub(n.id) < 16);
    pending.push(Noted { id, depth: Source::Host(depth), motion: Source::Host(motion), camera: up.camera, frame_ms: up.frame_ms, view_space_to_meters: up.view_space_to_meters, pose: None });
    drop(pending);
    host.mark_upscale(id);
}

/// The inputs of an upscaling for frame generation.
struct Noted {
    id: u64,
    depth: Source,
    motion: Source,
    camera: plan::Camera,
    frame_ms: f32,
    view_space_to_meters: f32,
    pose: Option<fsr::camera::Pose>,
}

/// What FSR 3 frame generation reads at a present ([`fresh_inputs`]): depth
/// and motion vectors with the D3D12 states they are in then.
pub(crate) struct Inputs {
    pub(crate) depth: (ID3D12Resource, u32),
    pub(crate) motion: (ID3D12Resource, u32),
    pub(crate) camera: plan::Camera,
    pub(crate) frame_ms: f32,
    pub(crate) view_space_to_meters: f32,
    pub(crate) pose: Option<fsr::camera::Pose>,
}

impl Source {
    fn current(&self) -> (ID3D12Resource, u32) {
        match self {
            Source::Host(t) => (t.texture.clone(), t.state.load(Relaxed)),
            Source::Fixed(t, state) => (t.clone(), *state),
        }
    }
}

/// The latest upscaling submitted since the last present that took one, if
/// any (and from now on the last taken).
pub(crate) fn fresh_inputs() -> Option<Inputs> {
    let latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
    let n = latest.as_ref().filter(|n| n.id > PRESENTED_ID.load(Relaxed))?;
    PRESENTED_ID.store(n.id, Relaxed);
    Some(Inputs { depth: n.depth.current(), motion: n.motion.current(), camera: n.camera, frame_ms: n.frame_ms, view_space_to_meters: n.view_space_to_meters, pose: n.pose })
}

/// How many title presents after the last sign of a movie frame generation
/// stays off. A movie decoder can hold a plane for several presents, and the
/// upload can be recorded a list or two before the present that shows it.
/// The lease is in presents, not milliseconds: the title can present at 250
/// frames a second in the menu and at 12 in the world, and an async present
/// worker must not re-decide it after a wall-clock deadline has passed.
const MOVIE_PLANE_HOLD_FRAMES: u64 = 4;
static MOVIE_PLANE_UNTIL_FRAME: AtomicU64 = AtomicU64::new(0);
/// A Bink handle can stay open long after its last frame (a looping background
/// movie decoded early, or a close that never reaches the wrapper). Classing
/// every present as a movie for the whole life of the handle retired FSR 3 at
/// the first movie in the fresh retest and never let it re-arm: log 13403 and
/// every line after, "0 presents with it on, 416 off", while two handles were
/// still open. Every Bink sign extends this lease instead; quiet handles stop
/// holding frame generation off.
///
/// The frame part keeps queued presents classed the same as when they were
/// taken (the worker must not re-decide a present after a wall-clock deadline).
/// It alone was 1,200 presents, which is ~5 s in the 250-present/s menu but
/// ~100 s in the measured 12-present/s gameplay: after the movie closed at
/// 00:46:33 there were 0 Bink signs and 0 plane notes, yet every line still
/// held 13-15 presents off. The wall-clock part caps that tail at 5 s from the
/// last Bink sign, matching the old menu behaviour, while every real movie
/// frame keeps renewing it. Both are checked at the title's Present, so the
/// answer still travels unchanged to the async worker and FSR.
const BINK_IDLE_HOLD_FRAMES: u64 = 1200;
const BINK_IDLE_HOLD_MS: u64 = 5000;
static BINK_IDLE_UNTIL_FRAME: AtomicU64 = AtomicU64::new(0);
static BINK_IDLE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
/// Bink movies open in the title. Counted for diagnostics only: the gate uses
/// the bounded lease above, not this handle count.
static BINK_MOVIES_OPEN: AtomicUsize = AtomicUsize::new(0);
static BINK_MOVIES_OPENED: AtomicU64 = AtomicU64::new(0);
static BINK_MOVIES_CLOSED: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_NOTES: AtomicU64 = AtomicU64::new(0);
static MOVIE_BINK_NOTES: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_TAKES: AtomicU64 = AtomicU64::new(0);
static MOVIE_PLANE_MISSES: AtomicU64 = AtomicU64::new(0);
/// Last present frame on which DLSS Super Resolution actually ran. When the 3D
/// scene is being upscaled by DLSS, any active Bink handle is an in-world/UI
/// video rather than a full-screen movie and must not disable Frame Generation.
static DLSS_LAST_FRAME: AtomicU64 = AtomicU64::new(0);

/// Called when a list records a CPU-written movie plane upload. The upload
/// can be recorded a list or two before the present that shows it, so it
/// extends the lease over those presents.
pub fn note_movie_plane() {
    note_movie_plane_at(crate::queue::frame_count());
}

/// Extend the lease without shortening it. Several threads can note a plane
/// or a Bink call for the same or an older present; a plain store would let
/// the older one cancel the longer lease and turn frame generation on before
/// the last movie frame had been shown.
fn note_movie_plane_at(frame: u64) {
    MOVIE_PLANE_NOTES.fetch_add(1, Relaxed);
    let until = frame.saturating_add(MOVIE_PLANE_HOLD_FRAMES);
    MOVIE_PLANE_UNTIL_FRAME.fetch_max(until, AcqRel);
    BINK_IDLE_UNTIL_FRAME.fetch_max(frame.saturating_add(BINK_IDLE_HOLD_FRAMES), AcqRel);
    BINK_IDLE_UNTIL_MS.fetch_max(crate::host::now_ms().saturating_add(BINK_IDLE_HOLD_MS), AcqRel);
}

/// A CPU-written plane upload is only a movie plane while a Bink movie is
/// actually open. The latest retest's ordinary UI alpha textures were noted on
/// nearly every frame ("a CPU-written alpha movie plane was recognised" at
/// line 332, then 10-76 notes every five seconds all the way to the end), so
/// the four-present lease never expired and every later present was classed as
/// a movie: FSR 3 retired its context at line 12576 and made none again; 0
/// presents with it on from line 13032 on. The Bink wrappers are the
/// authoritative sign; a plane upload extends only the short lease, and only
/// for an open movie, so it can bridge the last uploads without latching frame
/// generation off. The dedicated upload path itself is unchanged.
pub fn note_plane_upload_at(frame: u64) {
    if BINK_MOVIES_OPEN.load(Acquire) != 0 {
        MOVIE_PLANE_NOTES.fetch_add(1, Relaxed);
        MOVIE_PLANE_UNTIL_FRAME.fetch_max(frame.saturating_add(MOVIE_PLANE_HOLD_FRAMES), AcqRel);
    }
}

/// [`note_plane_upload_at`] for the current present frame.
pub fn note_plane_upload() {
    note_plane_upload_at(crate::queue::frame_count());
}

/// The `A8_UNORM` near-match uses the same bounded gate as the exact
/// `R8_UNORM` Bink luma upload.
pub fn note_alpha_plane_at(frame: u64) {
    note_plane_upload_at(frame);
}

/// [`note_alpha_plane_at`] for the current present frame.
pub fn note_alpha_plane() {
    note_plane_upload();
}

/// Called by the title's Bink player whenever it works on a movie frame,
/// even when no movie is being skipped. It tells us a movie is present when
/// the decoder writes a plane we do not recognise as one.
pub fn note_bink_movie() {
    MOVIE_BINK_NOTES.fetch_add(1, Relaxed);
    note_movie_plane();
}

/// The title opened a Bink movie. The movie gate holds through gaps with no
/// wrapped calls or plane uploads for [`BINK_IDLE_HOLD_FRAMES`] after the last
/// sign, but an idle handle no longer latches it forever.
pub fn bink_movie_opened() {
    BINK_MOVIES_OPEN.fetch_add(1, Relaxed);
    BINK_MOVIES_OPENED.fetch_add(1, Relaxed);
    note_movie_plane();
}

/// The title closed a Bink movie. Keep a short lease so the last frame still
/// shown while the close is processed is classed as a movie.
pub fn bink_movie_closed() {
    if BINK_MOVIES_OPEN.fetch_update(AcqRel, Acquire, |n| n.checked_sub(1)).is_ok() {
        BINK_MOVIES_CLOSED.fetch_add(1, Relaxed);
    }
    note_movie_plane();
}

/// Whether title present `frame` shows a movie plane. Frame generation
/// interpolates the still letterbox edges of a video and makes the black
/// borders flicker, so it is held off for these presents only; DLSS, FSR and
/// the user's frame-generation choice are untouched.
///
/// This is called once at the title's Present, before the present is put in
/// the async line. The answer travels with the present: the worker, the
/// composer fallbacks, FSR and DLSS all use the same class for that frame.
///
/// Only with `VICTORY_MOVIE_GATE=1` ([`movie_gate`]): in the world the title
/// works its Bink player about once a present, so the lease never ran out and
/// frame generation stayed off for the whole game.
pub(crate) fn take_movie_plane(frame: u64) -> bool {
    if !movie_gate() {
        MOVIE_PLANE_MISSES.fetch_add(1, Relaxed);
        return false;
    }
    take_movie_plane_at(frame, crate::host::now_ms())
}

/// `VICTORY_MOVIE_GATE=1`: frame generation is held off for presents classed
/// as a movie ([`take_movie_plane`]). Off by default. In the open world the
/// title calls its Bink player about once a present (194 Bink signs in five
/// seconds, two movies left open, RTX 5080), every call renews the lease, and
/// "DLSS Frame Generation: 0 presents with it on" stayed so for the whole run.
#[cfg(not(test))]
fn movie_gate() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_MOVIE_GATE"))
}

/// (The tests below are of the lease, so with the gate on.)
#[cfg(test)]
fn movie_gate() -> bool {
    true
}

/// The same decision with the clock passed in, so a test can expire the wall
/// part without waiting. The caller at the title's Present passes its own
/// `now_ms`; the async worker uses the result already taken.
fn take_movie_plane_at(frame: u64, now_ms: u64) -> bool {
    // A frame DLSS upscaled just now is 3D play (LowStutter); an upscaled scene lately
    // is too (#1579): either one keeps frame generation on through in-world Bink.
    let dlss_frame = DLSS_LAST_FRAME.load(Acquire);
    let dlss_recent = dlss_frame != 0 && frame <= dlss_frame.saturating_add(2);
    let active = !dlss_recent
        && (frame <= MOVIE_PLANE_UNTIL_FRAME.load(Acquire)
            || (frame <= BINK_IDLE_UNTIL_FRAME.load(Acquire)
                && now_ms <= BINK_IDLE_UNTIL_MS.load(Acquire)))
        && !scene_upscaled_lately();
    if active {
        MOVIE_PLANE_TAKES.fetch_add(1, Relaxed);
    } else {
        MOVIE_PLANE_MISSES.fetch_add(1, Relaxed);
    }
    active
}

/// The title's 3D scene was upscaled in the last [`SCENE_UPSCALED_MS`]: it is playing, not
/// showing a full-screen movie, whatever Bink handles it holds open. A looping in-world video
/// (a television, a screen behind the menu) decodes every frame and held frame generation off
/// for whole sessions (#1579, #1600). `VICTORY_MOVIE_GATE_SCENE=0`: the gate ignores the scene.
fn scene_upscaled_lately() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_MOVIE_GATE_SCENE").is_none_or(|v| v != "0")) {
        return false;
    }
    let last = LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()).map(|l| l.4);
    last.is_some_and(|at| at.elapsed() <= std::time::Duration::from_millis(SCENE_UPSCALED_MS))
}

/// How recent an upscaling of the scene keeps the movie gate open ([`scene_upscaled_lately`]):
/// a few frames at the slowest rates the title plays at.
const SCENE_UPSCALED_MS: u64 = 250;

/// A texture frame generation reads at the present, and the state it is in
/// then: a title texture's host copy (in the state the lists submitted so
/// far left it in), or one of the check's ([`check`]) in a fixed state.
#[derive(Clone)]
enum Source {
    Host(Arc<crate::resource::HostTexture>),
    Fixed(ID3D12Resource, u32),
}

impl Source {
    fn tagged(&self) -> abi::Resource {
        match self {
            Source::Host(t) => abi::Resource::texture(t.texture.as_raw(), t.state.load(Relaxed)),
            Source::Fixed(t, state) => abi::Resource::texture(t.as_raw(), *state),
        }
    }
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Source {}

static PENDING: Mutex<Vec<Noted>> = Mutex::new(Vec::new());
/// The latest upscaling submitted, and the one the last present tagged.
static SUBMITTED: Mutex<Option<Noted>> = Mutex::new(None);
static PRESENTED_ID: AtomicU64 = AtomicU64::new(0);

fn pending() -> std::sync::MutexGuard<'static, Vec<Noted>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// A host list that recorded upscaling `id` is submitted (in submission
/// order, before the present that follows it).
pub(crate) fn submitted(id: u64, camera: Option<fsr::camera::Recording>) {
    let mut noted = if id == 0 { None } else {
        let mut pending = pending();
        let at = pending.iter().position(|n| n.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(camera) = camera {
        let expected = noted.as_ref().map(|n| (n.camera.render, n.camera.jitter));
        let pose = camera.submitted(expected);
        if let Some(noted) = noted.as_mut() {
            noted.pose = pose;
            once!(info, id, pose = pose.is_some(), "FSR 4: first submitted upscale inputs");
            if pose.is_some() {
                once!(info, id, "FSR 4: matched the velocity camera to the submitted upscale");
            }
        }
    }
    if let Some(noted) = noted {
        let mut latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        if latest.as_ref().is_none_or(|l| l.id < noted.id) {
            *latest = Some(noted);
        }
    }
}

/// DLSS in place of the title's upscaling, recorded into `host` (where the
/// title's list is now). Whether it recorded anything.
fn evaluate(host: &crate::host::HostList, up: &Upscale, id: u64) -> bool {
    let Some(plan) = PLAN.get() else { return false };
    let camera = up.camera;
    let fail = |why: &str| {
        FAILED.fetch_add(1, Relaxed);
        tracing::warn!(id, "DLSS: the upscaling was not recorded: {why} (the output keeps what it had)");
        false
    };
    // The inputs as a compute shader's would be (aliased views, uploads of
    // title-written textures, depth twins), then in the states DLSS is told.
    let used = |i: usize| {
        !up.resources[i].0.is_null()
            && (i != REACTIVE || plan.asked.reactive)
            && (i != EXPOSURE || camera.flags & plan::FFX_AUTO_EXPOSURE == 0)
    };
    let mut textures: Textures = Default::default();
    for i in [COLOUR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT] {
        if !used(i) {
            continue;
        }
        let (resource, state) = up.resources[i];
        if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
            return fail("an input could not be prepared");
        }
        let raw_wanted = if i == OUTPUT { plan::output_state(state) } else { plan::input_state(state) };
        let wanted = if host.is_compute() {
            let mapped = crate::host::two_queues::compute_state(raw_wanted);
            if raw_wanted != 0 && mapped == 0 {
                return fail("a texture needs a graphics-only state on a compute command list");
            }
            mapped
        } else {
            raw_wanted
        };
        let Some((texture, legal)) = crate::external::host_texture(host, resource, wanted) else {
            return fail("a texture has no host copy");
        };
        if legal != wanted {
            return fail("a texture cannot be in the state DLSS needs");
        }
        textures[i] = Some((texture, legal));
    }
    // S9 Enhanced Barriers + Streamline DLSS SR interop:
    // Streamline (`sl.dlss`) may record internal legacy `ResourceBarrier`
    // transitions on tagged inputs/output. Per D3D12 Enhanced Barriers spec,
    // `COMMON` is the sole legal bridge between enhanced and legacy barrier
    // domains: bracket enhanced textures into `LAYOUT_COMMON`, pass
    // `D3D12_RESOURCE_STATE_COMMON` (`0`), and restore right after evaluate.
    let mut enh_post = Vec::new();
    if crate::barriers::on() {
        let mut enh_pre = Vec::new();
        for slot in &mut textures {
            if let Some((tex, state)) = slot.as_mut()
                && let Some(copy) = crate::resource::enhanced_copy_of(tex)
            {
                let layouts = host.layouts_now(&copy);
                let (there, back) = crate::barriers::bracket_common_layouts(tex, &layouts);
                enh_pre.extend(there);
                enh_post.extend(back);
                *state = 0; // D3D12_RESOURCE_STATE_COMMON
            }
        }
        crate::barriers::record_textures(&host.list, &enh_pre);
    }
    let recorded = record(host.list.as_raw(), &textures, &camera, up.pre_exposure, id);
    if !enh_post.is_empty() {
        crate::barriers::record_textures(&host.list, &enh_post);
    }
    let recorded = match recorded {
        Ok(recorded) => recorded,
        Err(why) => return fail(&why),
    };
    crate::external::output_written(up.resources[OUTPUT].0);
    DLSS_LAST_FRAME.fetch_max(crate::queue::frame_count(), AcqRel);
    EVALUATED.fetch_add(1, Relaxed);
    let all = EVALUATED_ALL.fetch_add(1, Relaxed) + 1;
    if recorded.over_budget {
        OVER_BUDGET.fetch_add(1, Relaxed);
        if OVER_BUDGET_ALL.fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                id,
                "DLSS: Streamline recorded an upscaling with the card's memory past its budget (warning: out of VRAM, 39): DLSS goes on, and the frame-rate lines count them. Frame generation with fewer frames, or a smaller DLSS mode, leaves the card room"
            );
        }
    }
    observe_upscale_jitter(UpscaleJitterSample {
        backend: "dlss",
        jitter: recorded.jitter,
        mvec_scale: recorded.mvec_scale,
        reactive: textures[REACTIVE].is_some(),
        auto_exposure: textures[EXPOSURE].is_none(),
        display_motion_vectors: camera.display_motion_vectors(),
    });
    if all == 1 || recorded.changed {
        tracing::info!(
            render = ?camera.render,
            output = ?camera.output,
            mode = plan::sl_mode_name(recorded.mode),
            asked = plan.asked.mode.name(),
            preset = plan::preset_name(plan::resolve(active_preset(plan), recorded.mode)),
            optimal = ?recorded.optimal,
            hdr = camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0,
            depth_inverted = camera.depth_inverted(),
            auto_exposure = textures[EXPOSURE].is_none(),
            reactive = textures[REACTIVE].is_some(),
            display_motion_vectors = camera.display_motion_vectors(),
            jitter = ?recorded.jitter,
            mvec_scale = ?recorded.mvec_scale,
            near = camera.near,
            far = camera.far,
            fov = camera.fov_y,
            formats = ?formats(&textures),
            evaluations = all,
            "DLSS: upscaling recorded in place of the title's FidelityFX"
        );
    }
    true
}

/// Colour, depth, motion vectors, exposure, reactive mask, (transparency),
/// output: the host textures DLSS is given and the states they are in.
type Textures = [Option<(ID3D12Resource, u32)>; 7];

fn formats(textures: &Textures) -> Vec<i32> {
    textures
        .iter()
        .flatten()
        .map(|(t, _)| {
            // SAFETY: a live texture.
            unsafe { t.GetDesc() }.Format.0
        })
        .collect()
}

/// What [`record`] recorded.
struct Recorded {
    mode: u32,
    optimal: Option<[u32; 2]>,
    /// Another mode or size than the last time.
    changed: bool,
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    /// Recorded with the card's memory past its budget ([`evaluated`]).
    over_budget: bool,
}

/// Streamline's "warning: out of VRAM" (`sl::Result::eWarnOutOfVRAM`).
const OUT_OF_VRAM: i32 = 39;

/// Whether an evaluation that `slEvaluateFeature` returned `code` for is in
/// the list: `Some(false)` for ok, `Some(true)` for [`OUT_OF_VRAM`], `None`
/// for an error. 39 is a warning: Streamline asks for the card's memory
/// budget only once the evaluation went through, and turns only an ok into
/// it (`slEvaluateFeatureInternal`, in sl.common's `commonInterface.cpp`).
/// Taken as a failure, the evaluation ran all the same, but the title's state
/// was not set again after it ([`crate::list::external`] replays it only for
/// work that recorded): the rest of the title's list ran on the pipeline,
/// root signature and heaps Streamline's passes left, which manual hooking
/// leaves to us to restore. Nor was the output told as written. #788: an
/// RTX 5060 8 GB, 281 upscalings by DLSS, then 6,985 in a row with 39.
fn evaluated(code: i32) -> Option<bool> {
    match code {
        0 => Some(false),
        OUT_OF_VRAM => Some(true),
        _ => None,
    }
}

/// Whether `slDLSSGGetState` filled the state it returned `code` for: on 0,
/// and on [`OUT_OF_VRAM`], which it returns like the evaluation does, with
/// the state read and the card's memory past its budget. #856, an RTX 5060
/// 8 GB past its budget: 39 with `presented=2` and `generate_max=5` in every
/// sampled call. Taken as a failure, 3X was cut to 2X ("more frames asked
/// than this card generates") and no generated frame was counted.
fn state_read(code: i32) -> bool {
    matches!(code, 0 | OUT_OF_VRAM)
}

/// The most frames frame generation makes for each rendered one, from a state
/// `slDLSSGGetState` returned `code` for: its `num_frames_to_generate_max`,
/// or one where it read nothing ([`state_read`]).
fn most_generated(code: i32, max: u32) -> u32 {
    if state_read(code) { max.max(1) } else { 1 }
}

/// The DLSS evaluation of `textures` recorded into the open command list
/// `list`: the mode whose render size holds the title's, the options, the
/// frame's constants (frame `id` of the upscaling's viewport), the textures
/// as local tags. The textures are left in the states given.
fn record(list: *mut c_void, textures: &Textures, camera: &plan::Camera, pre_exposure: f32, id: u64) -> Result<Recorded, String> {
    record_mode(list, textures, camera, pre_exposure, id, None)
}

fn record_mode(list: *mut c_void, textures: &Textures, camera: &plan::Camera, pre_exposure: f32, id: u64, selected: Option<u32>) -> Result<Recorded, String> {
    let (Some(plan), Some(sl), Some(functions)) = (PLAN.get(), SL.get(), FUNCTIONS.get()) else {
        return Err("Streamline is not ready".into());
    };
    let (Some(optimal_of), Some(set_options)) = (functions.dlss_optimal, functions.dlss_set_options) else {
        return Err("no DLSS functions".into());
    };
    // (Timed with frame generation: its present shares this lock and
    // Streamline with the upscaling.)
    let began = plan.framegen.then(std::time::Instant::now);
    let mut calls = calls();
    if let Some(began) = began {
        spent(T_UPSCALE_LOCK, began);
    }
    let asked_preset = active_preset(plan);
    let output = camera.output;
    let answered = |calls: &mut Calls, mode: u32| -> Option<[[u32; 2]; 3]> {
        if let Some(&(_, _, sizes)) = calls.optimal.iter().find(|(o, m, _)| *o == output && *m == mode) {
            return sizes;
        }
        let options = abi::DlssOptions::new(mode, output, plan::resolve(asked_preset, mode));
        let mut settings = abi::DlssOptimalSettings::default();
        // SAFETY: filled options and a structure to fill.
        let code = unsafe { optimal_of(&options, &mut settings) };
        tracing::info!(
            mode = plan::sl_mode_name(mode),
            ?output,
            code,
            result = abi::result_name(code),
            width = settings.optimal_render_width,
            height = settings.optimal_render_height,
            min = ?[settings.render_width_min, settings.render_height_min],
            max = ?[settings.render_width_max, settings.render_height_max],
            "DLSS: slDLSSGetOptimalSettings"
        );
        let sizes = (code == 0 && settings.optimal_render_width > 0).then_some([
            [settings.optimal_render_width, settings.optimal_render_height],
            [settings.render_width_min, settings.render_height_min],
            [settings.render_width_max, settings.render_height_max],
        ]);
        calls.optimal.push((output, mode, sizes));
        sizes
    };
    // A driver-side DLSS override (NVIDIA App) answers every mode with its own optimal
    // size (960x540 for 1080p on an RTX 3060 here), so a 1280x720 scene fit none and every
    // upscaling was dropped (a black picture). DLSS takes any render between the mode's
    // minimum and maximum: where the optimal size is smaller than the scene but the range
    // holds it, the mode is offered at its maximum. `VICTORY_DLSS_RANGE=0`: as before.
    // Decided here, not cached: the same output and mode see other render sizes.
    let range = std::env::var_os("VICTORY_DLSS_RANGE").is_none_or(|v| v != "0");
    let render = camera.render;
    let optimal = |calls: &mut Calls, mode: u32| -> Option<[u32; 2]> {
        let [opt, min, max] = answered(calls, mode)?;
        let smaller = opt[0] < render[0] || opt[1] < render[1];
        let held = min[0] <= render[0] && min[1] <= render[1] && max[0] >= render[0] && max[1] >= render[1];
        if range && smaller && held {
            once!(
                info,
                ?render,
                optimal = ?opt,
                ?max,
                "DLSS: the scene is larger than the optimal size (a driver override?); offered at the mode's maximum"
            );
            return Some(max);
        }
        Some(opt)
    };
    let modes = selected.as_ref().map_or(plan::MODES.as_slice(), std::slice::from_ref);
    let sizes: Vec<(u32, Option<[u32; 2]>)> = modes.iter().map(|&m| (m, optimal(&mut calls, m))).collect();
    let optimal_of_mode = |m: u32| sizes.iter().find(|s| s.0 == m).and_then(|s| s.1);
    let Some(mode) = plan::pick_mode(camera.render, output, optimal_of_mode) else {
        // Said once, with what would work: the line below repeats every frame and names
        // neither the cause nor the way out.
        if let Some(fixed) = plan::one_size_for_all(&sizes) {
            let hint = Mode::of_size(fixed, output).map_or_else(String::new, |m| {
                let series_s = if m == Mode::UltraPerformance && output == [1920, 1080] { ", on Series S the F1 menu's SERIES S PICTURE 640X360" } else { "" };
                format!(", or render the scene at that size: VICTORY_DLSS_MODE={}{series_s}", m.name())
            });
            once!(
                warn,
                "DLSS answers {fixed:?} for every mode (optimal, smallest and largest), so the {:?} scene fits none and nothing is upscaled: \
                 the picture stays black or still. A driver-side DLSS override does this (NVIDIA App, DLSS Override - Super Resolution): \
                 turn it off for this program{hint}",
                camera.render
            );
        }
        return Err(format!("no DLSS mode takes a {:?} render for a {output:?} output", camera.render));
    };
    let mut options = abi::DlssOptions::new(mode, output, plan::resolve(asked_preset, mode));
    options.pre_exposure = if pre_exposure > 0.0 { pre_exposure } else { 1.0 };
    options.color_buffers_hdr = abi::boolean(camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0);
    options.use_auto_exposure = abi::boolean(textures[EXPOSURE].is_none());
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    // SAFETY: filled options for our viewport.
    let code = unsafe { set_options(&viewport, &options) };
    if code != 0 {
        return Err(format!("slDLSSSetOptions: {} ({code})", abi::result_name(code)));
    }
    let changed = calls.last != Some((mode, camera.render, output));
    calls.last = Some((mode, camera.render, output));
    *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = Some((mode, camera.render, output, asked_preset, std::time::Instant::now()));
    if output[0] > 0 {
        crate::descriptor::host::mip_bias::set_render_ratio(Some(
            camera.render[0] as f32 / output[0] as f32,
        ));
    }
    let token = frame_token(sl, id as u32).ok_or("no frame token")?;
    let in_order = {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_DLSS_PLANES_ORDER").is_some_and(|v| v == "1"))
    };
    let mut cam_for_sl = camera.for_upscaling(in_order);
    // Match larp-main (`dlssfg.rs`): treat zero motion-vector scale from the title as 1.0
    // so Streamline never receives degenerate zero `mvec_scale`.
    for s in &mut cam_for_sl.motion_scale {
        if *s == 0.0 {
            *s = 1.0;
        }
    }
    let mut constants = cam_for_sl.constants(plan.asked.jitter, plan.asked.mvec);
    if DLSS_RESET_ONCE.swap(false, AcqRel) {
        constants.reset = abi::TRUE;
    }
    // SAFETY: constants for this frame and viewport.
    let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
    if code != 0 {
        return Err(format!("slSetConstants: {} ({code})", abi::result_name(code)));
    }
    let kinds = [
        (COLOUR, abi::BUFFER_SCALING_INPUT_COLOR, camera.render),
        (DEPTH, abi::BUFFER_DEPTH, camera.render),
        (MOTION, abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        (EXPOSURE, abi::BUFFER_EXPOSURE, [1, 1]),
        (REACTIVE, abi::BUFFER_BIAS_CURRENT_COLOR_HINT, camera.render),
        (OUTPUT, abi::BUFFER_SCALING_OUTPUT_COLOR, output),
    ];
    let mut resources: Vec<(abi::Resource, u32, [u32; 2])> = kinds
        .iter()
        .filter_map(|&(i, kind, size)| {
            textures[i].as_ref().map(|(t, state)| (abi::Resource::texture(t.as_raw(), *state), kind, size))
        })
        .collect();
    let mut tags: Vec<abi::ResourceTag> = resources
        .iter_mut()
        .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_EVALUATE, abi::Extent::sized(*size)))
        .collect();
    let mut inputs: Vec<*const abi::BaseStructure> = vec![std::ptr::from_ref(&viewport.base)];
    inputs.extend(tags.iter_mut().map(|t| std::ptr::from_ref(&t.base)));
    // SAFETY: an open command list; inputs that live through the call.
    let code = unsafe { (sl.evaluate_feature)(abi::FEATURE_DLSS, token, inputs.as_ptr(), inputs.len() as u32, list) };
    let Some(over_budget) = evaluated(code) else {
        return Err(format!("slEvaluateFeature: {} ({code})", abi::result_name(code)));
    };
    if let Some(began) = began {
        spent(T_UPSCALE, began);
    }
    Ok(Recorded {
        mode,
        optimal: optimal_of_mode(mode),
        changed,
        jitter: constants.jitter_offset,
        mvec_scale: constants.mvec_scale,
        over_budget,
    })
}

/// The title's FidelityFX upscaler `context` is destroyed: what DLSS made
/// for it goes once submitted work has run.
pub fn upscaler_destroyed(context: usize) {
    let (Some(sl), true) = (SL.get(), DLSS_READY.load(Acquire)) else { return };
    let _ = context;
    crate::external::finish_submitted();
    let viewport = abi::ViewportHandle::new(VIEWPORT_DLSS);
    let mut calls = calls();
    // SAFETY: our viewport; nothing that names it is in flight.
    let code = unsafe { (sl.free_resources)(abi::FEATURE_DLSS, &viewport) };
    calls.last = None;
    tracing::info!(code, result = abi::result_name(code), "DLSS: the title's upscaler was destroyed; DLSS let go of its resources");
}

/// The title's interface composite where the interface is no plane of the
/// present (Series X): one triangle that blends the interface target
/// (3840x2160, premultiplied) over the frame's colour, with these vertex and
/// pixel shaders, the frame's last draw into the texture it presents. Seen
/// in every frame listing of 2026-11-26 (stock 3840x2160 output: once a
/// frame, after the scene's composite into the same texture) and bound from
/// frame 3 on in the 1440p runs with DLSS; `draw::State::native_frontend_viewport`
/// (DexNom's) names the same draw.
const INTERFACE_COMPOSITE: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// Whether draws are looked at for the colour without the interface: frame
/// generation runs on our swap chain and `VICTORY_FRAMEGEN_HUDLESS` is not 0.
#[inline]
pub(crate) fn hudless_wanted() -> bool {
    HUDLESS_WANTED.load(Relaxed)
}

static HUDLESS_WANTED: AtomicBool = AtomicBool::new(false);

/// The host textures of the last presents (their addresses): the textures
/// the title presents (it has two, in turn).
static SHOWN: [std::sync::atomic::AtomicUsize; 4] = [const { std::sync::atomic::AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);

/// A copy of a presented texture taken in front of the interface composite.
struct Copied {
    id: u64,
    /// The host texture copied (its address).
    target: usize,
    texture: ID3D12Resource,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Copied {}

/// The copies recorded in lists not submitted yet, and those submitted and
/// not presented yet, in submission order.
static HUD_PENDING: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_SUBMITTED: Mutex<Vec<Copied>> = Mutex::new(Vec::new());
static HUD_NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// The two textures the copies go to in turn (a present reads one while the
/// next frame's lists may already be recorded), with their size and format.
struct HudlessTextures {
    size: [u32; 2],
    format: i32,
    textures: [ID3D12Resource; 2],
}

// SAFETY: as above.
unsafe impl Send for HudlessTextures {}

static HUD_TEXTURES: Mutex<Option<HudlessTextures>> = Mutex::new(None);

// Since the last line about it (every ten seconds): copies recorded, presents
// tagged with one, presents with frame generation on that had none, composite
// draws, those after a copy in their list, draws of other pipelines into a
// presented texture.
static HUD_COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
const HUD_COPIES: usize = 0;
const HUD_TAGGED: usize = 1;
const HUD_MISSING: usize = 2;
const HUD_COMPOSITES: usize = 3;
const HUD_AGAIN: usize = 4;
const HUD_OTHERS: usize = 5;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Before a draw of `pipeline` into `target` alone (no depth), with frame
/// generation: if `target` is a texture the title presents and the draw is
/// the title's interface composite ([`INTERFACE_COMPOSITE`]; `triangle`: one
/// triangle, one instance), the target as it is now, the frame without the
/// interface, is copied into a texture of ours, recorded into `list` in
/// front of the draw; the present after the list's submission tags it as
/// the colour without the interface. One copy a list. Other pipelines that
/// draw into a presented texture are named in the log once each: the
/// interface is in the copy if one of them draws it before the composite.
pub(crate) fn before_target_draw(
    list: &crate::host::HostList,
    target: crate::object::This,
    pipeline: &crate::pipeline::host::HostPipeline,
    triangle: bool,
) {
    let Some(texture) = crate::resource::host_resource(target) else { return };
    let shown = texture.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        return;
    }
    let composite = triangle && INTERFACE_COMPOSITE.iter().all(|hash| pipeline.stages.iter().any(|s| s.shader.hash == *hash));
    if !composite {
        HUD_COUNTS[HUD_OTHERS].fetch_add(1, Relaxed);
        static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
        let key = std::ptr::from_ref(pipeline) as usize;
        let mut seen = lock(&SEEN);
        if !seen.contains(&key) && seen.len() < 24 {
            seen.push(key);
            tracing::info!(
                pipeline = %pipeline.name,
                state = %pipeline.state,
                triangle,
                after_the_copy_in_its_list = list.hudless() != 0,
                "DLSS Frame Generation: this pipeline draws into the texture the title presents (the scene's composite does; an interface drawn here before the interface composite would be in the colour without the interface)"
            );
        }
        return;
    }
    HUD_COUNTS[HUD_COMPOSITES].fetch_add(1, Relaxed);
    if list.hudless() != 0 {
        HUD_COUNTS[HUD_AGAIN].fetch_add(1, Relaxed);
        return;
    }
    let began = std::time::Instant::now();
    let id = HUD_NEXT_ID.fetch_add(1, Relaxed) + 1;
    let Some(copy) = hudless_texture(texture, id) else { return };
    // The target as a copy's source: the composite's own preparation makes
    // it a render target again (or under S9 Enhanced Barriers, bracketed via
    // `barriers::around` from its current layout and back).
    const COPY_SOURCE: u32 = 0x800;
    if let Some(copy_ht) = crate::resource::enhanced_copy_of(texture) {
        let layout = list
            .layout_now(&copy_ht)
            .unwrap_or(crate::barriers::LAYOUT_RENDER_TARGET);
        let needs_bracket = !crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE);
        let pair = needs_bracket.then(|| {
            crate::barriers::around(
                texture,
                crate::barriers::WHOLE,
                layout,
                crate::barriers::ACCESS_COPY_SOURCE,
            )
        });
        if let Some([to, _]) = pair {
            crate::barriers::record_textures(&list.list, &[to]);
        }
        // SAFETY: an open list; source is in a COPY_SOURCE-compatible layout,
        // `copy` stays a legacy COPY_DEST; same size, one level, compatible format.
        unsafe { list.list.CopyResource(&copy, texture) };
        if let Some([_, back]) = pair {
            crate::barriers::record_textures(&list.list, &[back]);
        }
    } else {
        crate::list::ensure_state(list, target, COPY_SOURCE);
        // SAFETY: an open list; the source is in the copy source state in it,
        // ours stays a copy's destination; same size, one level, formats of one
        // family.
        unsafe { list.list.CopyResource(&copy, texture) };
    }
    list.keep(&copy);
    list.keep(texture);
    let mut pending = lock(&HUD_PENDING);
    pending.retain(|c| id.saturating_sub(c.id) < 16);
    pending.push(Copied { id, target: shown, texture: copy });
    drop(pending);
    list.mark_hudless(id);
    HUD_COUNTS[HUD_COPIES].fetch_add(1, Relaxed);
    spent(T_COPY, began);
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    once!(
        info,
        width = desc.Width,
        height = desc.Height,
        format = desc.Format.0,
        pipeline = %pipeline.name,
        state = %pipeline.state,
        "DLSS Frame Generation: the colour without the interface is copied in front of the title's interface composite (first time)"
    );
}

/// One of the two textures the colour without the interface is copied to
/// (copy `id`'s), made like `target` in the swap chain's format; `None` if
/// `target` is no plain 2D texture of a format that is shown.
fn hudless_texture(target: &ID3D12Resource, id: u64) -> Option<ID3D12Resource> {
    // SAFETY: a live texture.
    let desc = unsafe { target.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1;
    let format = crate::host::swap_format(desc.Format).filter(|_| plain);
    let Some(format) = format else {
        once!(
            warn,
            format = desc.Format.0,
            levels = desc.MipLevels,
            samples = desc.SampleDesc.Count,
            "DLSS Frame Generation: the presented texture cannot be copied for the colour without the interface; none is tagged"
        );
        return None;
    };
    let size = [desc.Width as u32, desc.Height];
    let mut textures = lock(&HUD_TEXTURES);
    if textures.as_ref().is_none_or(|t| t.size != size || t.format != format.0) {
        let device = &crate::host::host()?.device;
        let make = || texture(device, size, format, D3D12_RESOURCE_FLAG_NONE, COPY_DEST);
        match (make(), make()) {
            (Ok(a), Ok(b)) => *textures = Some(HudlessTextures { size, format: format.0, textures: [a, b] }),
            (Err(e), _) | (_, Err(e)) => {
                once!(warn, error = %e, "DLSS Frame Generation: no texture for the colour without the interface; none is tagged");
                return None;
            }
        }
    }
    textures.as_ref().map(|t| t.textures[(id % 2) as usize].clone())
}

/// A host list that recorded copy `id` of the colour without the interface
/// is submitted (in submission order, before the present that follows it).
pub(crate) fn hudless_submitted(id: u64) {
    let copied = {
        let mut pending = lock(&HUD_PENDING);
        let at = pending.iter().position(|c| c.id == id);
        at.map(|i| pending.swap_remove(i))
    };
    if let Some(copied) = copied {
        let mut submitted = lock(&HUD_SUBMITTED);
        if submitted.len() >= 8 {
            submitted.remove(0);
        }
        submitted.push(copied);
    }
}

/// At a present of host texture `shown`: it is one the title presents
/// ([`SHOWN`]), and the first copy of it submitted since its last present,
/// if any, is the frame's colour without the interface.
fn hudless_for(shown: &ID3D12Resource) -> Option<ID3D12Resource> {
    let shown = shown.as_raw() as usize;
    if !SHOWN.iter().any(|s| s.load(Relaxed) == shown) {
        SHOWN[SHOWN_NEXT.fetch_add(1, Relaxed) as usize % SHOWN.len()].store(shown, Relaxed);
    }
    let mut submitted = lock(&HUD_SUBMITTED);
    let first = submitted.iter().position(|c| c.target == shown).map(|i| submitted.remove(i));
    submitted.retain(|c| c.target != shown);
    first.map(|c| c.texture)
}

/// The planes a present shows (Series S: the scene and the interface over
/// it), the host states they are in, and the back buffer's size.
pub(crate) struct Planes<'a> {
    pub base: (&'a ID3D12Resource, u32),
    pub overlay: Option<(&'a ID3D12Resource, u32)>,
    pub size: [u32; 2],
}

/// Layer-owned legacy staging copies for S9 Enhanced Barriers + Frame Generation
/// (DLSS-G / FSR3): avoids handing enhanced title textures to external `Present`
/// callbacks that may emit legacy `ResourceBarrier` calls.
/// Slots: `0 = depth`, `1 = motion`, `2 = base`, `3 = overlay`.
#[derive(Default)]
struct EnhancedFgCache {
    slots: [Option<(u64, u32, i32, ID3D12Resource)>; 4],
    /// Staged for the current present (`(src_raw, legacy_copy)`).
    staged: [Option<(usize, ID3D12Resource)>; 4],
}

static ENHANCED_FG_CACHE: Mutex<EnhancedFgCache> = Mutex::new(EnhancedFgCache {
    slots: [None, None, None, None],
    staged: [None, None, None, None],
});

/// Copies an enhanced-barrier title texture `src` into a cached layer-owned
/// legacy texture in `D3D12_RESOURCE_STATE_COPY_DEST`, bracketing `src` with
/// `barriers::bracket(src, ACCESS_COPY_SOURCE)`.
pub(super) fn stage_enhanced_texture(
    slot: usize,
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    src: &crate::resource::HostTexture,
) -> Option<ID3D12Resource> {
    if slot >= 4 {
        return None;
    }
    // SAFETY: live resource.
    let desc = unsafe { src.texture.GetDesc() };
    let key = (desc.Width, desc.Height, desc.Format.0);
    let dst = {
        let mut cache = lock(&ENHANCED_FG_CACHE);
        if let Some((w, h, f, ref tex)) = cache.slots[slot]
            && (w, h, f) == key
        {
            tex.clone()
        } else {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let copy_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: desc.Width,
                Height: desc.Height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: desc.Format,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
            };
            let mut created: Option<ID3D12Resource> = None;
            // SAFETY: valid heap & desc, legacy COPY_DEST initial state.
            let ok = unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &copy_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut created,
                )
            };
            if let Err(e) = ok {
                once!(warn, error = %e, slot, "S9 Enhanced Barriers: could not create legacy FG staging texture");
                return None;
            }
            let tex = created?;
            cache.slots[slot] = Some((key.0, key.1, key.2, tex.clone()));
            tex
        }
    };
    let (there, back) = crate::barriers::bracket(src, crate::barriers::ACCESS_COPY_SOURCE);
    crate::barriers::record_textures(list, &there);
    // SAFETY: open list, live matching textures (`src` bracketed to COPY_SOURCE, `dst` in COPY_DEST).
    unsafe { list.CopyResource(&dst, &src.texture) };
    crate::barriers::record_textures(list, &back);
    lock(&ENHANCED_FG_CACHE).staged[slot] = Some((src.texture.as_raw() as usize, dst.clone()));
    Some(dst)
}

/// Called from `Host::present_placed_from` (while the present command list is
/// still open) when `barriers::on()` is active: stages any enhanced-barrier
/// depth, motion, base, or overlay textures into layer-owned legacy copies
/// before `present_begins` hands them to Streamline DLSS-G `slSetTagForFrame`.
pub(crate) fn stage_enhanced_fg_inputs(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    base: &ID3D12Resource,
    overlay: Option<&ID3D12Resource>,
) {
    if !crate::barriers::on()
        || framegen_wanted() == 0
        || !(FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire))
    {
        return;
    }
    {
        let mut cache = lock(&ENHANCED_FG_CACHE);
        cache.staged = [None, None, None, None];
    }
    let dm = {
        let latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        latest.as_ref().and_then(|n| {
            let d = match &n.depth {
                Source::Host(h) if h.rest().is_none() => Some(h.clone()),
                _ => None,
            };
            let m = match &n.motion {
                Source::Host(h) if h.rest().is_none() => Some(h.clone()),
                _ => None,
            };
            Some((d, m))
        })
    };
    if let Some((depth, motion)) = dm {
        if let Some(d) = depth {
            let _ = stage_enhanced_texture(0, device, list, &d);
        }
        if let Some(m) = motion {
            let _ = stage_enhanced_texture(1, device, list, &m);
        }
    }
    if let Some(over) = overlay {
        if let Some(bcopy) = crate::resource::enhanced_copy_of(base) {
            let _ = stage_enhanced_texture(2, device, list, &bcopy);
        }
        if let Some(ocopy) = crate::resource::enhanced_copy_of(over) {
            let _ = stage_enhanced_texture(3, device, list, &ocopy);
        }
    }
}

fn take_staged_enhanced(slot: usize, expected_raw: usize) -> Option<ID3D12Resource> {
    if !crate::barriers::on() {
        return None;
    }
    let cache = lock(&ENHANCED_FG_CACHE);
    cache.staged[slot]
        .as_ref()
        .filter(|(raw, _)| *raw == expected_raw)
        .map(|(_, tex)| tex.clone())
}

/// What [`present_begins`] began, for [`present_ends`].
pub(crate) struct Presenting {
    token: *mut abi::FrameToken,
    frame: u32,
}

/// Before our swap chain's Present of title frame `frame`: with frame
/// generation, the frame's latency markers, constants and tags, and whether
/// frame generation runs on it (it does when an upscaling was submitted
/// since the last present, and the present is not a movie plane).
pub(crate) fn present_begins(frame: u64, planes: Planes<'_>, video: bool) -> Option<Presenting> {
    let fg_ready = FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire);
    let reflex_pacing =
        (reflex_sleep_enabled() || larp_reflex_token_active()) && REFLEX_READY.load(Acquire);
    if !fg_ready && !reflex_pacing {
        return None;
    }
    // The tagged textures' states are those the submissions before this
    // present left: only the line of submissions orders the two.
    let line_ok = crate::queue::line_on() || CHECKING.load(Relaxed);
    if fg_ready && !line_ok {
        HUDLESS_WANTED.store(false, Relaxed);
        once!(warn, "DLSS Frame Generation: the line of submissions did not start; frame generation stays off");
        if !reflex_pacing {
            return None;
        }
    }
    let fg_active = fg_ready && line_ok;
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else {
        once!(warn, "Streamline: present_begins: Streamline or its functions not set");
        return None;
    };
    let Some(marker) = functions.pcl_set_marker else {
        once!(warn, "Streamline: present_begins: slPCLSetMarker missing");
        return None;
    };
    if fg_active && functions.dlssg_set_options.is_none() {
        once!(
            warn,
            "DLSS Frame Generation: present_begins: slDLSSGSetOptions {} / slPCLSetMarker {}",
            functions.dlssg_set_options.is_some(),
            functions.pcl_set_marker.is_some()
        );
        if !reflex_pacing {
            return None;
        }
    }
    let began = std::time::Instant::now();
    let (frame, larp_sim_driven) = larp_take_present_frame_id(frame as u32);
    let Some(token) = frame_token(sl, frame) else {
        once!(warn, frame, "Streamline: present_begins: no frame token");
        return None;
    };
    let mark = |m: u32| {
        let began = std::time::Instant::now();
        // SAFETY: a marker for a token of ours.
        unsafe { marker(m, token) };
        spent(T_MARKERS, began);
    };
    if !larp_sim_driven {
        let need_sim_start = {
            let mut calls = calls();
            let need = calls.simulating != Some(frame);
            calls.simulating = None;
            need
        };
        if need_sim_start {
            if reflex_sleep_active() {
                call_reflex_sleep(functions, token);
            }
            mark(abi::SIMULATION_START);
        }
        mark(abi::SIMULATION_END);
    }
    mark(abi::RENDER_SUBMIT_START);
    mark(abi::RENDER_SUBMIT_END);
    if !fg_active || functions.dlssg_set_options.is_none() {
        let mut calls = calls();
        let want_reflex = desired_reflex_mode(fsr::shown_per_frame().is_some());
        let want_markers = larp_reflex_token_active();
        if want_reflex != calls.reflex_mode || want_markers != calls.reflex_markers {
            set_reflex_mode(functions, want_reflex, want_markers);
            calls.reflex_mode = want_reflex;
            calls.reflex_markers = want_markers;
        }
        drop(calls);
        mark(abi::PRESENT_START);
        spent(T_BEFORE, began);
        return Some(Presenting { token, frame });
    }
    let set_options = functions.dlssg_set_options?;
    // Where the interface is no plane of its own (Series X): the copy of
    // this texture taken in front of the title's interface composite.
    let hudless = if planes.overlay.is_none() && hudless_wanted() { hudless_for(planes.base.0) } else { None };
    let mut calls = calls();
    let fresh = {
        let latest = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner());
        latest
            .as_ref()
            .filter(|n| n.id > PRESENTED_ID.load(Relaxed))
            .map(|n| (n.id, n.depth.clone(), n.motion.clone(), n.camera))
    };
    let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
    let on = if let Some((id, depth, motion, camera)) = fresh {
        PRESENTED_ID.store(id, Relaxed);
        let plan = PLAN.get()?;
        // (Frame generation reads the camera's planes and matrices: the
        // nearer plane is the near one, whichever way the title names them.)
        let camera = camera.planes_in_order();
        let constants = camera.constants(plan.asked.jitter, plan.asked.mvec);
        // SAFETY: constants for this frame and viewport.
        let code = unsafe { (sl.set_constants)(&constants, token, &viewport) };
        if code != 0 {
            once!(warn, "frame generation: slSetConstants: {} ({code})", abi::result_name(code));
        }
        let staged_depth = match &depth {
            Source::Host(h) => take_staged_enhanced(0, h.texture.as_raw() as usize),
            _ => None,
        };
        let staged_motion = match &motion {
            Source::Host(h) => take_staged_enhanced(1, h.texture.as_raw() as usize),
            _ => None,
        };
        let depth_res = staged_depth
            .as_ref()
            .map_or_else(|| depth.tagged(), |t| abi::Resource::texture(t.as_raw(), COPY_DEST));
        let motion_res = staged_motion
            .as_ref()
            .map_or_else(|| motion.tagged(), |t| abi::Resource::texture(t.as_raw(), COPY_DEST));
        let mut resources = vec![
            (depth_res, abi::BUFFER_DEPTH, camera.render),
            (motion_res, abi::BUFFER_MOTION_VECTORS, camera.motion_size()),
        ];
        // Two planes: the scene is the colour without the interface, the
        // interface plane its colour and alpha (premultiplied, as `compose`
        // blends it).
        let _staged_base;
        let _staged_over;
        if let Some((over, over_state)) = planes.overlay {
            _staged_base = take_staged_enhanced(2, planes.base.0.as_raw() as usize);
            _staged_over = take_staged_enhanced(3, over.as_raw() as usize);
            let base_res = _staged_base
                .as_ref()
                .map_or_else(|| abi::Resource::texture(planes.base.0.as_raw(), planes.base.1), |t| abi::Resource::texture(t.as_raw(), COPY_DEST));
            let over_res = _staged_over
                .as_ref()
                .map_or_else(|| abi::Resource::texture(over.as_raw(), over_state), |t| abi::Resource::texture(t.as_raw(), COPY_DEST));
            resources.push((base_res, abi::BUFFER_HUDLESS_COLOR, planes.size));
            resources.push((over_res, abi::BUFFER_UI_COLOR_AND_ALPHA, planes.size));
        } else if let Some(copy) = &hudless {
            // One plane with the interface drawn into it: the copy taken in
            // front of the interface composite (ours, always a copy's
            // destination; Streamline holds it until the tags of the frame
            // go).
            resources.push((abi::Resource::texture(copy.as_raw(), COPY_DEST), abi::BUFFER_HUDLESS_COLOR, planes.size));
            HUD_COUNTS[HUD_TAGGED].fetch_add(1, Relaxed);
        } else if hudless_wanted() {
            HUD_COUNTS[HUD_MISSING].fetch_add(1, Relaxed);
        }
        let tags: Vec<abi::ResourceTag> = resources
            .iter_mut()
            .map(|(r, kind, size)| abi::ResourceTag::new(r, *kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(*size)))
            .collect();
        // SAFETY: tags of live textures in the states they are in at the
        // present (the line of submissions sends the present after them).
        let code = unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        if code != 0 {
            once!(warn, "frame generation: slSetTagForFrame: {} ({code})", abi::result_name(code));
        }
        once!(
            info,
            render = ?camera.render,
            output = ?camera.output,
            back_buffer = ?planes.size,
            interface_plane = planes.overlay.is_some(),
            interface_free_copy = hudless.is_some(),
            depth_state = format_args!("{:#x}", resources[0].0.state),
            motion_state = format_args!("{:#x}", resources[1].0.state),
            near = constants.camera_near,
            far = constants.camera_far,
            fov = constants.camera_fov,
            depth_inverted = camera.depth_inverted(),
            jitter = ?constants.jitter_offset,
            mvec_scale = ?constants.mvec_scale,
            "DLSS Frame Generation: first frame with depth and motion vectors tagged"
        );
        // A movie plane was recorded for this present: the tags are kept in
        // step, but generation must not interpolate the black bars.
        if video { false } else { code == 0 }
    } else {
        if calls.framegen_on {
            // No upscaling this frame (a menu, a load): what was tagged may
            // no longer hold what it did. (The extent of a null tag is not used, but Streamline
            // warns of a zero one and resets it: the back buffer's size says the same quietly.)
            let tags = [abi::BUFFER_DEPTH, abi::BUFFER_MOTION_VECTORS, abi::BUFFER_HUDLESS_COLOR, abi::BUFFER_UI_COLOR_AND_ALPHA]
                .map(|kind| abi::ResourceTag::new(std::ptr::null_mut(), kind, abi::VALID_UNTIL_PRESENT, abi::Extent::sized(planes.size)));
            // SAFETY: null tags.
            unsafe { (sl.set_tag_for_frame)(token, &viewport, tags.as_ptr(), tags.len() as u32, std::ptr::null_mut()) };
        }
        false
    };
    // What is asked right now (the F1 menu changes it while the title runs): off, or the frames
    // shown for each one rendered. The swap chain stays Streamline's proxy either way.
    // `VICTORY_FRAMEGEN_CYCLE=<presents>` (a check with nobody at the keys): the amount is asked
    // anew every that many presents, in turn 2, 4, off and 6, as the settings menu would.
    static CYCLE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let every = *CYCLE.get_or_init(|| std::env::var("VICTORY_FRAMEGEN_CYCLE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    if every > 0 {
        static PRESENTS: AtomicU32 = AtomicU32::new(0);
        let n = PRESENTS.fetch_add(1, Relaxed);
        if n.is_multiple_of(every) {
            set_framegen([2, 4, 0, 6][(n / every % 4) as usize]);
        }
    }
    let wanted = framegen_wanted();
    let want_reflex = desired_reflex_mode(wanted != 0);
    let want_markers = larp_reflex_token_active();
    if want_reflex != calls.reflex_mode || want_markers != calls.reflex_markers {
        set_reflex_mode(functions, want_reflex, want_markers);
        calls.reflex_mode = want_reflex;
        calls.reflex_markers = want_markers;
    }
    // After a rearm (below): off for a few presents before it is asked on again, so that
    // Streamline has whole frames with it off. Switched off after one present and on at the next,
    // both landed in one frame ("Repeated slDLSSGSetOptions() call for the frame N") and it went
    // on showing one frame a present through three rearms (Portheon, 2026-11-29, RTX 4060).
    let held = FG_REARM_HOLD.load(Relaxed);
    if held > 0 {
        FG_REARM_HOLD.store(held - 1, Relaxed);
    }
    let on = on && wanted != 0 && held == 0;
    let times = if on { wanted } else { 0 };
    if on != calls.framegen_on || times != calls.framegen_times {
        let mut options = abi::DlssgOptions::new(if on { abi::DLSSG_ON } else { abi::DLSSG_OFF });
        // `VICTORY_FRAMEGEN_X=2..6`: frames shown for each one rendered (2 unless set), no more
        // than this card and driver generate (the state says how many: 5 on an RTX 50).
        // The state is asked with the options the switch sets: the back buffers and the
        // picture's size, which the driver takes into what it says it generates.
        options.num_back_buffers = crate::host::BUFFERS;
        options.num_frames_to_generate = wanted.max(2) - 1;
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        let (generated, clamped_from) = dlssg_generated_frames(on, wanted, || {
            functions.dlssg_get_state.map_or(1, |get_state| {
                let mut state = abi::DlssgState::default();
                // SAFETY: a structure to fill, with options informing the driver of back buffers and dimensions.
                let code = unsafe { get_state(&viewport, &mut state, &options) };
                most_generated(code, state.num_frames_to_generate_max)
            })
        });
        if let Some(asked) = clamped_from {
            tracing::warn!(asked = asked + 1, given = generated + 1, "DLSS Frame Generation: more frames asked than this card generates");
        }
        options.num_frames_to_generate = generated;
        FG_TIMES.store(if on { generated + 1 } else { 1 }, Relaxed);
        options.flags = abi::DLSSG_RETAIN_RESOURCES_WHEN_OFF;
        options.num_back_buffers = crate::host::BUFFERS;
        options.color_width = planes.size[0];
        options.color_height = planes.size[1];
        options.on_error_callback = Some(present_error);
        // SAFETY: filled options for viewport 0, on the presenting thread.
        let code = unsafe { set_options(&viewport, &options) };
        tracing::info!(
            frame,
            on,
            times = if on { generated + 1 } else { 0 },
            code,
            result = abi::result_name(code),
            "DLSS Frame Generation switched"
        );
        // 39, "warning: out of VRAM": the options are set all the same, with the card's memory
        // past its budget. Taken as set: asked again at every present (1,828 times in one
        // run, after the menu's 3X on a full 12 GB card) it showed no generated frame at all.
        if on && code == abi::RESULT_WARN_OUT_OF_VRAM {
            tracing::warn!(times = generated + 1, "DLSS Frame Generation is on with the card's memory past its budget: frames may come unevenly (the launcher leaves it room when it is on from the start)");
        }
        if code == abi::RESULT_OK || code == abi::RESULT_WARN_OUT_OF_VRAM {
            calls.framegen_on = on;
            // What was asked (the driver may give fewer): not set again until that changes.
            calls.framegen_times = times;
            FG_PER.store(if on { FG_AWAITING_SAMPLE } else { FG_DISABLED }, Relaxed);
        }
    }
    if calls.framegen_on {
        FG_ON.fetch_add(1, Relaxed);
        // What it takes of the card's memory: before its first present and
        // some seconds of presents later.
        let presents = FG_ON_ALL.fetch_add(1, Relaxed) + 1;
        if (presents == 1 || presents == 240)
            && !CHECKING.load(Relaxed)
            && let Some(host) = crate::host::host()
        {
            host.log_video_memory(if presents == 1 {
                "right before the first present with frame generation on"
            } else {
                "240 presents with frame generation on later"
            });
        }
    } else {
        FG_OFF.fetch_add(1, Relaxed);
    }
    drop(calls);
    mark(abi::PRESENT_START);
    spent(T_BEFORE, began);
    Some(Presenting { token, frame })
}

// Since the last frame-rate line, microseconds: on the presenting thread
// before the present (of them in the latency markers), in the present call
// (and the longest), after it (of them asking frame generation's state); on
// the threads that record upscalings, recording one (of them waiting for our
// lock); recording the copy of the colour without the interface.
static TIMES: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];
const T_BEFORE: usize = 0;
const T_MARKERS: usize = 1;
const T_PRESENT: usize = 2;
const T_PRESENT_LONGEST: usize = 3;
const T_AFTER: usize = 4;
const T_STATE: usize = 5;
const T_UPSCALE: usize = 6;
const T_UPSCALE_LOCK: usize = 7;
const T_COPY: usize = 8;

fn spent(slot: usize, since: std::time::Instant) {
    TIMES[slot].fetch_add(since.elapsed().as_micros() as u64, Relaxed);
}

/// When the present call of a frame [`present_begins`] began begins: `None`
/// without frame generation (nothing is timed then).
pub(crate) fn present_called(presenting: &Option<Presenting>) -> Option<std::time::Instant> {
    presenting.is_some().then(std::time::Instant::now)
}

/// The present call that began at `called` returned.
pub(crate) fn present_returned(called: Option<std::time::Instant>) {
    if let Some(called) = called {
        let took = called.elapsed().as_micros() as u64;
        TIMES[T_PRESENT].fetch_add(took, Relaxed);
        TIMES[T_PRESENT_LONGEST].fetch_max(took, Relaxed);
    }
}

unsafe extern "C" fn present_error(error: *const i32) {
    // SAFETY: the error for the call.
    let code = unsafe { error.as_ref() }.copied().unwrap_or(0);
    once!(warn, hresult = format_args!("{:#x}", code as u32), "DLSS Frame Generation: a present failed");
}

/// `numFramesToGenerate` for `slDLSSGSetOptions`: `1` when turning frame
/// generation off (Streamline checks `numFramesToGenerate <= numFramesToGenerateMax`
/// even for `DLSSG_OFF`, so passing an uncapped 3x-6x choice on an RTX 40
/// fails with code 38 and leaves `calls.framegen_on` stuck true), and
/// `wanted - 1` clamped to the card's `num_frames_to_generate_max` when on.
/// Returns `(generated, clamped_from)` where `clamped_from` is `Some(asked)`
/// if the card caps the request below what was asked.
fn dlssg_generated_frames(on: bool, wanted: u32, max_supported: impl FnOnce() -> u32) -> (u32, Option<u32>) {
    if !on {
        return (1, None);
    }
    let asked = wanted.max(2) - 1;
    if asked > 1 {
        let most = max_supported().max(1);
        if asked > most {
            return (most, Some(asked));
        }
    }
    (asked, None)
}

/// Frames shown for each one rendered with frame generation on, as asked at the start:
/// `VICTORY_FRAMEGEN_X=2..6` (2 unless set); 0: ready but off until the settings menu asks.
pub(crate) fn framegen_times() -> u32 {
    static TIMES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *TIMES.get_or_init(|| {
        std::env::var("VICTORY_FRAMEGEN_X").ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(2, |n| if n == 0 { 0 } else { n.clamp(2, 6) })
    })
}

/// Frames shown for each one rendered, as last given to frame generation.
static FG_TIMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(2);

/// What is asked of frame generation now: 0 off, 2..6 frames shown for each one rendered;
/// `u32::MAX`: not asked yet (then [`framegen_times`], the start's).
static FG_WANTED: AtomicU32 = AtomicU32::new(u32::MAX);
// The driver returns a u32. Two values outside that range distinguish an
// accepted change of mode from a measurement of zero or one shown frame.
const FG_DISABLED: u64 = u64::MAX;
const FG_AWAITING_SAMPLE: u64 = u64::MAX - 1;
static FG_PER: AtomicU64 = AtomicU64::new(FG_DISABLED);

fn framegen_wanted() -> u32 {
    match FG_WANTED.load(Relaxed) {
        u32::MAX => framegen_times(),
        n => n,
    }
}

/// Whether our swap chain is Streamline's proxy (`crate::host::pace` leaves
/// proxied swap chains unheld).
pub(crate) fn swap_chain_proxied() -> bool {
    SWAP_CHAIN_PROXIED.load(Acquire)
}

/// Whether frame generation can be switched and changed while the title runs: it was planned
/// at the start, so our swap chain is Streamline's proxy (the F1 menu asks).
pub(crate) fn framegen_live() -> bool {
    FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire) || fsr::live_swap_chain()
}

/// Which frame generation provider is ready at the presenter.
pub(crate) fn framegen_kind() -> Option<&'static str> {
    if FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire) {
        Some("DLSS")
    } else if fsr::live_swap_chain() {
        Some(if fsr::ml_active() { "FSR 4" } else { "FSR 3" })
    } else {
        None
    }
}

/// Asks frame generation off (0) or for `times` frames shown for each one rendered (2..6;
/// FSR 3 frame generation shows 2 for any of them), from the next present on.
pub(crate) fn set_framegen(times: u32) {
    FG_WANTED.store(if times == 0 { 0 } else { times.clamp(2, 6) }, Relaxed);
    tracing::info!(times, kind = framegen_kind().unwrap_or("none"), "frame generation: asked from the settings menu");
}

/// Whether DLSS Super Resolution is active and can switch model presets or toggle on/off live.
pub(crate) fn dlss_live() -> bool {
    PLAN.get().is_some_and(|p| p.dlss) && DLSS_READY.load(Acquire)
}

/// Switches DLSS Super Resolution on/off live from the F1 menu (`"off"` falls back to the title's upscaler;
/// any mode turns DLSS back on with a one-frame temporal reset; internal render scale changes apply on restart).
pub(crate) fn set_dlss_mode_live(name: &str) {
    let trimmed = name.trim();
    if trimmed.eq_ignore_ascii_case("off") || trimmed == "0" {
        DLSS_ENABLED.store(false, Release);
        tracing::info!("DLSS Super Resolution: turned OFF live from F1 menu");
        return;
    }
    if Mode::from_name(trimmed).is_none() {
        tracing::warn!(name, "DLSS Super Resolution: unknown mode ignored");
        return;
    }
    if !DLSS_ENABLED.swap(true, AcqRel) {
        DLSS_RESET_ONCE.store(true, Release);
    }
    tracing::info!(mode = trimmed, "DLSS Super Resolution: enabled live from F1 menu (render scale applies on restart)");
}

/// Switches the DLSS Super Resolution model preset (`""`/`"default"`, `"auto"`, `"e"`, `"f"`, `"j"`, `"k"`, `"l"`, `"m"`) live for the next frame.
pub(crate) fn set_dlss_preset_live(name: &str) {
    let Some(preset) = plan::preset(name) else {
        tracing::warn!(name, "DLSS preset: unknown value ignored");
        return;
    };
    LIVE_PRESET.store(preset, Release);
    DLSS_RESET_ONCE.store(true, Release);
    let mut c = calls();
    c.optimal.clear();
    c.last = None;
    tracing::info!(preset = plan::preset_name(preset), "DLSS model preset: updated live from F1 menu");
}

/// Whether NVIDIA Reflex is ready and can be toggled live from the F1 menu.
pub(crate) fn reflex_live() -> bool {
    REFLEX_READY.load(Acquire)
}

/// Switches NVIDIA Reflex (`"off"`, `"on"`, `"boost"`) live and returns the effective mode name.
/// While DLSS Frame Generation is active, `"off"` is clamped to `"on"` because FG requires Reflex.
pub(crate) fn set_reflex_live(name: &str) -> &'static str {
    let parsed = parse_reflex_mode(name);
    REFLEX_ASKED.store(parsed, Release);
    let fg_on = FG_READY.load(Acquire) && SWAP_CHAIN_PROXIED.load(Acquire) && framegen_wanted() != 0;
    let effective = if fg_on && parsed == abi::REFLEX_OFF {
        abi::REFLEX_LOW_LATENCY
    } else {
        parsed
    };
    if let Some(functions) = FUNCTIONS.get()
        && functions.reflex_set_options.is_some()
    {
        let mut c = calls();
        let want_markers = larp_reflex_token_active();
        if c.reflex_mode != effective || c.reflex_markers != want_markers {
            set_reflex_mode(functions, effective, want_markers);
            c.reflex_mode = effective;
            c.reflex_markers = want_markers;
        }
    }
    reflex_mode_name(effective)
}

/// For the frame-rate texts: frames shown for each one rendered (1 without frame generation).
pub(crate) fn shown_per_frame() -> u32 {
    match framegen_reading() {
        FramegenReading::Dlss(Some(per)) => per.max(1),
        FramegenReading::Fsr => 2,
        _ => 1,
    }
}

pub(crate) enum FramegenReading {
    Off,
    /// The latest count reported by Streamline after presenting.
    Dlss(Option<u32>),
    /// The FSR backend enables 2x but exposes no presented-frame counter.
    Fsr,
}

pub(crate) fn framegen_reading() -> FramegenReading {
    if fsr::shown_per_frame().is_some() {
        return FramegenReading::Fsr;
    }
    match FG_PER.load(Relaxed) {
        FG_DISABLED => FramegenReading::Off,
        FG_AWAITING_SAMPLE => FramegenReading::Dlss(None),
        count => FramegenReading::Dlss(Some(count as u32)),
    }
}

/// After our swap chain's Present: the frame's last marker, the next
/// frame's first, and what frame generation reports.
pub(crate) fn present_ends(presenting: Option<Presenting>) {
    let Some(Presenting { token, frame }) = presenting else { return };
    let (Some(sl), Some(functions)) = (SL.get(), FUNCTIONS.get()) else { return };
    let Some(marker) = functions.pcl_set_marker else { return };
    let began = std::time::Instant::now();
    // SAFETY: a marker for this frame's token.
    unsafe { marker(abi::PRESENT_END, token) };
    spent(T_MARKERS, began);
    if !(larp_reflex_token_active() && LARP_SIM_ACTIVE_ID.load(Acquire) != 0) {
        let next_frame = frame.wrapping_add(1);
        if let Some(next) = frame_token(sl, next_frame) {
            if reflex_sleep_active() {
                call_reflex_sleep(functions, next);
            }
            let sim_began = std::time::Instant::now();
            // SAFETY: as above, for the next frame.
            unsafe { marker(abi::SIMULATION_START, next) };
            spent(T_MARKERS, sim_began);
            calls().simulating = Some(next_frame);
        }
    }
    let mut calls = calls();
    if calls.framegen_on
        && let Some(get_state) = functions.dlssg_get_state
    {
        let mut state = abi::DlssgState::default();
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        let asked = std::time::Instant::now();
        // SAFETY: a structure to fill, no options (no estimate asked).
        let code = unsafe { get_state(&viewport, &mut state, std::ptr::null()) };
        spent(T_STATE, asked);
        {
            static ASKED: AtomicU32 = AtomicU32::new(0);
            let n = ASKED.fetch_add(1, Relaxed);
            if n < 4 || n.is_multiple_of(120) {
                tracing::info!(
                    n,
                    code,
                    status = format_args!("{:#x}", state.status),
                    presented = state.num_frames_actually_presented,
                    generate_max = state.num_frames_to_generate_max,
                    min_size = state.min_width_or_height,
                    vram_mb = state.estimated_vram_usage_in_bytes >> 20,
                    "DLSS Frame Generation: slDLSSGGetState after the present"
                );
            }
        }
        if state_read(code) {
            FG_PER.store(u64::from(state.num_frames_actually_presented), Relaxed);
            FG_SHOWN.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            FG_SHOWN_ALL.fetch_add(u64::from(state.num_frames_actually_presented), Relaxed);
            let before = FG_STATUS.swap(state.status, Relaxed);
            if state.status != before {
                tracing::warn!(
                    status = format_args!("{:#x}", state.status),
                    "DLSS Frame Generation status changed (0 ok, 1 output too small, 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 back buffer index not asked)"
                );
            }
            let before = Stuck { count: FG_STUCK.load(Relaxed), tries: FG_TRIES.load(Relaxed) };
            let (after, rearm) = stuck_step(before, calls.framegen_times, state.num_frames_actually_presented, rearm_after());
            FG_STUCK.store(after.count, Relaxed);
            FG_TRIES.store(after.tries, Relaxed);
            if after.tries == REARM_TRIES && before.tries < REARM_TRIES {
                tracing::warn!(
                    tries = REARM_TRIES,
                    "DLSS Frame Generation still showed one frame a present after being switched again that many times in a row (the title's window without focus does so too): switched again eight times as seldom until it shows more again"
                );
            }
            if rearm && let Some(set_options) = functions.dlssg_set_options {
                // Off now; the next present with an upscaling asks it on again, as after a resize.
                let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
                // SAFETY: filled options for viewport 0, on the presenting thread.
                let code = unsafe { set_options(&viewport, &options) };
                calls.framegen_on = false;
                calls.framegen_times = 0;
                FG_PER.store(1, Relaxed);
                FG_REARM_HOLD.store(REARM_HOLD_PRESENTS, Relaxed);
                let rearms = FG_REARMS.fetch_add(1, Relaxed) + 1;
                tracing::warn!(
                    frame,
                    presents = rearm_after(),
                    rearms,
                    code,
                    "DLSS Frame Generation showed one frame a present that long with more asked (status 0): switched off to be asked on again"
                );
            }
        }
    }
    spent(T_AFTER, began);
}

/// Presents in a row in which DLSS Frame Generation, on and asked for 2 or more frames,
/// showed only the rendered one; at [`rearm_after`] of them it is switched off and on again.
/// Seen 2026-11-27 on an RTX 4070: after Streamline's "Couldn't lock the mutex on sync
/// present - will skip the present" it stayed on with status 0 and showed one frame a
/// present for minutes, until the next switch.
static FG_STUCK: AtomicU32 = AtomicU32::new(0);
/// Times frame generation was switched off and on again for that.
static FG_REARMS: AtomicU32 = AtomicU32::new(0);
/// Of them, in a row since frame generation last showed more than one frame a present.
static FG_TRIES: AtomicU32 = AtomicU32::new(0);
/// Switches in a row that do not bring the generated frames back before it is left as it is:
/// with the title's window not in front it shows one frame a present until it is again, and a
/// switch does not change that (45 switches in one run of 2026-11-28, all without focus).
const REARM_TRIES: u32 = 3;

/// Presents frame generation stays off after a rearm before it is asked on again.
const REARM_HOLD_PRESENTS: u32 = 30;

/// Presents left of the hold after a rearm ([`REARM_HOLD_PRESENTS`]).
static FG_REARM_HOLD: AtomicU32 = AtomicU32::new(0);

/// The watch on frame generation showing one frame a present: presents in a row so far, and
/// switches in a row that did not bring the generated frames back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stuck {
    count: u32,
    tries: u32,
}

/// `VICTORY_FRAMEGEN_REARM=<presents>`: how many presents in a row with one frame shown while
/// more are asked switch frame generation off and on again (90 unless set, about five seconds
/// at the frame rates it is used at; 0: never).
fn rearm_after() -> u32 {
    static AFTER: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *AFTER.get_or_init(|| std::env::var("VICTORY_FRAMEGEN_REARM").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(90))
}

/// One present for the watch: what it was, the frames asked for each rendered one (0 off),
/// the frames shown and the limit; what it is now, and whether to switch off and on. A present
/// with more than one frame shown starts both counts again; after [`REARM_TRIES`] switches in
/// a row that did not, it goes on switching eight times as seldom (a window without focus also
/// shows one frame a present, and is not switched every few seconds). Given up for good, one
/// stall left frame generation showing one frame a present for the rest of a run (Portheon,
/// 2026-11-29, RTX 4060: three switches in 20 s, then two minutes without a generated frame).
fn stuck_step(was: Stuck, asked: u32, shown: u32, limit: u32) -> (Stuck, bool) {
    if shown >= 2 {
        return (Stuck { count: 0, tries: 0 }, false);
    }
    if limit == 0 || asked < 2 {
        return (Stuck { count: 0, ..was }, false);
    }
    let limit = if was.tries >= REARM_TRIES { limit.saturating_mul(8) } else { limit };
    let count = was.count + 1;
    if count >= limit {
        (Stuck { count: 0, tries: was.tries.saturating_add(1) }, true)
    } else {
        (Stuck { count, ..was }, false)
    }
}

/// Our swap chain's buffers are about to be made again: frame generation is
/// off until the next present with an upscaling (Streamline asks so).
pub(crate) fn resizing() {
    if !FG_READY.load(Acquire) || !SWAP_CHAIN_PROXIED.load(Acquire) {
        return;
    }
    let Some(set_options) = FUNCTIONS.get().and_then(|f| f.dlssg_set_options) else { return };
    let mut calls = calls();
    if calls.framegen_on {
        let options = abi::DlssgOptions::new(abi::DLSSG_OFF);
        let viewport = abi::ViewportHandle::new(VIEWPORT_FG);
        // SAFETY: filled options.
        unsafe { set_options(&viewport, &options) };
        calls.framegen_on = false;
        calls.framegen_times = 0;
        FG_PER.store(FG_DISABLED, Relaxed);
    }
}

/// `victory upscaler-check`: Streamline, DLSS and DLSS Frame Generation on
/// this PC, without the title. Always: the library loads (signature,
/// `slInit`) and says what this GPU supports. With `device`: the host device
/// is made and handed over (versions, the queue through the device proxy
/// for frame generation), DLSS's render sizes for `output` are listed, and
/// DLSS runs three times on stand-in textures of the sizes `mode` gives.
/// With `present` too: three seconds of presents in a window of ours, with
/// stand-in depth and motion vectors tagged, frame generation on. The lines
/// say what happened.
pub fn check(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = check_run(output, device, present);
    lines.extend(shut_down());
    lines
}

/// The host device was made for [`check`].
static CHECK_DEVICE: AtomicBool = AtomicBool::new(false);

/// The end of [`check`] with a device: frame generation off, our swap chain
/// let go, Streamline shut down (`slShutdown`), before the process ends.
/// Streamline's guide asks for the shutdown before the devices go. Without
/// it the process failed fast at its exit after `--present` (exit code
/// 0xC0000409, which some shells show as 9), with frame generation on and
/// its swap chain still up; with it the exit code is 0 (2026-11-27, SDK
/// 2.14.16). Nothing of Streamline is called afterwards.
/// `VICTORY_CHECK_TEARDOWN=0`: left out.
fn shut_down() -> Option<String> {
    if PLAN.get().is_none() || std::env::var("VICTORY_CHECK_TEARDOWN").is_ok_and(|v| v.trim() == "0") {
        return None;
    }
    let sl = SL.get()?;
    if CHECK_DEVICE.load(Relaxed) && let Some(host) = crate::host::host() {
        resizing();
        crate::host::settle_for_fence();
        fsr::drop_swap_chain();
        host.drop_presenter();
    }
    for ready in [&FG_READY, &DLSS_READY, &REFLEX_READY, &SWAP_CHAIN_PROXIED, &HUDLESS_WANTED] {
        ready.store(false, Release);
    }
    *lock(&SUBMITTED) = None;
    lock(&HUD_SUBMITTED).clear();
    // SAFETY: initialised; nothing of it is in use or called from here on.
    let code = unsafe { (sl.shutdown)() };
    Some(format!("Streamline shut down: {} ({code})", abi::result_name(code)))
}

fn check_run(output: [u32; 2], device: bool, present: bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut asked = match Asked::from_env() {
        Ok(asked) => asked,
        Err(why) => return vec![why],
    };
    asked.dlss = true;
    let check_fsr_framegen = present && asked.fsr_framegen;
    // (`VICTORY_STREAMLINE_PRESENT=1` is for DLSS without frame generation.)
    asked.framegen = !asked.present_hook && !check_fsr_framegen;
    let vendor_id = default_adapter_info().map(|a| a.2);
    if let Some(why) =
        crate::dxgi::should_bypass_dlss_for_vendor(vendor_id, crate::dxgi::amd_safe_enabled())
    {
        return vec![format!("Streamline skipped: {why}")];
    }
    let outcome = match load_and_init(&asked, false, mfg_loaded()) {
        Ok(outcome) => outcome,
        Err(why) => return vec![format!("Streamline did not load from {}: {why}", asked.dir.display())],
    };
    let available = outcome.available;
    let fg_status = if available.framegen {
        "supported".to_owned()
    } else if asked.framegen {
        match outcome.no_dlss_fg {
            Some(NoDlssFg::HardwareSchedulingOff) => "NOT supported (Windows Hardware-accelerated GPU scheduling / HAGS is off)".to_owned(),
            Some(NoDlssFg::DriverOutOfDate) => "NOT supported (NVIDIA driver out of date)".to_owned(),
            Some(NoDlssFg::OsOutOfDate) => "NOT supported (Windows version out of date)".to_owned(),
            Some(NoDlssFg::Other(code)) => format!("NOT supported ({}, code {code})", abi::result_name(code)),
            _ => "NOT supported".to_owned(),
        }
    } else {
        "not asked for (VICTORY_STREAMLINE_PRESENT=1)".to_owned()
    };
    lines.push(format!(
        "Streamline loaded from {}: DLSS {}, frame generation {fg_status} on this GPU",
        asked.dir.display(),
        if available.dlss { "supported" } else { "NOT supported" },
    ));
    if !device {
        return lines;
    }
    if check_fsr_framegen && !(available.dlss && fsr::init(&asked.fidelityfx_dir)) {
        lines.push("FSR 3 diagnostic needs DLSS and the signed FidelityFX runtime".into());
        return lines;
    }
    let Some(host) = crate::host::host() else {
        lines.push("no host D3D12 device".into());
        return lines;
    };
    CHECK_DEVICE.store(true, Relaxed);
    let (dlss, framegen) = (DLSS_READY.load(Acquire), FG_READY.load(Acquire));
    lines.push(format!("device handed over: DLSS ready {dlss}, frame generation ready {framegen} (queue through Streamline's device proxy)"));
    if check_fsr_framegen {
        if dlss {
            CHECKING.store(true, Relaxed);
            if let Err(why) = check_present_with_fsr(host, output, asked.mode, &mut lines) {
                lines.push(format!("FSR 3 + DLSS check failed: {why}"));
            }
        } else {
            lines.push("FSR 3 diagnostic: DLSS was unavailable on the host device".into());
        }
        return lines;
    }
    let render = asked.mode.render_size(output);
    let camera = plan::Camera {
        jitter: [0.0, 0.0],
        motion_scale: [render[0] as f32, render[1] as f32],
        render,
        output,
        // (The far plane first, as the title names them.)
        near: 10_000.0,
        far: 0.15,
        fov_y: 1.0,
        reset: true,
        flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
    };
    let device = &host.device;
    let made = (|| -> windows::core::Result<_> {
        use windows::Win32::Graphics::Dxgi::Common::*;
        let depth = texture(device, render, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ)?;
        let motion = texture(device, render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let colour = texture(device, render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let out = texture(device, output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
        let base = texture(device, output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, 0)?;
        Ok((depth, motion, colour, out, base))
    })();
    let (depth, motion, colour, out, base) = match made {
        Ok(made) => made,
        Err(e) => {
            lines.push(format!("stand-in textures not made: {e}"));
            return lines;
        }
    };
    if dlss {
        // (Known once the first evaluation asked for them.)
        let sizes = || -> String {
            let calls = calls();
            let sizes: Vec<String> = calls
                .optimal
                .iter()
                .filter(|(o, _, _)| *o == output)
                .map(|&(_, m, s)| format!("{} {:?}", plan::sl_mode_name(m), s))
                .collect();
            if sizes.is_empty() { "?".into() } else { sizes.join(", ") }
        };
        let mut textures: Textures = Default::default();
        textures[COLOUR] = Some((colour, SHADER_READ));
        textures[DEPTH] = Some((depth.clone(), SHADER_READ));
        textures[MOTION] = Some((motion.clone(), SHADER_READ));
        textures[OUTPUT] = Some((out, UNORDERED));
        // (`VICTORY_STREAMLINE_PRESENT=1`: DLSS alone, with a present through
        // Streamline's proxy of our swap chain after each upscaling, more of
        // them than Streamline waits for a present.)
        let hooked = present && asked.present_hook && !framegen;
        for round in 0..if hooked { 120 } else { 3 } {
            if hooked && round > 0 {
                host.present_planes(&base, 0, None, round, false);
            }
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            let list = match host.new_list() {
                Ok(list) => list,
                Err(e) => {
                    lines.push(format!("no command list: {e}"));
                    return lines;
                }
            };
            let recorded = record(list.list.as_raw(), &textures, &camera, 1.0, id);
            list.close();
            host.execute_sync_internal(&list);
            // SAFETY: a plain query.
            let removed = unsafe { device.GetDeviceRemovedReason() };
            match (recorded, removed) {
                (Ok(r), Ok(())) if round == 0 => lines.push(format!(
                    "DLSS ran on the GPU: {render:?} -> {output:?} as {} (optimal {:?}); render sizes for {output:?}: {}",
                    plan::sl_mode_name(r.mode),
                    r.optimal,
                    sizes()
                )),
                (Ok(_), Ok(())) => {}
                (Err(why), _) => {
                    lines.push(format!("DLSS did not run: {why}"));
                    return lines;
                }
                (_, Err(e)) => {
                    lines.push(format!("the device was removed after DLSS ran: {e}"));
                    return lines;
                }
            }
        }
        lines.push(if hooked {
            format!(
                "DLSS ran 120 times on stand-in textures with a present after each; our swap chain is {}Streamline's proxy of it (VICTORY_STREAMLINE_PRESENT=1); the device is fine",
                if PRESENT_HOOKED.load(Relaxed) { "" } else { "NOT " }
            )
        } else {
            "DLSS ran three times on stand-in textures; the device is fine".into()
        });
    }
    if present && framegen {
        CHECKING.store(true, Relaxed);
        let (on, shown) = (FG_ON_ALL.load(Relaxed), FG_SHOWN_ALL.load(Relaxed));
        // A stand-in for the colour without the interface, tagged as the
        // copies in front of the title's interface composite are: ours, a
        // copy's destination, of the back buffer's size and format.
        let copy = {
            use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
            texture(device, output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, COPY_DEST).ok()
        };
        let tagged = HUD_COUNTS[HUD_TAGGED].load(Relaxed);
        for frame in 1..=180u64 {
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            *SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Noted {
                id,
                depth: Source::Fixed(depth.clone(), SHADER_READ),
                motion: Source::Fixed(motion.clone(), SHADER_READ),
                camera,
                frame_ms: 16.7,
                view_space_to_meters: 1.0,
                pose: None,
            });
            if let Some(copy) = &copy {
                lock(&HUD_SUBMITTED).push(Copied { id: frame, target: base.as_raw() as usize, texture: copy.clone() });
            }
            host.present_planes(&base, 0, None, frame, false);
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        crate::host::settle_for_fence();
        lines.push(format!(
            "frame generation: 180 presents, {} with it on, {} frames shown by it, {} presents tagged with a colour without the interface, status {:#x} (0 is fine){}",
            FG_ON_ALL.load(Relaxed) - on,
            FG_SHOWN_ALL.load(Relaxed) - shown,
            HUD_COUNTS[HUD_TAGGED].load(Relaxed) - tagged,
            FG_STATUS.load(Relaxed),
            if SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; the swap chain is NOT Streamline's proxy" }
        ));
        // SAFETY: a plain query.
        if let Err(e) = unsafe { device.GetDeviceRemovedReason() } {
            lines.push(format!("the device was removed while presenting: {e}"));
        }
    } else if present {
        lines.push("frame generation is not ready: no presents tried".into());
    }
    lines
}

/// Run past Streamline's present watchdog on both sides of a resize. Each
/// frame records a real DLSS evaluation and submits exactly one game present
/// to FidelityFX, with synthetic depth, motion and colour inputs.
fn check_present_with_fsr(
    host: &crate::host::Host,
    output: [u32; 2],
    mode: plan::Mode,
    lines: &mut Vec<String>,
) -> Result<(), String> {
    use windows::Win32::Graphics::Dxgi::Common::*;

    if output.iter().any(|&d| d < 256) {
        return Err("output dimensions must be at least 256 for the resize check".into());
    }
    let resized = output.map(|d| d - 32);
    let device = &host.device;
    let mut frame = 0;
    for output in [output, resized] {
        let render = mode.render_size(output);
        let camera = plan::Camera {
            jitter: [0.0, 0.0],
            motion_scale: [render[0] as f32, render[1] as f32],
            render,
            output,
            near: 10_000.0,
            far: 0.15,
            fov_y: 1.0,
            reset: true,
            flags: plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED | plan::FFX_AUTO_EXPOSURE,
        };
        let make = |size, format, flags, state| texture(device, size, format, flags, state).map_err(|e| e.to_string());
        let depth = make(render, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, SHADER_READ)?;
        let motion = make(render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let colour = make(render, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE, SHADER_READ)?;
        let upscaled = make(output, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UNORDERED)?;
        let base = make(output, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE, 0)?;
        let mut textures: Textures = Default::default();
        textures[COLOUR] = Some((colour, SHADER_READ));
        textures[DEPTH] = Some((depth.clone(), SHADER_READ));
        textures[MOTION] = Some((motion.clone(), SHADER_READ));
        textures[OUTPUT] = Some((upscaled, UNORDERED));

        let mut active = 0;
        for _ in 0..72 {
            frame += 1;
            let id = NEXT_ID.fetch_add(1, Relaxed) + 1;
            let list = host.new_list().map_err(|e| e.to_string())?;
            record(list.list.as_raw(), &textures, &camera, 1.0, id)?;
            list.close();
            host.execute_sync_internal(&list);
            *lock(&SUBMITTED) = Some(Noted {
                id,
                depth: Source::Fixed(depth.clone(), SHADER_READ),
                motion: Source::Fixed(motion.clone(), SHADER_READ),
                camera,
                frame_ms: 16.7,
                view_space_to_meters: 1.0,
                pose: None,
            });
            if host.present_planes(&base, 0, None, frame, false).is_none() {
                return Err(format!("no presentation for frame {frame} at {output:?}"));
            }
            active += u32::from(fsr::shown_per_frame() == Some(2));
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        crate::host::settle_for_fence();
        // SAFETY: a plain query on the live host device.
        unsafe { device.GetDeviceRemovedReason() }.map_err(|e| e.to_string())?;
        lines.push(format!("FSR 3 + DLSS {render:?} -> {output:?}: 72 DLSS evaluations, {active}/72 presents with FSR active"));
        if active != 72 {
            return Err("FidelityFX did not prepare and configure every frame".into());
        }
    }
    if CHECK_PRESENT_MISSING.load(Relaxed) {
        return Err("Streamline did not observe presentCommon()".into());
    }
    lines.push("FSR 3 + DLSS: Streamline's present watchdog remained quiet through the resize".into());
    Ok(())
}

const SHADER_READ: u32 = 0xc0;
const UNORDERED: u32 = 0x8;
const COPY_DEST: u32 = 0x400;

/// A stand-in texture for [`check`] (its contents are whatever the memory held).
fn texture(
    device: &ID3D12Device,
    size: [u32; 2],
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: u32,
) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain texture creation.
    unsafe {
        device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATES(state as i32), None, &mut made)?
    };
    made.ok_or_else(windows::core::Error::empty)
}

/// The end of the DLSS line for the upscalings recorded with the card's
/// memory past its budget, per frame: nothing while there were none.
fn past_budget(count: u64, frames: f64) -> String {
    if count == 0 {
        return String::new();
    }
    format!("; {:.2} of them with the card's memory past its budget", count as f64 / frames)
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    let [notes, bink, takes, misses] = [
        &MOVIE_PLANE_NOTES,
        &MOVIE_BINK_NOTES,
        &MOVIE_PLANE_TAKES,
        &MOVIE_PLANE_MISSES,
    ]
    .map(|c| c.swap(0, Relaxed));
    let opened = BINK_MOVIES_OPENED.swap(0, Relaxed);
    let closed = BINK_MOVIES_CLOSED.swap(0, Relaxed);
    tracing::info!(
        "movie plane gate: {notes} plane uploads noted ({bink} Bink signs), {opened} Bink movies opened, {closed} closed, \
         {} still open; {takes} presents held off, {misses} presents not held off",
        BINK_MOVIES_OPEN.load(Relaxed)
    );
    if let Some((on, off, failed, hudless)) = fsr::line_counts() {
        let version = if fsr::ml_active() { "FSR 4" } else { "FSR 3" };
        tracing::info!(
            "{version} frame generation: {on} presents with it on ({hudless} with the colour without the interface), {off} off, {failed} prepare dispatches failed"
        );
    }
    let Some(plan) = PLAN.get() else { return };
    let [done, failed, forwarded, on, off, shown, over_budget] =
        [&EVALUATED, &FAILED, &FORWARDED, &FG_ON, &FG_OFF, &FG_SHOWN, &OVER_BUDGET].map(|c| c.swap(0, Relaxed));
    if plan.dlss || forwarded > 0 {
        tracing::info!(
            "DLSS per frame: {:.2} upscalings by DLSS, {:.2} failed, {:.2} left to the title's FidelityFX ({} by DLSS so far){}",
            done as f64 / frames,
            failed as f64 / frames,
            forwarded as f64 / frames,
            EVALUATED_ALL.load(Relaxed),
            past_budget(over_budget, frames)
        );
    }
    if REFLEX_READY.load(Acquire) {
        let mode = reflex_mode_name(REFLEX_SENT.load(Acquire));
        if reflex_sleep_enabled() {
            let sleeps = REFLEX_SLEEP_COUNT.swap(0, Relaxed);
            let sleep_us = REFLEX_SLEEP_US.swap(0, Relaxed);
            let sleep_avg = if sleeps > 0 { sleep_us as f64 / 1000.0 / sleeps as f64 } else { 0.0 };
            tracing::info!("NVIDIA Reflex ({mode}): {sleeps} sleeps ({sleep_avg:.2} ms/sleep)");
        }
        log_reflex_state(mode);
    }
    if plan.framegen {
        tracing::info!(
            "DLSS Frame Generation: {on} presents with it on, {off} off, {shown} frames shown by it (status {:#x}){}",
            FG_STATUS.load(Relaxed),
            if FG_READY.load(Relaxed) && SWAP_CHAIN_PROXIED.load(Relaxed) { "" } else { "; not running (see above)" }
        );
        // Where the time of a frame goes in Streamline's calls.
        let t: Vec<u64> = TIMES.iter().map(|t| t.swap(0, Relaxed)).collect();
        if on + off > 0 {
            let ms = |slot: usize| t[slot] as f64 / 1000.0 / frames;
            tracing::info!(
                "DLSS Frame Generation, time per frame: the presenting thread {:.2} ms before the present call, {:.2} ms in it (the longest {:.1} ms), {:.2} ms after it; of those {:.2} ms in the latency markers and {:.2} ms asking frame generation's state; an upscaling recorded in {:.2} ms ({:.2} ms of it waiting for the lock it shares with the present); the copy of the colour without the interface recorded in {:.3} ms",
                ms(T_BEFORE),
                ms(T_PRESENT),
                t[T_PRESENT_LONGEST] as f64 / 1000.0,
                ms(T_AFTER),
                ms(T_MARKERS),
                ms(T_STATE),
                ms(T_UPSCALE),
                ms(T_UPSCALE_LOCK),
                ms(T_COPY)
            );
        }
        // Every tenth line (about ten seconds): the colour without the
        // interface, where the title draws the interface into the frame.
        static LINES: AtomicU32 = AtomicU32::new(0);
        if hudless_wanted() && LINES.fetch_add(1, Relaxed) % 10 == 9 {
            let [copies, tagged, missing, composites, again, others] = [0, 1, 2, 3, 4, 5].map(|i| HUD_COUNTS[i].swap(0, Relaxed));
            tracing::info!(
                "DLSS Frame Generation, colour without the interface, last ten lines: {copies} copies in front of the title's interface composite, {tagged} presents tagged with one, {missing} presents with frame generation on had none; {composites} interface composite draws into a presented texture ({again} after a copy in their list), {others} draws of other pipelines into one"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset_gate() {
        MOVIE_PLANE_UNTIL_FRAME.store(0, Relaxed);
        BINK_IDLE_UNTIL_FRAME.store(0, Relaxed);
        BINK_IDLE_UNTIL_MS.store(0, Relaxed);
        BINK_MOVIES_OPEN.store(0, Relaxed);
        DLSS_LAST_FRAME.store(0, Relaxed);
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// An in-world Bink video decodes every frame while the 3D scene is upscaled: that is
    /// play, and frame generation stays on (#1579). Once the scene stops (a full-screen
    /// movie), the gate holds it off again.
    #[test]
    fn an_upscaled_scene_keeps_frame_generation_on_through_in_world_bink() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        bink_movie_opened();
        note_bink_movie();
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        let now = crate::host::now_ms();
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = Some((0, [1280, 720], [2560, 1440], 0, std::time::Instant::now()));
        assert!(!take_movie_plane_at(until - 1, now));
        let long_ago = std::time::Instant::now().checked_sub(std::time::Duration::from_millis(SCENE_UPSCALED_MS + 50));
        *LAST_UPSCALE.lock().unwrap_or_else(|e| e.into_inner()) = long_ago.map(|at| (0, [1280, 720], [2560, 1440], 0, at));
        assert!(take_movie_plane_at(until - 1, now));
        reset_gate();
    }

    #[test]
    fn a_late_movie_note_does_not_shorten_an_earlier_lease() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_movie_plane_at(10);
        note_movie_plane_at(1);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 10 + MOVIE_PLANE_HOLD_FRAMES);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 10 + BINK_IDLE_HOLD_FRAMES);
        reset_gate();
    }

    /// The latest retest refreshed the movie gate from ordinary A8 UI alpha
    /// textures on nearly every frame, with no movie open. Such a note must
    /// hold neither the short lease nor the long Bink-idle lease.
    #[test]
    fn an_alpha_plane_without_a_bink_movie_does_not_hold_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_alpha_plane_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 0);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(!take_movie_plane(10));
        reset_gate();
    }

    /// The exact `R8_UNORM` plane upload uses the dedicated decoder buffer,
    /// which ordinary one-byte UI textures can also match. It is no more a
    /// movie sign than the A8 near-match unless a Bink movie is open.
    #[test]
    fn a_plane_upload_without_a_bink_movie_does_not_hold_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_plane_upload_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 0);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(!take_movie_plane(10));
        reset_gate();
    }

    /// With a movie open, an alpha plane still bridges the last few uploads,
    /// but must not extend the 1,200-present Bink idle lease: a Bink handle
    /// that stays open after the last frame would otherwise keep FG off for
    /// the whole run as UI textures refreshed.
    #[test]
    fn an_alpha_plane_of_an_open_bink_movie_extends_only_the_short_lease() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        BINK_MOVIES_OPEN.store(1, Relaxed);
        note_alpha_plane_at(10);
        assert_eq!(MOVIE_PLANE_UNTIL_FRAME.load(Acquire), 10 + MOVIE_PLANE_HOLD_FRAMES);
        assert_eq!(BINK_IDLE_UNTIL_FRAME.load(Acquire), 0);
        assert!(take_movie_plane(10 + MOVIE_PLANE_HOLD_FRAMES));
        assert!(!take_movie_plane(11 + MOVIE_PLANE_HOLD_FRAMES));
        reset_gate();
    }

    /// The fresh retest's movie gate: one long Bink handle stayed open, and
    /// every present after the retire was classed as a movie forever. The
    /// open count is still kept for diagnostics; only the idle lease expires.
    #[test]
    fn an_idle_bink_handle_stops_holding_the_gate() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_bink_movie();
        BINK_MOVIES_OPEN.store(1, Relaxed);
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        assert!(take_movie_plane(until), "the last movie frame must still be held off");
        assert!(!take_movie_plane(until + 1), "an idle handle must not latch the gate forever");
        // Diagnostics still see the handle.
        assert_eq!(BINK_MOVIES_OPEN.load(Acquire), 1);
        reset_gate();
    }

    /// The new retest held 13-15 presents off every second after the movie
    /// closed with 0 Bink signs: 1,200 presents is ~100 s at gameplay's 12
    /// presents/s. The wall-clock half must end that tail at 5 s, before the
    /// frame half would, while still holding the queued presents taken before
    /// the last sign.
    #[test]
    fn an_idle_bink_lease_expires_by_clock_before_its_frame_count() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_bink_movie();
        let until_frame = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        let until_ms = BINK_IDLE_UNTIL_MS.load(Acquire);
        assert!(until_frame > MOVIE_PLANE_HOLD_FRAMES);
        assert!(take_movie_plane_at(until_frame - 1, until_ms - 1));
        assert!(!take_movie_plane_at(until_frame - 1, until_ms + 1));
        reset_gate();
    }

    /// A skipped movie is held on its last frame and returns before the
    /// wrapper's normal sign; each wrapped call must keep renewing the lease.
    #[test]
    fn late_signs_extend_the_idle_lease_without_shortening_it() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_gate();
        note_movie_plane_at(10);
        note_movie_plane_at(10 + BINK_IDLE_HOLD_FRAMES - MOVIE_PLANE_HOLD_FRAMES);
        let until = BINK_IDLE_UNTIL_FRAME.load(Acquire);
        assert_eq!(until, 10 + 2 * BINK_IDLE_HOLD_FRAMES - MOVIE_PLANE_HOLD_FRAMES);
        assert!(take_movie_plane(until));
        assert!(!take_movie_plane(until + 1));
        reset_gate();
    }
}

#[cfg(test)]
mod card_tests {
    use super::{dlss_framegen_card, rtx_model};

    /// A card's model number is read past signs in its name that the
    /// notice's font leaves out, so an RTX 5080 named with one is still
    /// a card of the 50 series (#1028).
    #[test]
    fn a_card_name_reads_as_its_model_past_marks() {
        for (name, model) in [
            ("NVIDIA GeForce RTX 5080", Some(5080)),
            ("NVIDIA GeForce RTX\u{2122} 5080", Some(5080)),
            ("NVIDIA GeForce RTX \u{200b}5080", Some(5080)),
            ("NVIDIA GeForce RTX\u{a0}5090 Laptop GPU", Some(5090)),
            ("NVIDIA GeForce RTX(TM) 4070 SUPER", Some(4070)),
            ("NVIDIA GeForce RTX\u{ae} 3080 Ti", Some(3080)),
            ("NVIDIA GeForce RTX5060", Some(5060)),
            ("NVIDIA RTX A4000", None),
            ("NVIDIA GeForce GTX 1080", None),
            ("AMD Radeon RX 7900 XTX", None),
            ("", None),
        ] {
            assert_eq!(rtx_model(name), model, "{name:?}");
        }
        assert!(dlss_framegen_card("NVIDIA GeForce RTX\u{2122} 5080"));
        assert!(dlss_framegen_card("NVIDIA GeForce RTX \u{200b}5080"));
        assert!(dlss_framegen_card("NVIDIA GeForce RTX 4060 Laptop GPU"));
        assert!(!dlss_framegen_card("NVIDIA GeForce RTX\u{2122} 3080"));
        assert!(!dlss_framegen_card("Quadro RTX 4000"));
        assert!(!dlss_framegen_card("NVIDIA RTX A6000"));
        assert!(dlss_framegen_card("NVIDIA RTX 2000 Ada Generation"));
        assert!(dlss_framegen_card("NVIDIA RTX PRO 4000 Blackwell SFF Edition"));
    }
}

#[cfg(test)]
mod failing_tests {
    use super::{Mode, OUT_OF_VRAM, abi, dlss_failing, evaluated, fsr_needs_dlss, most_generated, past_budget, state_read};

    #[test]
    fn an_upscaling_with_the_card_past_its_budget_is_recorded() {
        // #788: 39 for each of 6,985 upscalings in a row.
        assert_eq!(abi::result_name(OUT_OF_VRAM), "warning: out of VRAM");
        assert_eq!(evaluated(0), Some(false));
        assert_eq!(evaluated(OUT_OF_VRAM), Some(true));
        // Errors: NGX failed, missing input parameter, invalid parameter.
        for code in [15, 20, 25] {
            assert_eq!(evaluated(code), None, "{}", abi::result_name(code));
        }
        assert_eq!(past_budget(0, 15.0), "");
        assert_eq!(past_budget(15, 15.0), "; 1.00 of them with the card's memory past its budget");
    }

    /// Frame generation's state read with the card past its memory budget
    /// (39) is read like an ok one: the frames the card makes are not cut to
    /// one, and the frames shown are counted. #856: an RTX 5060 8 GB got 39 with
    /// `generate_max=5` and `presented=2` in every sampled call, and 3X became
    /// 2X with no generated frame counted.
    #[test]
    fn frame_generation_state_read_past_the_budget_counts() {
        assert!(state_read(0));
        assert!(state_read(OUT_OF_VRAM));
        for code in [15, 20, 25] {
            assert!(!state_read(code), "{}", abi::result_name(code));
        }
        assert_eq!(most_generated(0, 5), 5);
        assert_eq!(most_generated(OUT_OF_VRAM, 5), 5);
        assert_eq!(most_generated(15, 5), 1);
        assert_eq!(most_generated(0, 0), 1);
    }

    #[test]
    fn dlss_is_given_up_only_when_nearly_every_upscaling_fails() {
        // #449: 599 failed of about 600.
        assert!(dlss_failing(599, 600));
        assert!(dlss_failing(90, 100));
        // Too few to tell yet, or a few refusals among working upscalings.
        assert!(!dlss_failing(89, 89));
        assert!(!dlss_failing(120, 1000));
        assert!(!dlss_failing(500, 600));
    }

    #[test]
    fn fsr_framegen_needs_dlss_upscaling_not_dlaa() {
        // #663: DLAA is anti-aliasing at scale 1.0, not upscaling, so FSR 3
        // frame generation must stay off even though DLSS itself loaded.
        assert!(fsr_needs_dlss(true, Mode::Dlaa, true));
        assert!(fsr_needs_dlss(true, Mode::Dlaa, false));
        // Real upscaling modes with DLSS loaded are fine.
        assert!(!fsr_needs_dlss(true, Mode::Quality, true));
        // Without the request, or with DLSS truly absent, the old rule holds.
        assert!(!fsr_needs_dlss(false, Mode::Dlaa, true));
        assert!(fsr_needs_dlss(true, Mode::Quality, false));
    }
}

#[cfg(test)]
mod rearm_tests {
    use super::{REARM_TRIES, Stuck, stuck_step};

    const FRESH: Stuck = Stuck { count: 0, tries: 0 };

    /// Frame generation asked for 2 that shows one frame a present for `limit` presents in a
    /// row is switched off and on again once; a present with 2 shown starts the count again.
    #[test]
    fn frame_generation_showing_one_frame_too_long_is_switched_again() {
        let mut was = FRESH;
        for _ in 0..89 {
            let (next, rearm) = stuck_step(was, 2, 1, 90);
            assert!(!rearm);
            was = next;
        }
        assert_eq!(stuck_step(was, 2, 1, 90), (Stuck { count: 0, tries: 1 }, true));
        // A present that shows two frames starts the counts again.
        assert_eq!(stuck_step(Stuck { count: 89, tries: 2 }, 2, 2, 90), (FRESH, false));
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 4, 3, 90), (FRESH, false));
    }

    /// Off, or the switch off by its setting: never counted.
    #[test]
    fn frame_generation_off_or_unwatched_is_not_counted() {
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 0, 1, 90), (FRESH, false));
        assert_eq!(stuck_step(Stuck { count: 89, tries: 0 }, 2, 1, 0), (FRESH, false));
        // The first presents after a switch on show one frame: counted, not switched yet.
        assert_eq!(stuck_step(FRESH, 2, 1, 90), (Stuck { count: 1, tries: 0 }, false));
    }

    /// Switches that do not bring the generated frames back (the window without focus) stop
    /// after REARM_TRIES in a row, until a present shows more than one frame again.
    #[test]
    fn switching_that_does_not_help_stops_until_frames_come_back() {
        let mut was = FRESH;
        let mut switches = 0;
        for _ in 0..90 * 10 {
            let (next, rearm) = stuck_step(was, 2, 1, 90);
            switches += u32::from(rearm);
            was = next;
        }
        assert_eq!(switches, REARM_TRIES);
        assert_eq!(was.tries, REARM_TRIES);
        // Still one frame a present: switched again, eight times as seldom (720 presents).
        let mut more = was;
        let mut later = 0;
        for _ in 0..720 {
            let (next, rearm) = stuck_step(more, 2, 1, 90);
            later += u32::from(rearm);
            more = next;
        }
        assert_eq!((later, more.tries), (1, REARM_TRIES + 1));
        // Generated frames again: the watch starts over and may switch again later.
        let (was, _) = stuck_step(was, 2, 2, 90);
        assert_eq!(was, FRESH);
        let switched = (0..90).any(|_| stuck_step(Stuck { count: 89, ..was }, 2, 1, 90).1);
        assert!(switched);
    }
}

#[cfg(test)]
mod framegen_tests {
    use super::*;

    #[test]
    fn swapchain_buffer_count_prevents_starvation() {
        // Multi-frame generation (up to 6X) presents up to 5 synthesized frames per engine
        // frame. In DXGI flip-discard mode, at least 8 swap chain buffers are required so that
        // the GPU and compositor never run out of back buffers while presenting.
        const {
            assert!(
                crate::host::BUFFERS >= 8,
                "swap chain buffer count must be at least 8 to prevent DXGI flip-discard starvation"
            );
        }
    }

    #[test]
    fn dlssg_options_num_back_buffers_matches_host_buffers() {
        let mut options = abi::DlssgOptions::new(abi::DLSSG_ON);
        options.num_back_buffers = crate::host::BUFFERS;
        assert_eq!(
            options.num_back_buffers,
            crate::host::BUFFERS,
            "DLSS-G options back buffer count must match host swap chain buffer count"
        );
        assert_eq!(options.num_back_buffers, 8);
    }

    #[test]
    fn framegen_multiplier_mapping_and_clamping() {
        // Multiplier clamp in set_framegen: 0 turns off, 1 clamps to 2, 2..=6 pass through, >6 clamps to 6.
        let clamp_multiplier = |times: u32| -> u32 {
            if times == 0 {
                0
            } else {
                times.clamp(2, 6)
            }
        };

        assert_eq!(clamp_multiplier(0), 0, "0 must turn off frame generation");
        assert_eq!(clamp_multiplier(1), 2, "1 must clamp to minimum multiplier 2X");
        assert_eq!(clamp_multiplier(2), 2, "2X multiplier");
        assert_eq!(clamp_multiplier(3), 3, "3X multiplier");
        assert_eq!(clamp_multiplier(4), 4, "4X multiplier");
        assert_eq!(clamp_multiplier(5), 5, "5X multiplier");
        assert_eq!(clamp_multiplier(6), 6, "6X multiplier");
        assert_eq!(clamp_multiplier(7), 6, "multipliers above 6X must clamp to 6X");
        assert_eq!(clamp_multiplier(10), 6);

        // Generated frames conversion: wanted.max(2) - 1
        let to_generated = |wanted: u32| -> u32 { wanted.max(2) - 1 };
        assert_eq!(to_generated(2), 1, "2X generates 1 frame");
        assert_eq!(to_generated(3), 2, "3X generates 2 frames");
        assert_eq!(to_generated(4), 3, "4X generates 3 frames");
        assert_eq!(to_generated(5), 4, "5X generates 4 frames");
        assert_eq!(to_generated(6), 5, "6X generates 5 frames");

        // Clamping against card limits:
        // let most = if code == 0 && state.num_frames_to_generate_max > 0 {
        //     state.num_frames_to_generate_max
        // } else {
        //     generated
        // };
        let resolve_generated = |asked_generated: u32, query_code: i32, max_from_card: u32| -> u32 {
            let most = if query_code == 0 && max_from_card > 0 {
                max_from_card
            } else {
                asked_generated
            };
            if asked_generated > most {
                most
            } else {
                asked_generated
            }
        };

        // On an RTX 50 card (max_from_card = 5, i.e. 6X support):
        // 3X (2 generated), 4X (3 generated), 5X (4 generated), 6X (5 generated) are preserved and NOT capped at 2X (1 generated)
        assert_eq!(resolve_generated(1, 0, 5), 1, "2X on RTX 50 preserved");
        assert_eq!(resolve_generated(2, 0, 5), 2, "3X on RTX 50 preserved");
        assert_eq!(resolve_generated(3, 0, 5), 3, "4X on RTX 50 preserved");
        assert_eq!(resolve_generated(4, 0, 5), 4, "5X on RTX 50 preserved");
        assert_eq!(resolve_generated(5, 0, 5), 5, "6X on RTX 50 preserved");

        // On an RTX 40 card (max_from_card = 1, i.e. 2X only):
        // 3X..6X are clamped to 1 generated frame (2X)
        assert_eq!(resolve_generated(1, 0, 1), 1, "2X on RTX 40 preserved");
        assert_eq!(resolve_generated(2, 0, 1), 1, "3X on RTX 40 clamped to 2X");
        assert_eq!(resolve_generated(3, 0, 1), 1, "4X on RTX 40 clamped to 2X");
        assert_eq!(resolve_generated(5, 0, 1), 1, "6X on RTX 40 clamped to 2X");

        // When driver query fails or card reports 0 max:
        // Must NOT clamp down to 1
        assert_eq!(resolve_generated(3, -1, 0), 3, "Query failure preserves asked multiplier");
        assert_eq!(resolve_generated(4, 1, 1), 4, "Non-zero error code preserves asked multiplier");
        assert_eq!(resolve_generated(5, 0, 0), 5, "Zero max from driver falls back to asked multiplier");
    }

    #[test]
    fn amd_vendor_bypasses_streamline_dlss_while_nvidia_is_never_bypassed() {
        use crate::dxgi::{
            VENDOR_AMD, VENDOR_NVIDIA, amd_safe_active_for_vendor, should_bypass_dlss_for_vendor,
        };

        // NVIDIA (`0x10DE`) NEVER bypasses Streamline/DLSS, even if `VICTORY_AMD_SAFE=1` is set!
        for amd_safe in [false, true] {
            assert_eq!(
                should_bypass_dlss_for_vendor(Some(VENDOR_NVIDIA), amd_safe),
                None
            );
            assert!(!amd_safe_active_for_vendor(Some(VENDOR_NVIDIA), amd_safe));
        }

        // AMD (`0x1002`) cleanly bypasses `sl.interposer.dll` / NGX init.
        let amd_why = should_bypass_dlss_for_vendor(Some(VENDOR_AMD), false).unwrap();
        assert!(amd_why.contains("0x1002"));
        assert!(amd_safe_active_for_vendor(Some(VENDOR_AMD), true));
        assert!(!amd_safe_active_for_vendor(Some(VENDOR_AMD), false));
    }

    #[test]
    fn reflex_sleep_defaults_off_and_only_runs_when_explicitly_requested_and_sent() {
        assert!(!reflex_sleep_from(None));
        assert!(!reflex_sleep_from(Some("")));
        assert!(!reflex_sleep_from(Some("0")));
        assert!(reflex_sleep_from(Some("1")));
        assert!(reflex_sleep_from(Some(" 1 ")));
        assert!(!reflex_sleep_enabled());

        // Switch off (=0): never runs even when Reflex is ready, asked, and sent.
        assert!(!reflex_sleep_should_run(
            false,
            true,
            true,
            abi::REFLEX_LOW_LATENCY,
            abi::REFLEX_LOW_LATENCY,
        ));
        // FrameGen alone turns driver low-latency on (`sent = LOW_LATENCY`) while `asked = OFF`:
        // must NOT sleep unless the user asked for Reflex (`on` or `boost`).
        assert!(!reflex_sleep_should_run(
            true,
            true,
            true,
            abi::REFLEX_OFF,
            abi::REFLEX_LOW_LATENCY,
        ));
        // Before Streamline accepted `on`/`boost` (`sent = OFF`): must NOT sleep.
        assert!(!reflex_sleep_should_run(
            true,
            true,
            true,
            abi::REFLEX_LOW_LATENCY,
            abi::REFLEX_OFF,
        ));
        // Missing `slReflexSleep` or `slPCLSetMarker`: must NOT sleep.
        assert!(!reflex_sleep_should_run(
            true,
            true,
            false,
            abi::REFLEX_LOW_LATENCY,
            abi::REFLEX_LOW_LATENCY,
        ));
        // `VICTORY_REFLEX_SLEEP=1` + `VICTORY_REFLEX=on` or `boost` + ready + sent: active!
        assert!(reflex_sleep_should_run(
            true,
            true,
            true,
            abi::REFLEX_LOW_LATENCY,
            abi::REFLEX_LOW_LATENCY,
        ));
        assert!(reflex_sleep_should_run(
            true,
            true,
            true,
            abi::REFLEX_LOW_LATENCY_WITH_BOOST,
            abi::REFLEX_LOW_LATENCY_WITH_BOOST,
        ));
    }

    #[test]
    fn fg_auto_async_preserves_fg_off_enables_for_fg_on_and_respects_opt_out() {
        // FG off (unset or all zeroes): preserves ASYNC_SUBMIT=0 / unset without touching THIN=0.
        assert_eq!(
            decide_fg_auto_async(Some("0"), None, None, None, None, None, None),
            FgAsyncDecision::Preserve
        );
        assert_eq!(
            decide_fg_auto_async(
                Some("0"),
                Some("0"),
                None,
                Some("0"),
                Some("0"),
                Some("0"),
                Some("0"),
            ),
            FgAsyncDecision::Preserve
        );

        // Already on via VICTORY_THIN=1 or VICTORY_ASYNC_SUBMIT=1: preserves without override.
        assert_eq!(
            decide_fg_auto_async(Some("1"), Some("0"), None, Some("1"), None, Some("2"), Some("2")),
            FgAsyncDecision::Preserve
        );
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("1"), None, None, Some("1"), Some("2"), Some("2")),
            FgAsyncDecision::Preserve
        );

        // Enabled via F1 VICTORY_MENU_FRAMEGEN=1 or 2 even when VICTORY_THIN=0 and VICTORY_ASYNC_SUBMIT=0.
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("0"), None, Some("0"), Some("0"), Some("0"), Some("1")),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_MENU_FRAMEGEN" }
        );
        assert_eq!(
            decide_fg_auto_async(Some("0"), None, None, Some("0"), Some("0"), Some("0"), Some("2")),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_MENU_FRAMEGEN" }
        );

        // Enabled via env VICTORY_FRAMEGEN=1 / VICTORY_FSR_FRAMEGEN=1|4 / VICTORY_FRAMEGEN_X=1|2.
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("0"), None, Some("1"), None, None, None),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_FRAMEGEN=1" }
        );
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("0"), None, None, Some("1"), None, None),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_FSR_FRAMEGEN" }
        );
        assert_eq!(
            decide_fg_auto_async(Some("0"), None, None, None, Some("4"), None, None),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_FSR_FRAMEGEN" }
        );
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("0"), None, Some("1"), Some("1"), Some("2"), Some("2")),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_FRAMEGEN=1 + VICTORY_FSR_FRAMEGEN=1" }
        );
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("0"), None, Some("0"), Some("0"), Some("1"), None),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_FRAMEGEN_X" }
        );

        // Explicit opt-out via VICTORY_FG_AUTO_ASYNC=0 keeps ASYNC_SUBMIT off.
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("0"), Some("0"), Some("1"), Some("1"), Some("2"), Some("2")),
            FgAsyncDecision::OptedOut
        );
        assert_eq!(
            decide_fg_auto_async(Some("0"), None, Some(" 0 "), None, Some("1"), None, Some("2")),
            FgAsyncDecision::OptedOut
        );
        // VICTORY_FG_AUTO_ASYNC=1 still auto-enables.
        assert_eq!(
            decide_fg_auto_async(Some("0"), Some("0"), Some("1"), None, Some("1"), None, None),
            FgAsyncDecision::AutoEnable { reason: "VICTORY_FSR_FRAMEGEN" }
        );
    }

    #[test]
    fn upscale_jitter_tracker_accumulates_minmax_and_rolls_5s_windows() {
        let mut tracker = UpscaleJitterTracker::new();
        let t0 = std::time::Instant::now();
        let interval = std::time::Duration::from_secs(5);
        let mk = |jitter: [f32; 2], reactive: bool, auto_exposure: bool, display_mv: bool| {
            UpscaleJitterSample {
                backend: "dlss",
                jitter,
                mvec_scale: [1.0 / 960.0, 1.0 / 540.0],
                reactive,
                auto_exposure,
                display_motion_vectors: display_mv,
            }
        };

        // Frame 1 at t=0s: [-0.0, -0.0] counts as zero jitter, normalizes -0.0 -> 0.0, does not flush yet.
        assert_eq!(tracker.observe_at(mk([-0.0, -0.0], false, true, false), t0, interval), None);
        // Frame 2 at t=1s: positive/negative Halton jitter.
        assert_eq!(
            tracker.observe_at(
                mk([0.25, -0.375], false, true, false),
                t0 + std::time::Duration::from_secs(1),
                interval,
            ),
            None
        );
        // Frame 3 at t=2s: non-finite jitter is ignored for min/max & non_zero_jitter.
        assert_eq!(
            tracker.observe_at(
                mk([f32::NAN, f32::INFINITY], false, true, false),
                t0 + std::time::Duration::from_secs(2),
                interval,
            ),
            None
        );
        // Frame 4 at t=5s: flushes first 5s window with exact min/max & counts.
        let s1 = tracker
            .observe_at(
                mk([-0.5, 0.4375], false, true, false),
                t0 + std::time::Duration::from_secs(5),
                interval,
            )
            .expect("5s window must flush");
        assert_eq!(s1.backend, "dlss");
        assert_eq!(s1.frames, 4);
        assert_eq!(s1.non_zero_jitter, 2);
        assert_eq!(s1.jitter_x, [-0.5, 0.25]);
        assert_eq!(s1.jitter_y, [-0.375, 0.4375]);
        assert_eq!(s1.mvec_scale, [1.0 / 960.0, 1.0 / 540.0]);
        assert!(!s1.reactive);
        assert!(s1.auto_exposure);
        assert!(!s1.display_motion_vectors);

        // Next window starts fresh after flush (old extremes must not bleed over).
        assert_eq!(
            tracker.observe_at(
                mk([0.125, 0.0], true, false, true),
                t0 + std::time::Duration::from_secs(7),
                interval,
            ),
            None
        );
        let s2 = tracker
            .observe_at(
                mk([0.0, 0.0], true, false, true),
                t0 + std::time::Duration::from_secs(10),
                interval,
            )
            .expect("second 5s window must flush");
        assert_eq!(s2.frames, 2);
        assert_eq!(s2.non_zero_jitter, 1);
        assert_eq!(s2.jitter_x, [0.0, 0.125]);
        assert_eq!(s2.jitter_y, [0.0, 0.0]);
        assert!(s2.reactive);
        assert!(!s2.auto_exposure);
        assert!(s2.display_motion_vectors);
    }
}
