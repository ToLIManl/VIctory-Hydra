//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is half a second per title frame. A pass the title
//! runs only once and whose pipeline takes longer is lost. Passes over the
//! screen (no vertex input, no depth) have workers and a longer budget of
//! their own ([`screen_budget`]): the title fills its lighting tables with
//! such draws once, at the world's first frame, and behind a world's worth of
//! pipelines they were dropped; that run had no lamps and no diffuse light to
//! its end (run textures-d2, the first after a new translation; Belobug
//! 18e57db8 found the same).
//! Persistent initialization producers are started at creation and finished
//! before their first dispatch, outside that frame budget: a missed head
//! blendshape mapping leaves subsequent head skinning without its inputs.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    /// Serialises build attempts when a compile is deferred by `crate::memguard`
    /// and retried later (`OnceLock::get_or_init` would cache the refusal forever).
    building: Mutex<()>,
    /// Earliest `crate::host::now_ms()` at which a memory-deferred compile may retry.
    retry_at: AtomicU64,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// Report the first request that outlived its frame's compile budget.
    reported_pending: AtomicBool,
    /// Distinguishes work created during loading from first-use creation.
    created_at: Instant,
    /// A pass over the screen ([`GraphicsState::screen_pass`]) or a confirmed
    /// opening-scene / bake producer that must never sit behind cold RT shaders.
    screen: bool,
    /// Depth-only graphics pipeline (shadow maps / depth prepasses): prewarmed
    /// ahead of general early pipelines (DexNom 921d8d3).
    early_depth: bool,
    /// Confirmed first-scene / bake producer prepared early even on a cold cache.
    scene_input: bool,
    /// One-time data initialization must finish before its first dispatch.
    required_initialization: bool,
    /// Why this pipeline is intentionally skipped (e.g. RT resolve without BVH).
    left_out: Option<&'static str>,
    /// Live-toggleable skip classifications (F1 menu / Hydra Control).
    is_hair: bool,
    is_water_light: bool,
    is_bvh_trace: bool,
}

fn named(shaders: &[Arc<Shader>], name: &[u8]) -> bool {
    shaders
        .iter()
        .any(|s| s.stage == "compute" && s.container.windows(name.len()).any(|w| w == name))
}

/// This producer writes head mappings retained for the run. Losing its first
/// dispatch leaves later skinning reading uninitialized data even after the
/// compiler queue has drained.
fn required_initialization(shaders: &[Arc<Shader>]) -> bool {
    named(shaders, b"CS_ComputeBlendshapeMappings")
        || shaders.iter().any(|s| s.stage == "compute" && s.hash == "61e54e90adccaf6a")
}

#[cfg(test)]
fn bvh_only_skin(shaders: &[Arc<Shader>]) -> bool {
    bvh_only_skin_with(super::hair_enabled(), shaders)
}

fn bvh_only_skin_with(hair: bool, shaders: &[Arc<Shader>]) -> bool {
    named(shaders, b"CSComputeSkinning") || (!hair && named(shaders, b"CSGenerateHairVB"))
}

fn bvh_only_trace(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| {
        if s.stage != "compute" {
            return false;
        }
        let has = |name: &[u8]| s.container.windows(name.len()).any(|w| w == name);
        (has(b"CS_ScreenProbes_TraceRays") && has(b"_BVH"))
            || (has(b"CS_RaytraceVBuffer") && !has(b"Voxels") && !has(b"Fallback"))
            || has(b"CS_ScreenProbes_EvaluateRayRequests_RayBinning")
            || has(b"CS_ScreenProbes_GenerateRayBins")
            || has(b"CS_ScreenProbes_GenerateShaderBins")
            || has(b"CS_IrradianceCache_Shade_")
            || has(b"CS_IrradianceCache_ShadeSecondary_")
            || has(b"CS_IrradianceCache_ShadeVerify_")
            || has(b"CS_IrradianceCache_GenerateShaderBins")
            || has(b"CS_IrradianceCache_ShadowTrace")
    })
}

/// Shader hashes whose pipelines are left out (`VICTORY_LEAVE_OUT=<16 hex digits>[,..]`,
/// live-editable via [`set_leave_out_live`]).
static LEAVE_OUT_LOCK: OnceLock< std::sync::RwLock<Vec<String>> > = OnceLock::new();

fn parse_leave_out(spec: &str) -> Vec<String> {
    spec.split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect()
}

fn leave_out_lock() -> &'static std::sync::RwLock<Vec<String>> {
    LEAVE_OUT_LOCK.get_or_init(|| {
        let init = std::env::var("VICTORY_LEAVE_OUT").unwrap_or_default();
        std::sync::RwLock::new(parse_leave_out(&init))
    })
}

pub(super) fn set_leave_out_live(value: &str) {
    let mut g = leave_out_lock().write().unwrap_or_else(|e| e.into_inner());
    *g = parse_leave_out(value);
}

fn in_leave_out(shaders: &[Arc<Shader>]) -> bool {
    let g = leave_out_lock().read().unwrap_or_else(|e| e.into_inner());
    !g.is_empty() && shaders.iter().any(|s| g.contains(&s.hash))
}

/// Tiled water volume light (`water_shading:CS_TransmissionVolumetrics_Tiled`
/// and `_Tiled_LocalLights`): 64-lane wave shaders that on 32-lane NVIDIA hosts
/// produce dark blocks on open water and burn ~15-25 ms of GPU time/frame.
/// Left out by default on 32-lane hosts; `VICTORY_WATER_LIGHT=1` re-enables them live.
const WATER_LIGHT: [&str; 2] = ["5dc3b25986622949", "6f225b641c5b0708"];
static WATER_LIGHT_STATE: AtomicU8 = AtomicU8::new(0);
static SKIP_RT_TRACE_STATE: AtomicU8 = AtomicU8::new(0);

fn water_light_enabled() -> bool {
    match WATER_LIGHT_STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var_os("VICTORY_WATER_LIGHT").is_some_and(|v| v == "1");
            WATER_LIGHT_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

pub(super) fn set_water_light_live(on: bool) {
    WATER_LIGHT_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

fn skip_rt_trace_enabled() -> bool {
    static HAS_BUILDER: OnceLock<bool> = OnceLock::new();
    if *HAS_BUILDER.get_or_init(|| std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1")) {
        return false;
    }
    match SKIP_RT_TRACE_STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = std::env::var_os("VICTORY_SKIP_RT_TRACE").is_some_and(|v| v == "1");
            SKIP_RT_TRACE_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

pub(super) fn set_skip_rt_trace_live(on: bool) {
    SKIP_RT_TRACE_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

fn is_water_light_shader(shaders: &[Arc<Shader>]) -> bool {
    victory_shader::emit::host_settings()[0] == 32
        && shaders.iter().any(|s| WATER_LIGHT.contains(&s.hash.as_str()))
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    static SKIP_RT_RESOLVE: OnceLock<bool> = OnceLock::new();
    let skip_rt = *SKIP_RT_RESOLVE.get_or_init(|| {
        let builder = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
        if builder {
            return false;
        }
        // Without BVH, ~1,000 CS_RaytracingResolve shaders shade no hits while
        // clogging the cold compiler queue; skip unless VICTORY_RT_RESOLVE=1.
        std::env::var_os("VICTORY_RT_RESOLVE").is_none_or(|v| v == "0")
    });
    if skip_rt && named(shaders, b"CS_RaytracingResolve") {
        return Some("shades ray-tracing hits without BVH, left out");
    }
    static SKIP_ACTIVATE_RAYS: OnceLock<bool> = OnceLock::new();
    let skip_activate = *SKIP_ACTIVATE_RAYS.get_or_init(|| {
        let builder = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
        if builder {
            return std::env::var_os("VICTORY_ACTIVATE_RAYS").is_some_and(|v| v == "0");
        }
        std::env::var_os("VICTORY_ACTIVATE_RAYS").is_none_or(|v| v == "0")
    });
    if skip_activate && named(shaders, b"CS_ScreenProbes_ActivateRays") {
        return Some("ray activation shader without BVH, left out");
    }
    static SKIP_RT_SKIN: OnceLock<bool> = OnceLock::new();
    let skip_skin = *SKIP_RT_SKIN.get_or_init(|| {
        let builder = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
        if builder {
            return false;
        }
        // Opt-in only (`VICTORY_SKIP_RT_SKIN=1`): never drop character skinning/hair by default.
        std::env::var_os("VICTORY_SKIP_RT_SKIN").is_some_and(|v| v == "1")
    });
    if skip_skin && bvh_only_skin_with(true, shaders) {
        return Some("BVH-only skinning skipped by VICTORY_SKIP_RT_SKIN=1");
    }
    if denied(shaders) {
        return Some("listed in VICTORY_DENY_PIPELINES / VICTORY_DENY_PIPELINES_FILE");
    }
    None
}

/// Optional explicit deny-list of 16-hex shader hashes (`VICTORY_DENY_PIPELINES`
/// and/or `VICTORY_DENY_PIPELINES_FILE`), matching fxceless `f9e0371`.
fn denied(shaders: &[Arc<Shader>]) -> bool {
    static LIST: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let file = std::env::var_os("VICTORY_DENY_PIPELINES_FILE")
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        let list: std::collections::HashSet<String> = std::env::var("VICTORY_DENY_PIPELINES")
            .unwrap_or_default()
            .split(|c: char| !c.is_ascii_hexdigit())
            .chain(file.split(|c: char| !c.is_ascii_hexdigit()))
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16)
            .collect();
        if !list.is_empty() {
            tracing::info!(
                pipelines = list.len(),
                "shaders whose pipelines are not built (VICTORY_DENY_PIPELINES / _FILE)"
            );
        }
        list
    });
    !list.is_empty() && shaders.iter().any(|s| list.contains(&s.hash))
}

fn decoration_bake_pixel(s: &Shader) -> bool {
    let has = |name: &[u8]| s.container.windows(name.len()).any(|w| w == name);
    s.stage == "pixel" && (has(b"PS_DecorationBlend_") || has(b"PS_BakeDecorations_"))
}

/// Confirmed first-scene producers. Prepare these at creation even on a cold
/// launch so cutscene lighting, tiling, and bakes never miss their first frame.
fn scene_input(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| {
        matches!(
            s.hash.as_str(),
            "970c4fbb3b017c0e"
                | "068c90badc86f1fd"
                | "e4a7e088c7780ce8"
                | "ebe4e53f031f5249"
                | "2cc4c197ee29e291"
                | "369cbe906ea72764"
        ) || crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str())
            || decoration_bake_pixel(s)
    })
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        let required_initialization = required_initialization(&shaders);
        let scene_input = required_initialization || scene_input(&shaders);
        let early_depth = graphics.as_deref().is_some_and(|g| {
            g.targets.NumRenderTargets == 0
                && g.depth.DepthEnable.as_bool()
                && g.depth.DepthWriteMask == windows::Win32::Graphics::Direct3D12::D3D12_DEPTH_WRITE_MASK_ALL
        });
        let screen = (graphics.as_ref().is_some_and(|g| g.screen_pass())
            && shaders.iter().all(|s| s.stage != "mesh"))
            || scene_input;
        let left_out = left_out(&shaders);
        let is_hair = shaders.iter().any(|s| super::is_hair_strand_bytes(&s.container))
            || named(&shaders, b"CSGenerateHairVB");
        let is_water_light = is_water_light_shader(&shaders);
        let is_bvh_trace = bvh_only_trace(&shaders);
        Pending {
            screen,
            early_depth,
            scene_input,
            required_initialization,
            left_out,
            is_hair,
            is_water_light,
            is_bvh_trace,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            building: Mutex::new(()),
            retry_at: AtomicU64::new(0),
            key: key.finalize().to_hex()[..32].to_owned(),
            used: AtomicBool::new(false),
            reported_pending: AtomicBool::new(false),
            created_at: Instant::now(),
        }
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    pub(super) fn live_skipped(&self) -> bool {
        (self.is_hair && !super::hair_enabled())
            || (self.is_water_light && !water_light_enabled())
            || (self.is_bvh_trace && skip_rt_trace_enabled())
            || in_leave_out(&self.shaders)
    }

    fn make(&self) {
        self.make_with(|| {
            let began = Instant::now();
            let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
            super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
            made
        });
    }

    fn make_with(&self, build: impl FnOnce() -> Option<HostPipeline>) {
        let _one = self.building.lock().unwrap_or_else(|e| e.into_inner());
        if self.made.get().is_none() {
            crate::memguard::take_deferred();
            let (built, deferred) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(build)) {
                Ok(pipeline) => (pipeline, crate::memguard::take_deferred()),
                Err(_) => {
                    tracing::warn!(shaders = ?self.shaders, "host pipeline build panicked");
                    crate::memguard::take_deferred();
                    (None, false)
                }
            };
            if !settle(&self.made, built, deferred) && self.made.get().is_none() {
                self.defer();
            }
        }
        let (lock, done) = &DONE;
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        done.notify_all();
    }

    fn retry_waits(&self) -> bool {
        let at = self.retry_at.load(Ordering::Relaxed);
        at != 0 && crate::host::now_ms() < at
    }

    fn defer(&self) {
        const RETRY_AFTER_MS: u64 = 1000;
        self.retry_at
            .store(crate::host::now_ms().saturating_add(RETRY_AFTER_MS), Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
    }
}

/// Records `built` into `made` unless the compile failed solely because
/// `crate::memguard` deferred it (`built.is_none() && deferred`).
fn settle<T>(made: &OnceLock<Option<T>>, built: Option<T>, deferred: bool) -> bool {
    if built.is_none() && deferred {
        return false;
    }
    let _ = made.set(built);
    true
}

/// Why a pipeline has no host pipeline (diagnostics): why it was left out
/// on purpose, else its shaders that do not translate, else "refused" or
/// "being made"; `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    // Left out on purpose: never made, so not "being made".
    if let Some(why) = p.left_out {
        return Some(why.to_owned());
    }
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused {:?}", p.shaders)
            } else {
                failed.join(" + ")
            })
        }
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(millis, "host pipeline wait budget per frame");
        Duration::from_millis(millis)
    })
}

/// Waiting allowed per title frame for ordinary raster/mesh pipelines
/// (`p.graphics.is_some() && !p.screen`), so new world meshes encountered on a
/// camera turn compile asynchronously in the background (1-2 frames of pop-in)
/// instead of stalling the frame for 500 ms. Compute and screen passes keep the
/// full `wait_budget()` / `screen_budget()` so persistent GPU state is never
/// corrupted (`VICTORY_RASTER_WAIT_MS`, default 4 ms).
fn raster_wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_RASTER_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(4);
        let budget = Duration::from_millis(millis).min(wait_budget());
        tracing::info!(millis = budget.as_millis() as u64, "host raster pipeline wait budget per frame");
        budget
    })
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// Number of initial world frames that keep the full boot wait budgets for
/// compute (`500 ms`) and screen (`10 s`) pipelines before switching to the
/// steady-state live caps (`VICTORY_PIPELINE_BOOT_FRAMES`, default `180`;
/// `0` disables steady-state capping).
fn boot_frames() -> u64 {
    static FRAMES: OnceLock<u64> = OnceLock::new();
    *FRAMES.get_or_init(|| {
        std::env::var("VICTORY_PIPELINE_BOOT_FRAMES")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(180)
    })
}

/// Steady-state compute pipeline wait budget after [`boot_frames`] for
/// non-initialization, non-`scene_input` compute passes so new mid-gameplay
/// effect shaders (ragdoll, headlights, decals) compile asynchronously instead
/// of stalling `victory-submit` for 200-500 ms (`VICTORY_COMPUTE_LIVE_WAIT_MS`,
/// default `12 ms`; `0` keeps the full [`wait_budget`]).
fn compute_live_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_COMPUTE_LIVE_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(12);
        if millis == 0 {
            wait_budget()
        } else {
            Duration::from_millis(millis).min(wait_budget())
        }
    })
}

/// Steady-state screen-pass wait budget after [`boot_frames`] for non-`scene_input`
/// screen passes (`VICTORY_SCREEN_LIVE_WAIT_MS`, default `24 ms`; `0` keeps full
/// [`screen_budget`]).
fn screen_live_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_LIVE_WAIT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(24);
        if millis == 0 {
            screen_budget()
        } else {
            Duration::from_millis(millis).min(screen_budget())
        }
    })
}

fn effective_wait_slot_and_budget(
    screen: bool,
    raster: bool,
    scene_input: bool,
    frame: u64,
    boot: u64,
    compute_boot: Duration,
    compute_live: Duration,
    screen_boot: Duration,
    screen_live: Duration,
    raster_budget: Duration,
) -> (usize, Duration) {
    let live = boot > 0 && frame >= boot && !scene_input;
    if screen {
        (1usize, if live { screen_live } else { screen_boot })
    } else if raster {
        (2usize, raster_budget)
    } else {
        (0usize, if live { compute_live } else { compute_boot })
    }
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() || p.live_skipped() {
        return None;
    }
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    let first_use = !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed);
    if first_use {
        super::library::note_used(&p.key);
    }
    let age_at_request = p.made.get().is_none().then(|| p.created_at.elapsed().as_millis() as u64);
    if age_at_request.is_some() && !p.retry_waits() {
        start(p, REQUESTED);
        if p.required_initialization {
            // OnceLock waits for a worker already compiling this pipeline,
            // or compiles it here if workers have not taken it yet. The
            // ordinary shared frame budget cannot discard a one-time write.
            p.make();
        } else {
            wait(p, crate::frame::current());
        }
    }
    if p.made.get().is_none() && !p.reported_pending.swap(true, Ordering::Relaxed) {
        tracing::info!(
            frame = crate::frame::current(),
            pipeline = %p.key,
            shaders = ?p.shaders,
            screen = p.screen,
            scene_input = p.scene_input,
            age_at_request_ms = age_at_request.unwrap_or(0),
            queued = WAITING.load(Ordering::Relaxed),
            "requested pipeline still compiling after its wait budget; its draw or dispatch cannot run"
        );
    }
    if first_use && p.required_initialization {
        tracing::info!(frame = crate::frame::current(), shaders = ?p.shaders,
            ready = p.made.get().is_some_and(|made| made.is_some()),
            "persistent initialization pipeline resolved before its first dispatch");
    }
    p.made.get()?.as_ref()
}

/// Returns the host pipeline if already compiled; otherwise queues it on a
/// worker without blocking the caller so masked draws fall back to the plain
/// pipeline meanwhile (and marks it used for next-run library prewarm).
pub(crate) fn made_or_start(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() || p.live_skipped() {
        return None;
    }
    if !p.used.load(Ordering::Relaxed) && !p.used.swap(true, Ordering::Relaxed) {
        super::library::note_used(&p.key);
    }
    match p.made.get() {
        Some(made) => made.as_ref(),
        None => {
            start(p, REQUESTED);
            None
        }
    }
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() || p.live_skipped() {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it),
/// or if it is a confirmed opening-scene / bake producer.
pub(crate) fn early(p: &Arc<Pending>) {
    if p.left_out.is_some() || p.live_skipped() {
        return;
    }
    if !p.shaders.is_empty() && (p.scene_input || super::library::wanted_early(&p.key)) {
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, if p.scene_input { REQUESTED } else { EARLY });
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    let screen = p.screen && screens_first();
    let raster = !screen && p.graphics.is_some();
    let burst = crate::ui_burst_active();
    let c_live = if burst {
        compute_live_budget().max(Duration::from_millis(45))
    } else {
        compute_live_budget()
    };
    let s_live = if burst {
        screen_live_budget().max(Duration::from_millis(90))
    } else {
        screen_live_budget()
    };
    let r_budget = if burst {
        raster_wait_budget().max(Duration::from_millis(30))
    } else {
        raster_wait_budget()
    };
    let (slot, budget) = effective_wait_slot_and_budget(
        screen,
        raster,
        p.scene_input,
        frame,
        boot_frames(),
        wait_budget(),
        c_live,
        screen_budget(),
        s_live,
        r_budget,
    );
    if budget.is_zero() {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now): [0] compute, [1] screen, [2] raster.
    static SPENT: [Mutex<(u64, Duration)>; 3] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 3];
    let spent_of = &SPENT[slot];
    let shared = shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(held);
    let waited = started.elapsed().min(left);
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    /// Depth-only graphics pipelines (shadows / depth prepass): before general `early`.
    early_depth: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early_depth: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
        }
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else if p.early_depth {
            self.early_depth.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self
                .requested
                .pop_front()
                .or_else(|| unclaimed(&mut self.early_depth))
                .or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority || p.retry_waits() {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop(screens_only, slow_limit()) {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16. They run below the
/// title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    worker_count_for(asked, processors, false)
}

fn worker_count_for(asked: Option<usize>, processors: usize, limited_ram: bool) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None if limited_ram => (processors * 3 / 4).clamp(2, 8),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count_for(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
            crate::residency::limited_host_ram(),
        );
        tracing::info!(workers, "pipeline workers");
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        for i in 0..workers + screens {
            let screens_only = i >= workers;
            let spawned = std::thread::Builder::new()
                .name(format!("victory-pipelines-{i}"))
                .stack_size(victory_shader::emit::PIPELINE_STACK)
                .spawn(move || {
                    // Below the title's own threads (loading, recording),
                    // and the streaming one, which is below normal itself
                    // (`VICTORY_PIPELINE_LOWEST=0`: level with it, as before).
                    let lowest = !screens_only && std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
                    // SAFETY: a plain call on our own thread.
                    unsafe {
                        use windows::Win32::System::Threading::*;
                        let priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                        let _ = SetThreadPriority(GetCurrentThread(), priority);
                    }
                    crate::cores::keep_many_on_fast_cores("victory-pipelines");
                    loop {
                        let p = next(screens_only);
                        p.make();
                        if p.was_slow.load(Ordering::Relaxed) {
                            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            queue.slow_now -= 1;
                            AVAILABLE.notify_all();
                        }
                        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                            drained();
                        } else {
                            super::library::save(false);
                        }
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "no pipeline worker");
            } else {
                running = true;
            }
        }
        running
    })
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialization_producers_are_started_early_without_classifying_recurring_skinning() {
        let pending = |stage: &'static str, text: &[u8]| {
            // Real containers identify their stage. Keep the synthetic
            // containers distinct too: the shader factory deduplicates bytes.
            let data = [stage.as_bytes(), b":", text].concat();
            Pending::new(vec![super::super::shader(stage, &data)], None)
        };
        let name = b"CS_ComputeBlendshapeMappings";
        let p = pending("compute", name);
        assert!(p.required_initialization && p.scene_input && p.screen);
        assert!(!pending("pixel", name).required_initialization);
        assert!(!pending("compute", b"CS_PedStandardSkinning_0").required_initialization);
    }

    #[test]
    fn first_initialization_dispatch_waits_for_the_compiler_past_the_frame_budget() {
        let mut p = Pending::new(Vec::new(), None);
        p.required_initialization = true;
        // A worker has already claimed this pipeline, but its driver compile
        // has not finished. No real GPU or proprietary shader is needed.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);
        let entered = std::sync::Barrier::new(2);
        let (release, gate) = std::sync::mpsc::channel();
        let (returned, result) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let worker = p.clone();
            let worker_entered = &entered;
            scope.spawn(move || {
                worker.made.get_or_init(|| {
                    worker_entered.wait();
                    gate.recv().unwrap();
                    None
                });
            });
            entered.wait();
            scope.spawn(|| returned.send(ready(&p).is_some()).unwrap());
            // The default frame budget is 500 ms. The dispatch must still
            // be waiting after that budget, rather than returning pending.
            let early = result.recv_timeout(Duration::from_millis(650));
            release.send(()).unwrap();
            assert!(matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            assert!(!result.recv_timeout(Duration::from_secs(10)).unwrap());
        });
        assert!(p.made.get().is_some());
        assert!(!p.reported_pending.load(Ordering::Relaxed));
    }

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 16);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
        assert_eq!(worker_count_for(None, 8, true), 6);
        assert_eq!(worker_count_for(None, 16, true), 8);
        assert_eq!(worker_count_for(None, 24, true), 8);
        assert_eq!(worker_count_for(Some(12), 8, true), 12);
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }

    #[test]
    fn stage5_bvh_skinning_trace_and_bake_predicates() {
        let shader = |stage: &'static str, name: &[u8]| {
            vec![Arc::new(Shader {
                stage,
                hash: String::new(),
                container: name.to_vec(),
                hair: false,
                ambient: None,
                native_wave64: false,
                program: None,
                stock: OnceLock::new(),
                translated: OnceLock::new(),
                masked: false,
                masked_twin: OnceLock::new(),
            })]
        };
        // BVH-only skinning matches dead work, never picture skinning; hair VB
        // is skipped only when hair is disabled.
        assert!(bvh_only_skin(&shader("compute", b"CSComputeSkinningRigidVelocity_1c34db0a_Wrapped")));
        assert!(bvh_only_skin_with(false, &shader("compute", b"CSGenerateHairVB_00112233_Wrapped")));
        assert!(!bvh_only_skin_with(true, &shader("compute", b"CSGenerateHairVB_00112233_Wrapped")));
        assert!(!bvh_only_skin(&shader("compute", b"CS_PedStandardSkinning_3_00aa11bb_Wrapped")));
        assert!(!bvh_only_skin(&shader("compute", b"CS_PosOnlyLodSkinning_foo")));
        assert!(!bvh_only_skin(&shader("compute", b"computeclothSkinning")));

        // BVH-only ray traces & ray/shader binning match, never Voxels/Fallback or screen-space GI forms.
        assert!(bvh_only_trace(&shader("compute", b"CS_ScreenProbes_TraceRays_BVH_Wrapped")));
        assert!(bvh_only_trace(&shader("compute", b"CS_RaytraceVBuffer_Primary")));
        assert!(bvh_only_trace(&shader("compute", b"CS_ScreenProbes_EvaluateRayRequests_RayBinning_19e9e6fd")));
        assert!(bvh_only_trace(&shader("compute", b"CS_ScreenProbes_GenerateRayBins_66d8f8f6")));
        assert!(bvh_only_trace(&shader("compute", b"CS_ScreenProbes_GenerateShaderBins_f54cc70b")));
        assert!(bvh_only_trace(&shader("compute", b"CS_IrradianceCache_Shade_823aad37_Wrapped")));
        assert!(bvh_only_trace(&shader("compute", b"CS_IrradianceCache_ShadeSecondary_be14e72d")));
        assert!(bvh_only_trace(&shader("compute", b"CS_IrradianceCache_ShadeVerify_5a51983c")));
        assert!(bvh_only_trace(&shader("compute", b"CS_IrradianceCache_GenerateShaderBins_52e4d3db")));
        assert!(bvh_only_trace(&shader("compute", b"CS_IrradianceCache_ShadowTrace_WithFar")));
        assert!(!bvh_only_trace(&shader("compute", b"CS_ScreenProbes_TraceRays_Voxels")));
        assert!(!bvh_only_trace(&shader("compute", b"CS_ScreenProbes_TraceRays_Fallback")));
        assert!(!bvh_only_trace(&shader("compute", b"CS_RaytraceVBuffer_Voxels_RayBinning")));
        assert!(!bvh_only_trace(&shader("compute", b"CS_ScreenProbes_TemporalResolve_ReflectiveCaustics")));
        assert!(!bvh_only_trace(&shader("compute", b"CS_ScreenProbes_ResolveGBuffer_75aa1158")));
        assert!(!bvh_only_trace(&shader("compute", b"CS_IrradianceCache_ShadeCopy_655606bd")));
        assert!(!bvh_only_trace(&shader("compute", b"CS_GenerateShaderBins_Tiled_f41afb81")));

        // All decoration/face bake permutations match scene_input eagerly.
        assert!(scene_input(&shader("pixel", b"PS_DecorationBlend_0011")));
        assert!(scene_input(&shader("pixel", b"PS_BakeDecorations_skin")));
        assert!(!scene_input(&shader("compute", b"PS_DecorationBlend_0011")));
    }

    #[test]
    fn live_gameplay_caps_compute_and_screen_waits_after_boot() {
        let c_boot = Duration::from_millis(500);
        let c_live = Duration::from_millis(12);
        let s_boot = Duration::from_millis(10_000);
        let s_live = Duration::from_millis(24);
        let r = Duration::from_millis(4);
        // Boot frames keep full budgets.
        assert_eq!(effective_wait_slot_and_budget(false, false, false, 50, 180, c_boot, c_live, s_boot, s_live, r), (0, c_boot));
        assert_eq!(effective_wait_slot_and_budget(true, false, false, 50, 180, c_boot, c_live, s_boot, s_live, r), (1, s_boot));
        // Live steady-state caps ordinary compute & screen passes, preserving scene_input.
        assert_eq!(effective_wait_slot_and_budget(false, false, false, 200, 180, c_boot, c_live, s_boot, s_live, r), (0, c_live));
        assert_eq!(effective_wait_slot_and_budget(true, false, false, 200, 180, c_boot, c_live, s_boot, s_live, r), (1, s_live));
        assert_eq!(effective_wait_slot_and_budget(false, false, true, 200, 180, c_boot, c_live, s_boot, s_live, r), (0, c_boot));
        assert_eq!(effective_wait_slot_and_budget(false, true, false, 200, 180, c_boot, c_live, s_boot, s_live, r), (2, r));
        // boot=0 disables live capping.
        assert_eq!(effective_wait_slot_and_budget(false, false, false, 200, 0, c_boot, c_live, s_boot, s_live, r), (0, c_boot));
    }
}
