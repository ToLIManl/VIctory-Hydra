//! Host pipelines are made by workers, from the start on: every pipeline
//! the list of an earlier run names ([`listed`], `super::super::created`) and
//! every one the title creates is queued at once, and the title is kept at
//! its menu until the queue is empty ([`holding_input`]), with the count
//! reported to the panel and log ([`progress`]). Translating a shader and
//! the host driver's compile take from milliseconds to seconds each, and
//! the title draws with any of its 84,000 pipelines with no word before:
//! made at the first draw, each held the title's thread for its making
//! (one run: 1,050 first uses in 19 minutes of driving, 809 made by
//! title threads).
//!
//! A draw or dispatch whose pipeline is still not made (a first run has no
//! list, and the title creates its second batch 23 s before its world)
//! asks for it ahead of the queue and waits ([`ready`]).
//!
//! By default, a graphics pipeline made before any draw asked for it is
//! released as soon as it is made ([`Pending::make`]): what its making leaves
//! is its cached blob on disk (`super::super::blobs`), compiled if the host
//! had none or refused the one it had, and the first draw with it makes it
//! again from that blob, in milliseconds, on the thread that asks ([`claim`]).
//! Kept alive, each of the 95,000 held its own cache of the driver's code and
//! its SPIR-V in the host's memory for the whole run (11.7 GB resident in one
//! run, the size of the blobs on disk), for the few thousand a session draws
//! with. Previously drawn graphics pipelines (`drawn-pipelines.txt`) are kept
//! resident when `VICTORY_LS_KEEP_DRAWN_PIPELINES` is active (default ON when
//! `VICTORY_LS_PIPELINES=1`, OFF when `VICTORY_LS_PIPELINES=0`, overridable
//! via `=0`/`=1`), guarded by Windows commit headroom.
//!
//! A compute pipeline is kept from its making on, as the title holds its
//! own: it creates each of its few thousand before its world. They are the
//! slowest to make again from a blob, a thread that dispatches with one not
//! made makes it itself, and a dispatch dropped meanwhile loses what later
//! passes and frames read ([`Pending::lasting`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use super::super::Shader;
use super::super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    made: OnceLock<Option<HostPipeline>>,
    /// One build at a time so a memory-guard deferral leaves `made` unset.
    building: Mutex<()>,
    /// Until when (`crate::host::now_ms`) a compile put off for low PC memory
    /// is not tried again.
    retry_at: AtomicU64,
    /// What identifies it across runs (shader containers and state).
    key: String,
    /// The frame a draw or dispatch first asked for it in ([`ready`]).
    asked: AtomicU64,
    /// It was made with nothing asking for it and released
    /// ([`Pending::make`]): the title's creation of it queues it no more
    /// ([`queue`]), the first draw or dispatch with it does.
    warmed: AtomicBool,
    /// Why this pipeline is intentionally skipped (Victory's `left_out`,
    /// preserving `VICTORY_LEAVE_OUT`, `WATER_LIGHT`, `MOTION_BLUR`,
    /// `DeadRtPolicy`, `CS_RaytracingResolve`; NO AMD-only skips).
    left_out: Option<&'static str>,
    /// Draws and dispatches dropped while it was being made: how many, the
    /// first and the last frame ([`note_dropped`]).
    #[cfg(feature = "diagnostics")]
    dropped: Mutex<Option<(u64, u64, u64)>>,
    /// Distinct title frames where a budgeted wait skipped this non-lasting
    /// graphics/mesh pipeline while background workers compiled it. Caps at
    /// [`MAX_BUDGET_DROP_FRAMES`] (~4-5 s) so a 2.4 s driver PSO compile never
    /// freezes the draw thread on frame 2, while still guaranteeing eventual
    /// completion if workers are starved.
    dropped_frames: std::sync::atomic::AtomicU32,
    /// Last frame number that incremented `dropped_frames` (so multiple draws
    /// of the same PSO in one frame count as 1 frame).
    last_drop_frame: AtomicU64,
    /// The quad mask variant of this one's pipeline ([`Pending::quad_of`]),
    /// made with its graphics state.
    base: Option<Arc<Pending>>,
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

const RETRY_AFTER_MS: u64 = 1000;

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let key = key_of(
            shaders.iter().map(|s| (s.stage, s.hash.as_str())),
            graphics.as_deref(),
        );
        let left_out = super::left_out(&shaders, super::DeadRtPolicy::current());
        Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            building: Mutex::new(()),
            retry_at: AtomicU64::new(0),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            left_out,
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_frames: std::sync::atomic::AtomicU32::new(0),
            last_drop_frame: AtomicU64::new(u64::MAX),
            base: None,
        }
    }

    /// What the quad mask variant of `base`'s host pipeline is made from
    /// (`super::super::host_pipeline_masked`): replaces the pixel shader with
    /// `Shader::masked()` and shares `base`'s graphics state under the masked
    /// pipeline's own key.
    pub(crate) fn quad_of(base: &Arc<Pending>) -> Option<Pending> {
        let ps = base.shaders.iter().position(|s| s.stage == "pixel")?;
        let mut shaders = base.shaders.clone();
        shaders[ps] = shaders[ps].masked();
        let graphics = base.graphics.as_deref().map(|g| Box::new(g.clone()));
        let key = key_of(
            shaders.iter().map(|s| (s.stage, s.hash.as_str())),
            graphics.as_deref(),
        );
        let left_out = super::left_out(&shaders, super::DeadRtPolicy::current());
        Some(Pending {
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            made: OnceLock::new(),
            building: Mutex::new(()),
            retry_at: AtomicU64::new(0),
            key,
            asked: AtomicU64::new(u64::MAX),
            warmed: AtomicBool::new(false),
            left_out,
            #[cfg(feature = "diagnostics")]
            dropped: Mutex::new(None),
            dropped_frames: std::sync::atomic::AtomicU32::new(0),
            last_drop_frame: AtomicU64::new(u64::MAX),
            base: Some(base.clone()),
        })
    }

    /// What identifies it across runs ([`key_of`]).
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    fn retry_waits(&self) -> bool {
        let at = self.retry_at.load(Ordering::Relaxed);
        at != 0 && crate::host::now_ms() < at
    }

    fn defer(&self) {
        static SAID: AtomicU64 = AtomicU64::new(0);
        let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n.is_power_of_two() {
            tracing::warn!(
                shaders = ?self.shaders,
                so_far = n,
                "host pipeline not made: the PC is short of memory (memory guard); it is tried again {RETRY_AFTER_MS} ms later"
            );
        }
        self.retry_at
            .store(crate::host::now_ms() + RETRY_AFTER_MS, Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
    }

    /// Makes the host pipeline, and keeps it if it is a compute pipeline,
    /// if a draw has asked for it or if it cannot be made (which is kept
    /// as the answer); a graphics pipeline nothing has asked for is
    /// released, its blob on disk, and stands as not queued again. That
    /// choice is made under the queue's lock, where a first ask queues it
    /// ([`start`]): an ask before the choice is seen by it, and one after
    /// finds the pipeline not queued.
    fn make(&self) {
        {
            let _one = self.building.lock().unwrap_or_else(|e| e.into_inner());
            if self.made.get().is_some() {
                return;
            }
            if let Some(why) = self.left_out {
                tracing::info!(pipeline = %self.key, reason = why, "pipeline: left out");
                let _ = self.made.set(None);
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            let graphics_ref = self
                .graphics
                .as_deref()
                .or_else(|| self.base.as_deref().and_then(|b| b.graphics.as_deref()));
            let host = || {
                match catch_unwind(AssertUnwindSafe(|| {
                    HostPipeline::new(&self.shaders, graphics_ref)
                })) {
                    Ok(made) => made,
                    Err(_) => {
                        tracing::warn!(shaders = ?self.shaders, "host pipeline build panicked");
                        None
                    }
                }
            };
            // A graphics pipeline nothing has asked for is made only for its
            // blob (released below), so not at all when its blob is there
            // already (`super::super::blobs::unless_on_disk`): at a start after
            // the first, the listed ones were all read and created from their
            // blobs and released again, 102,687 in 43 to 47 s of the menu's
            // hold (two runs: 17 GB of blobs read). A draw asking for it
            // since makes it now; one asking later finds it released.
            // In resident mode an existing blob must still become a live D3D12
            // object during warmup, including for a quad-mask variant. Graphics
            // pipelines that draws asked for in earlier runs (`drawn-pipelines.txt`)
            // are also kept resident unless opted out or Windows commit headroom is low.
            let compute = self.computes();
            let keep_drawn = !compute && keep_drawn_pipeline(&self.key);
            let keep_resident = compute || keep_graphics_pipelines() || keep_drawn;
            let warming = self.needs_blob_only(keep_resident);
            crate::memguard::take_deferred();
            let (mut made, passed) = super::super::blobs::unless_on_disk(warming, host);
            if passed {
                if self.release_if_unasked(keep_resident) {
                    let (lock, done) = &DONE;
                    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                    done.notify_all();
                    return;
                }
                crate::memguard::take_deferred();
                made = host();
            }
            let deferred = crate::memguard::take_deferred();
            if deferred && made.is_none() {
                self.defer();
                let (lock, done) = &DONE;
                let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
                done.notify_all();
                return;
            }
            if keep_drawn && made.is_some() {
                KEPT_DRAWN.fetch_add(1, Ordering::Relaxed);
            }
            if made.is_none() || !self.release_if_unasked(keep_resident) {
                let kept = if compute {
                    &KEPT_COMPUTE
                } else {
                    &KEPT_FOR_DRAWS
                };
                let prev = kept.fetch_add(u64::from(made.is_some()), Ordering::Relaxed);
                if keep_drawn
                    && made.is_some()
                    && (prev + 1).is_multiple_of(DRAWN_COMMIT_CHECK_STRIDE)
                {
                    refresh_drawn_commit_guard();
                }
                let _ = self.made.set(made);
            } else {
                RELEASED.fetch_add(1, Ordering::Relaxed);
                drop(made);
            }
        }
        {
            let (lock, done) = &DONE;
            let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
            done.notify_all();
        }
        #[cfg(feature = "diagnostics")]
        if let Some((count, first, last)) = self
            .dropped
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            tracing::debug!(
                count,
                first,
                last,
                shaders = %self.named(),
                "pipeline: made after draws or dispatches with it were dropped while it was being made"
            );
        }
    }

    /// Leaves a disk-warmed pipeline available to be queued by its first
    /// draw. An ask racing the warmup observes this change under `QUEUE`.
    pub(super) fn release_if_unasked(&self, keep_resident: bool) -> bool {
        if keep_resident {
            return false;
        }
        let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if self.asked.load(Ordering::Relaxed) != u64::MAX {
            return false;
        }
        self.warmed.store(true, Ordering::Relaxed);
        self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        true
    }

    pub(super) fn needs_blob_only(&self, keep_resident: bool) -> bool {
        !keep_resident && self.asked.load(Ordering::Relaxed) == u64::MAX
    }

    /// Whether it is a compute pipeline.
    pub(crate) fn computes(&self) -> bool {
        matches!(self.shaders.as_slice(), [only] if only.stage == "compute")
    }

    /// Whether what a draw or dispatch with it would have written can be
    /// lost for good when it is dropped ([`wait_lasting`]): a dispatch's
    /// results are read by later passes and frames, and the title's
    /// decoration bake / LUT integration passes draw once while it loads.
    ///
    /// **CRITICAL**: `wait_budgeted` (`VICTORY_LS_PIPELINE_WAIT_MS`) is
    /// strictly restricted to `!p.lasting()` so compute PSOs and all 12+1
    /// `BAKE_PIXEL_SHADERS` ALWAYS wait without dropping!
    pub(crate) fn lasting(&self) -> bool {
        self.computes()
            || self
                .shaders
                .iter()
                .any(|s| crate::draw::BAKE_PIXEL_SHADERS.contains(&s.hash.as_str()))
    }

    /// Its shaders with the title's names for them, from their containers
    /// (diagnostics).
    #[cfg(feature = "diagnostics")]
    fn named(&self) -> String {
        let named: Vec<String> = self
            .shaders
            .iter()
            .map(|s| format!("{} {} {}", s.stage, s.hash, entry_name(&s.container).unwrap_or("?")))
            .collect();
        named.join(", ")
    }
}

/// What identifies a title pipeline across runs: its shaders, by stage and
/// container hash, and all its graphics state holds.
pub(crate) fn key_of<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    graphics: Option<&GraphicsState>,
) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(graphics.map(|g| g.describe()).unwrap_or_default().as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

/// The title's name of a shader (`PS_<name>_<hash>_Wrapped`), as its
/// container holds it (diagnostics).
#[cfg(feature = "diagnostics")]
fn entry_name(container: &[u8]) -> Option<&str> {
    const END: &[u8] = b"_Wrapped";
    let end = container.windows(END.len()).position(|w| w == END)? + END.len();
    let start = container[..end]
        .iter()
        .rposition(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
        .map_or(0, |i| i + 1);
    std::str::from_utf8(&container[start..end]).ok()
}

/// A draw or dispatch with `p` was dropped while it was being made
/// (diagnostics): its first such drop is said at once, with the shaders'
/// names; how many there were, and in which frames, when it is made.
#[cfg(feature = "diagnostics")]
#[allow(dead_code)]
pub(crate) fn note_dropped(p: &Pending) {
    let frame = crate::frame::current();
    let mut dropped = p.dropped.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((count, _, last)) = dropped.as_mut() {
        *count += 1;
        *last = frame;
        return;
    }
    *dropped = Some((1, frame, frame));
    drop(dropped);
    tracing::debug!(
        frame,
        lasting = p.lasting(),
        shaders = %p.named(),
        "pipeline: a draw or dispatch dropped while it is being made (the first with this pipeline)"
    );
}

/// Why a pipeline has no host pipeline (diagnostics): left out on purpose,
/// its shaders that do not translate, else "refused" or "being made";
/// `None` if it has one.
#[cfg(feature = "diagnostics")]
pub(crate) fn missing(p: &Pending) -> Option<String> {
    if let Some(why) = p.left_out {
        return Some(format!("left out on purpose: {why}"));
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

/// Draws and dispatches asked of pipelines left out on purpose since the
/// last call.
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn take_left_out() -> u64 {
    LEFT_OUT.swap(0, Ordering::Relaxed)
}

/// Graphics pipelines kept for draws (including those retained at warmup),
/// compute pipelines (all kept), and the graphics pipelines released as soon
/// as made because nothing had asked ([`Pending::make`]).
static KEPT_FOR_DRAWS: AtomicU64 = AtomicU64::new(0);
static KEPT_COMPUTE: AtomicU64 = AtomicU64::new(0);
static RELEASED: AtomicU64 = AtomicU64::new(0);
/// Of [`KEPT_FOR_DRAWS`]: kept from their making on because a draw of an
/// earlier run asked for them ([`drawn_before`]).
static KEPT_DRAWN: AtomicU64 = AtomicU64::new(0);

static KEEP_GRAPHICS_PIPELINES: OnceLock<bool> = OnceLock::new();

// The resident gameplay run reached about 65 GiB of process private commit.
// Warn about comparable workloads at startup without imposing a hard limit.
const STARTUP_COMMIT_HEADROOM_BYTES: u64 = 64 << 30;
const LOW_COMMIT_HEADROOM_BYTES: u64 = 8 << 30;
/// Stop retaining additional previously-drawn graphics pipelines once Windows
/// commit headroom drops below 4 GiB so 16-32 GiB PCs cannot OOM.
const DRAWN_LOW_COMMIT_HEADROOM_BYTES: u64 = 4 << 30;
const DRAWN_COMMIT_CHECK_STRIDE: u64 = 64;
const COMMIT_SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

static DRAWN_COMMIT_LOW: AtomicBool = AtomicBool::new(false);
static DRAWN_COMMIT_WARNED: AtomicBool = AtomicBool::new(false);

/// Pure parser for `VICTORY_LS_KEEP_DRAWN_PIPELINES`:
/// defaults ON when `VICTORY_LS_PIPELINES=1`, OFF when `VICTORY_LS_PIPELINES=0`,
/// and explicitly overridable via `=0`/`off`/`false`/`no` or `=1`/`on`/`true`/`yes`.
fn parse_keep_drawn_pipelines(value: Option<&str>, ls_pipelines_on: bool) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => true,
        Some("0" | "off" | "false" | "no") => false,
        _ => ls_pipelines_on,
    }
}

fn keep_drawn_pipelines_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        if preload_enabled() {
            return false;
        }
        let raw = std::env::var("VICTORY_LS_KEEP_DRAWN_PIPELINES")
            .ok()
            .or_else(|| std::env::var("VICTORY_LS_KEEP_DRAWN").ok());
        parse_keep_drawn_pipelines(raw.as_deref(), victory_core::larp_bus::ls_pipelines_on())
    })
}

fn keep_drawn_only_mode() -> bool {
    keep_drawn_pipelines_enabled() && !keep_graphics_pipelines() && !preload_enabled()
}

fn drawn_commit_headroom_low(headroom_bytes: u64) -> bool {
    headroom_bytes < DRAWN_LOW_COMMIT_HEADROOM_BYTES
}

fn refresh_drawn_commit_guard() {
    if DRAWN_COMMIT_LOW.load(Ordering::Relaxed) {
        return;
    }
    if let Some(commit) = SystemCommit::sample()
        && drawn_commit_headroom_low(commit.headroom())
    {
        DRAWN_COMMIT_LOW.store(true, Ordering::Relaxed);
        if !DRAWN_COMMIT_WARNED.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                used_mib = commit.used >> 20,
                limit_mib = commit.limit >> 20,
                headroom_mib = commit.headroom() >> 20,
                floor_mib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 20,
                "pipelines: Windows commit headroom fell below 4 GiB; pausing drawn-pipeline retention to avoid OOM"
            );
        }
    }
}

fn drawn_before(key: &str) -> bool {
    static DRAWN: OnceLock<HashSet<String>> = OnceLock::new();
    DRAWN
        .get_or_init(|| {
            refresh_drawn_commit_guard();
            let drawn = super::super::created::drawn();
            tracing::info!(
                count = drawn.len(),
                "pipelines: graphics pipelines draws asked for in earlier runs are kept resident (VICTORY_LS_KEEP_DRAWN_PIPELINES=0 to disable)"
            );
            drawn
        })
        .contains(key)
}

fn keep_drawn_pipeline(key: &str) -> bool {
    keep_drawn_pipelines_enabled()
        && !DRAWN_COMMIT_LOW.load(Ordering::Relaxed)
        && drawn_before(key)
}

/// Sets the startup policy before any host pipelines are created.
#[allow(dead_code)]
pub(crate) fn configure_graphics_pipeline_residency(keep: bool) {
    if KEEP_GRAPHICS_PIPELINES.set(keep).is_ok() {
        tracing::info!(keep_graphics_pipelines = keep, "pipelines: graphics pipeline residency");
        if keep {
            if let Some(commit) = SystemCommit::sample() {
                commit.report(STARTUP_COMMIT_HEADROOM_BYTES, "startup");
            } else {
                tracing::warn!("resident graphics pipelines: could not read Windows system commit");
            }
        }
    }
}

fn keep_graphics_pipelines() -> bool {
    KEEP_GRAPHICS_PIPELINES.get().copied().unwrap_or(false)
}

struct SystemCommit {
    used: u64,
    limit: u64,
}

impl SystemCommit {
    fn sample() -> Option<Self> {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetPerformanceInfo, PERFORMANCE_INFORMATION,
        };
        let size = size_of::<PERFORMANCE_INFORMATION>() as u32;
        let mut info = PERFORMANCE_INFORMATION {
            cb: size,
            // SAFETY: PERFORMANCE_INFORMATION is a plain Win32 POD struct.
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: the buffer and its size describe a writable PERFORMANCE_INFORMATION.
        if unsafe { K32GetPerformanceInfo(&mut info, size) } == 0
            || info.PageSize == 0
            || info.CommitLimit == 0
        {
            return None;
        }
        Some(Self {
            used: (info.CommitTotal as u64).saturating_mul(info.PageSize as u64),
            limit: (info.CommitLimit as u64).saturating_mul(info.PageSize as u64),
        })
    }

    fn headroom(&self) -> u64 {
        self.limit.saturating_sub(self.used)
    }

    fn report(&self, threshold: u64, phase: &str) {
        let used_mib = self.used >> 20;
        let limit_mib = self.limit >> 20;
        let headroom_mib = self.headroom() >> 20;
        if self.headroom() < threshold {
            tracing::warn!(
                phase,
                used_mib,
                limit_mib,
                headroom_mib,
                warning_below_mib = threshold >> 20,
                "resident graphics pipelines: Windows commit headroom is low. Close other apps, check the Windows page file, or disable pipeline retention and restart."
            );
        } else {
            tracing::info!(
                phase,
                used_mib,
                limit_mib,
                headroom_mib,
                "resident graphics pipelines: Windows system commit"
            );
        }
    }
}

/// Emits the §10 startup summary for S12 (`VICTORY_LS_PIPELINES`) once.
fn log_startup_once() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let keep_drawn = keep_drawn_pipelines_enabled();
        let hold_priority = if raise_in_hold() { "normal" } else { "below" };
        let wait_ms = pipeline_wait_budget().map_or(0, |d| d.as_millis() as u64);
        let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
        let ram_gib = total_ram_gib();
        let (steady, held) = resolved_worker_counts(logical, ram_gib);
        tracing::info!(
            keep_drawn,
            hold_priority,
            wait_budget_ms = wait_ms,
            steady_workers = steady,
            hold_workers = held,
            commit_floor_gib = DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 30,
            "VICTORY_LS_PIPELINES on: keep_drawn={keep_drawn} hold_priority={hold_priority} workers={steady}/{held} wait_budget_ms={wait_ms} commit_floor_gib={}",
            DRAWN_LOW_COMMIT_HEADROOM_BYTES >> 30,
        );
    });
}

/// Signalled whenever a worker has made a pipeline.
static DONE: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Waiting allowed per title frame, over all threads.
const WAIT_BUDGET: Duration = Duration::from_millis(500);

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// Marks `p` as first asked in `frame` and notes it for `drawn-pipelines.txt`
/// / `quad-pipelines.txt`.
fn note_first_ask(p: &Pending, frame: u64) {
    if p.asked.load(Ordering::Relaxed) == u64::MAX
        && p.asked
            .compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        if let Some(base) = &p.base {
            // The next start makes the variant with its pipeline ([`listed`]).
            super::super::created::note_quad(&base.key);
        }
        if !p.computes() {
            // The next start keeps it resident once made ([`drawn_before`]).
            super::super::created::note_drawn(&p.key);
        }
    }
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() {
        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    let frame = crate::frame::current();
    note_first_ask(p, frame);
    if p.made.get().is_none() && !p.retry_waits() {
        start(p, REQUESTED);
        match budgeted_wait(
            p.lasting(),
            p.base.is_some(),
            p.dropped_frames.load(Ordering::Relaxed),
            pipeline_wait_budget(),
            super::super::quad_base_fallback_on(),
        ) {
            BudgetedWait::SkipQuadVariant => {
                // `quad_mask` variant: `draw::State::quad_pipeline` seamlessly falls
                // back to the already-compiled `base` pipeline while workers compile
                // this variant in the background. Spend 0 ms of the frame's wait
                // budget so normal pipelines keep the full budget.
            }
            BudgetedWait::Wait(budget) => {
                wait_budgeted(p, frame, budget);
                if p.made.get().is_none()
                    && p.last_drop_frame.swap(frame, Ordering::Relaxed) != frame
                {
                    p.dropped_frames.fetch_add(1, Ordering::Relaxed);
                }
            }
            BudgetedWait::DefaultPath => {
                if waits_for_all() {
                    wait_for(p, frame);
                } else {
                    wait(p, frame);
                    if p.made.get().is_none()
                        && p.lasting()
                        && p.asked.load(Ordering::Relaxed) == frame
                    {
                        wait_lasting(p, frame);
                    }
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        if p.made.get().is_none() {
            note_dropped(p);
        }
    }
    p.made.get()?.as_ref()
}

/// Maximum distinct frames a non-lasting graphics/mesh pipeline may be skipped
/// while background workers compile it under `VICTORY_LS_PIPELINE_WAIT_MS`
/// (~4-5 s at 25-30 FPS, covering even rare 2.4 s NVIDIA driver PSO compiles
/// without stalling the draw thread). Compute pipelines and `BAKE_PIXEL_SHADERS`
/// (`p.lasting() == true`) NEVER enter this path.
const MAX_BUDGET_DROP_FRAMES: u32 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BudgetedWait {
    SkipQuadVariant,
    Wait(Duration),
    DefaultPath,
}

fn budgeted_wait(
    lasting: bool,
    is_quad_variant: bool,
    dropped_frames: u32,
    budget: Option<Duration>,
    allow_quad_skip: bool,
) -> BudgetedWait {
    match budget {
        Some(_) if allow_quad_skip && !lasting && is_quad_variant => BudgetedWait::SkipQuadVariant,
        Some(d) if !lasting && dropped_frames < MAX_BUDGET_DROP_FRAMES => BudgetedWait::Wait(d),
        _ => BudgetedWait::DefaultPath,
    }
}

/// The host pipeline if it is made; otherwise queues it (on first use) and
/// returns `None` at once, for a draw that has another pipeline to fall back
/// on meanwhile (`host_pipeline_masked`, `nvidia_override`).
pub(crate) fn made_or_start(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() {
        return None;
    }
    let frame = crate::frame::current();
    note_first_ask(p, frame);
    match p.made.get() {
        Some(made) => made.as_ref(),
        None => {
            if !p.retry_waits() {
                start(p, REQUESTED);
            }
            None
        }
    }
}

/// Makes `p` on this thread if it is not made yet (for the RT structure
/// builder); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

fn parse_wait_budget(raw: Option<&str>) -> Option<Duration> {
    let ms = raw?.trim().parse::<u64>().ok()?;
    (ms > 0).then(|| Duration::from_millis(ms))
}

fn parse_wait_budget_env(primary: Option<&str>, fallback: Option<&str>) -> Option<Duration> {
    match primary {
        Some(raw) if !raw.trim().is_empty() => parse_wait_budget(Some(raw)),
        _ => parse_wait_budget(fallback),
    }
}

/// Opt-in per-frame wait budget (`VICTORY_LS_PIPELINE_WAIT_MS=<ms>`, falling
/// back to `VICTORY_PIPELINE_WAIT_MS=<ms>`) for non-lasting graphics/mesh
/// pipelines. Unset or `0` keeps the default unbounded wait path.
fn pipeline_wait_budget() -> Option<Duration> {
    static BUDGET: OnceLock<Option<Duration>> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let primary = std::env::var("VICTORY_LS_PIPELINE_WAIT_MS").ok();
        let fallback = std::env::var("VICTORY_PIPELINE_WAIT_MS").ok();
        let budget = parse_wait_budget_env(primary.as_deref(), fallback.as_deref());
        if let Some(d) = budget {
            tracing::info!(
                budget_ms = d.as_millis() as u64,
                max_drop_frames = MAX_BUDGET_DROP_FRAMES,
                "pipelines: non-lasting graphics/mesh pipelines use per-frame wait budget (VICTORY_LS_PIPELINE_WAIT_MS)"
            );
        }
        budget
    })
}

/// Whether a draw or dispatch whose pipeline is being made waits for it,
/// however long that takes: nothing is dropped for a pipeline that is
/// being made. On where the title's watchdog can be fed
/// ([`feed_watchdog_at`]) or is quieted by `quiet_title_watchdog`
/// (default unless `VICTORY_TITLE_WATCHDOG=1`); otherwise the frame's
/// budget ([`wait`]) and the waits past it ([`wait_lasting`]).
fn waits_for_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let quieted = std::env::var_os("VICTORY_TITLE_WATCHDOG").is_none_or(|v| v != "1");
        let on = HEARTBEAT.load(Ordering::Relaxed) != 0 || quieted;
        tracing::info!(
            on,
            heartbeat_known = HEARTBEAT.load(Ordering::Relaxed) != 0,
            watchdog_quieted = quieted,
            "pipelines: draws and dispatches wait for every pipeline being made, however long"
        );
        on
    })
}

/// The title's watchdog heartbeat (0: not known for this build).
static HEARTBEAT: AtomicUsize = AtomicUsize::new(0);

/// The title's watchdog heartbeat is at `at` (`victory_loader::larp_hooks`).
pub(crate) fn feed_watchdog_at(at: usize) {
    HEARTBEAT.store(at, Ordering::Relaxed);
    feeder();
}

/// Whether the watchdog is fed for the whole run and not only while a title
/// thread waits for a pipeline (GPU-based validation).
fn feeds_always() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_D3D12_DEBUG").is_some()
            && std::env::var_os("VICTORY_D3D12_GBV").is_some()
    })
}

/// Title threads waiting in [`wait_for`] now.
static IN_WAIT: AtomicU64 = AtomicU64::new(0);

/// A stretch of time in which title threads waited for pipelines
/// ([`wait_for`]), from the first wait to the last one's end with less
/// than a second between waits.
struct Episode {
    began: Instant,
    frame: u64,
    /// Blob loads and compiles so far when it began, and those made by
    /// title threads ([`MADE_HERE`]).
    made: u64,
    here: u64,
    waits: u64,
    longest: Duration,
    /// When the last wait ended (`None` while one is under way).
    ended: Option<Instant>,
    /// When it was last said while under way ([`tell_episode`]).
    told: Option<Instant>,
}

static EPISODE: Mutex<Option<Episode>> = Mutex::new(None);

/// Blob loads and compiles so far.
fn made_so_far() -> u64 {
    super::super::blobs::MADE.load(Ordering::Relaxed)
        + super::super::blobs::LOADED.load(Ordering::Relaxed)
}

/// Episodes under a second, and their milliseconds (said in the
/// "host pipelines: all made" line).
static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` until it is made: on this thread if no worker has taken
/// it, else until the worker is done. The watchdog is fed meanwhile
/// ([`feeder`]).
fn wait_for(p: &Arc<Pending>, frame: u64) {
    feeder();
    if IN_WAIT.fetch_add(1, Ordering::Relaxed) == 0 {
        let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
        match episode.as_mut() {
            Some(e) => e.ended = None,
            None => {
                *episode = Some(Episode {
                    began: Instant::now(),
                    frame,
                    made: made_so_far(),
                    here: MADE_HERE.load(Ordering::Relaxed),
                    waits: 0,
                    longest: Duration::ZERO,
                    ended: None,
                    told: None,
                })
            }
        }
    }
    let started = Instant::now();
    let here = claim(p);
    if here {
        make_here(p);
    } else {
        let (lock, done) = &DONE;
        let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut said = Duration::from_secs(60);
        while p.made.get().is_none() && !p.retry_waits() {
            held = done
                .wait_timeout(held, Duration::from_secs(1))
                .unwrap_or_else(|e| e.into_inner())
                .0;
            if started.elapsed() >= said {
                said *= 2;
                tracing::warn!(
                    s = started.elapsed().as_secs(),
                    being_made = waiting(),
                    shaders = ?p.shaders,
                    "pipeline: a draw or dispatch is still waiting for it"
                );
            }
        }
    }
    let waited = started.elapsed();
    victory_core::larp_bus::spike_attr::add_pipe_wait_us(waited.as_micros() as u64);
    if long_in_play(waited, holding_input()) {
        // Said for the first 16 and then at each power of two: which pipeline
        // a frame of the world stood for, and whether this thread made it.
        static SAID: AtomicU64 = AtomicU64::new(0);
        let nth = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if nth <= 16 || nth.is_power_of_two() {
            tracing::info!(
                ms = waited.as_millis() as u64,
                key = %p.key,
                made_by_this_thread = here,
                compute = p.computes(),
                lasting = p.lasting(),
                shaders = ?p.shaders,
                nth,
                "pipeline: a draw or dispatch waited for its pipeline in play"
            );
        }
    }
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(e) = episode.as_mut() {
        e.waits += 1;
        e.longest = e.longest.max(waited);
        if IN_WAIT.fetch_sub(1, Ordering::Relaxed) == 1 {
            e.ended = Some(Instant::now());
        }
    } else {
        IN_WAIT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A wait for a pipeline long enough to be seen as a hitch.
const LONG_WAIT: Duration = Duration::from_millis(250);

/// Whether a wait of `waited` is said in the log ([`wait_for`]): a long one
/// once the title has its input (while it is held at its menu every draw
/// waits for the pipelines being made, and the count across the top says so).
fn long_in_play(waited: Duration, holding: bool) -> bool {
    !holding && waited >= LONG_WAIT
}

/// Ends the episode if no wait is under way and the last ended a second
/// ago or more: said in a line if it took a second or more.
fn end_episode() {
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_ref() else { return };
    let Some(ended) = e.ended else { return };
    if IN_WAIT.load(Ordering::Relaxed) != 0 || ended.elapsed() < Duration::from_secs(1) {
        return;
    }
    let took = ended.duration_since(e.began);
    if took >= Duration::from_secs(1) {
        tracing::debug!(
            frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
            first_frame = e.frame,
            s = format_args!("{:.1}", took.as_secs_f64()),
            pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
            waits = e.waits,
            longest_s = format_args!("{:.1}", e.longest.as_secs_f64()),
            still_being_made = waiting(),
            "pipelines: title threads waited for pipelines being made"
        );
    } else {
        SHORT[0].fetch_add(1, Ordering::Relaxed);
        SHORT[1].fetch_add(took.as_millis() as u64, Ordering::Relaxed);
    }
    *episode = None;
}

/// Says an episode under way every 30 s.
fn tell_episode() {
    const EVERY: Duration = Duration::from_secs(30);
    let mut episode = EPISODE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(e) = episode.as_mut() else { return };
    if e.told.unwrap_or(e.began).elapsed() < EVERY {
        return;
    }
    e.told = Some(Instant::now());
    let workers = WORKERS.load(Ordering::Relaxed);
    let busy = BUSY.load(Ordering::Relaxed);
    tracing::debug!(
        s = e.began.elapsed().as_secs(),
        first_frame = e.frame,
        frames_begun_meanwhile = crate::frame::current().saturating_sub(e.frame),
        pipelines_made_meanwhile = made_so_far().saturating_sub(e.made),
        made_by_title_threads = MADE_HERE.load(Ordering::Relaxed).saturating_sub(e.here),
        waits_ended = e.waits,
        title_threads_waiting = IN_WAIT.load(Ordering::Relaxed),
        title_threads_making = HERE_NOW.load(Ordering::Relaxed),
        workers_making = busy,
        workers_idle = workers.saturating_sub(busy),
        being_made = waiting(),
        "pipelines: title threads are waiting for pipelines being made (every 30 s while it lasts)"
    );
}

/// Starts, once, the thread that feeds the title's watchdog twice a second
/// while pipelines are queued or being made ([`WAITING`]) or a title thread
/// waits for one, or all the time ([`feeds_always`]), and ends the wait
/// episodes ([`end_episode`]).
fn feeder() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("victory-watchdog-feed".into())
            .spawn(|| {
                let mut fed = false;
                loop {
                    std::thread::sleep(Duration::from_millis(500));
                    let at = HEARTBEAT.load(Ordering::Relaxed);
                    if at != 0
                        && (WAITING.load(Ordering::Relaxed) != 0
                            || IN_WAIT.load(Ordering::Relaxed) != 0
                            || AT_PHASES.load(Ordering::Relaxed)
                            || feeds_always())
                    {
                        // SAFETY: the heartbeat of this build of the title
                        // (`victory_loader::larp_hooks`), an aligned 8-byte
                        // value in its writable mapped `.data`.
                        unsafe { (*(at as *const AtomicU64)).fetch_add(1, Ordering::Relaxed) };
                        FEEDS.fetch_add(1, Ordering::Relaxed);
                        if !fed {
                            fed = true;
                            if feeds_always() {
                                tracing::info!(
                                    "title's watchdog: fed for the whole run (GPU-based validation is on)"
                                );
                            } else {
                                tracing::info!(
                                    "title's watchdog: fed while pipelines are being made"
                                );
                            }
                        }
                    }
                    end_episode();
                    tell_episode();
                }
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "title's watchdog: no thread to feed it");
        }
    });
}

/// Times the watchdog was fed ([`feeder`]).
static FEEDS: AtomicU64 = AtomicU64::new(0);

/// Bank of extra wait budget for one-time lasting draws/dispatches.
const LASTING_BANK: Duration = Duration::from_secs(8);

/// Puts `p`, asked for and not taken by a worker yet, at the front of the queue.
fn bump(p: &Arc<Pending>) {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if p.queue_state.load(Ordering::Relaxed) == REQUESTED {
        queue.requested.push_front(p.clone());
    }
}

/// Takes `p` from the queue for the calling thread to make, if it is queued
/// and no worker has taken it ([`Queue::pop`] passes it over then); whether
/// it did.
fn claim(p: &Pending) -> bool {
    let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    let state = p.queue_state.load(Ordering::Relaxed);
    if state != QUEUED && state != REQUESTED {
        return false;
    }
    p.queue_state.store(MAKING, Ordering::Relaxed);
    true
}

/// Makes `p` on this thread ([`claim`]ed): counted as a worker counts it,
/// and the last one made says the queue ran out as a worker would.
fn make_here(p: &Pending) {
    HERE_NOW.fetch_add(1, Ordering::Relaxed);
    p.make();
    HERE_NOW.fetch_sub(1, Ordering::Relaxed);
    MADE_HERE.fetch_add(1, Ordering::Relaxed);
    finished();
}

/// Pipelines made by the title's threads that waited for them ([`claim`]).
static MADE_HERE: AtomicU64 = AtomicU64::new(0);
/// Title threads making a pipeline now ([`make_here`]), workers making one
/// now, and workers started ([`workers`]).
static HERE_NOW: AtomicU64 = AtomicU64::new(0);
static BUSY: AtomicU64 = AtomicU64::new(0);
static WORKERS: AtomicU64 = AtomicU64::new(0);

/// What all of a frame's waits past its budget may take ([`wait_lasting`]).
const LASTING_FRAME: Duration = Duration::from_secs(4);

/// Waits on for `p` after the frame's budget ([`wait`]) when what its draw
/// or dispatch writes would be lost for good: up to [`LASTING_FRAME`] for
/// all of a frame's such waits together, and what is banked
/// ([`LASTING_BANK`]), so no frame is held anywhere near the title's watchdog.
fn wait_lasting(p: &Arc<Pending>, frame: u64) {
    struct Spent {
        frame: u64,
        frame_spent: Duration,
        bank: Option<(Duration, Instant)>,
    }
    static SPENT: Mutex<Spent> = Mutex::new(Spent {
        frame: u64::MAX,
        frame_spent: Duration::ZERO,
        bank: None,
    });
    let left = {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame != frame {
            (spent.frame, spent.frame_spent) = (frame, Duration::ZERO);
        }
        let now = Instant::now();
        let (banked, at) = spent.bank.unwrap_or((LASTING_BANK, now));
        let room = (banked + now.duration_since(at) / 4).min(LASTING_BANK);
        spent.bank = Some((room, now));
        let left = LASTING_FRAME.saturating_sub(spent.frame_spent).min(room);
        spent.frame_spent += left;
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = banked.saturating_sub(left);
        }
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    if !p.computes() && claim(p) {
        make_here(p);
    } else {
        bump(p);
        until_made(p, left);
    }
    let elapsed_wait = started.elapsed();
    victory_core::larp_bus::spike_attr::add_pipe_wait_us(elapsed_wait.as_micros() as u64);
    let waited = elapsed_wait.min(left);
    {
        let mut spent = SPENT.lock().unwrap_or_else(|e| e.into_inner());
        if spent.frame == frame {
            spent.frame_spent = spent.frame_spent.saturating_sub(left - waited);
        }
        if let Some((banked, _)) = spent.bank.as_mut() {
            *banked = (*banked + (left - waited)).min(LASTING_BANK);
        }
    }
    let kept = p.made.get().is_some();
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::debug!(
            frame,
            ms = waited.as_millis() as u64,
            kept,
            "pipeline: a draw or dispatch whose loss would last waited for it past the frame's budget (the first)"
        );
    });
    KEPT[usize::from(!kept)].fetch_add(1, Ordering::Relaxed);
    KEPT_MS.fetch_add(waited.as_millis() as u64, Ordering::Relaxed);
}

/// Waits past the frames' budgets ([`wait_lasting`]) that ended with the
/// pipeline made, and those that did not; and their milliseconds.
static KEPT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static KEPT_MS: AtomicU64 = AtomicU64::new(0);

/// Waits until `p` is made or `left` has passed.
fn until_made(p: &Pending, left: Duration) {
    let started = Instant::now();
    let (lock, done) = &DONE;
    let mut held = lock.lock().unwrap_or_else(|e| e.into_inner());
    while p.made.get().is_none() && !p.retry_waits() {
        let rest = left.saturating_sub(started.elapsed());
        if rest.is_zero() {
            break;
        }
        held = done
            .wait_timeout(held, rest)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Title pipelines by key: the title's creation of one the list named
/// gets the one queued or made already, and so does a second creation of
/// the same.
static SHARED: Mutex<Option<HashMap<String, Arc<Pending>>>> = Mutex::new(None);

/// The one pipeline with `p`'s key.
pub(crate) fn shared(p: Pending) -> Arc<Pending> {
    let mut shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    shared
        .get_or_insert_with(HashMap::new)
        .entry(p.key.clone())
        .or_insert_with(|| Arc::new(p))
        .clone()
}

/// Hands `p` to the workers unless it is queued or made, or left out.
fn queue(p: &Arc<Pending>) {
    // One made and released already has its blob: its first draw makes it.
    if p.warmed.load(Ordering::Relaxed) || p.left_out.is_some() {
        return;
    }
    if !p.shaders.is_empty() {
        start(p, QUEUED);
    }
}

/// Non-lasting undrawn graphics pipelines returned unqueued by [`created`]
/// under `VICTORY_HW_RT=1` with `keep_drawn_only_mode` (compiled lazily on
/// first draw via [`ready`]).
static SKIPPED_HWRT_CREATED: AtomicU64 = AtomicU64::new(0);

/// At the title's creation of a pipeline: the one with its key, queued for
/// the workers (or left unqueued for lazy creation on first draw under
/// `VICTORY_HW_RT=1` when non-lasting and undrawn). The first creation starts
/// the listed ones ([`listed`]).
pub(crate) fn created(p: Pending) -> Arc<Pending> {
    static LISTED: std::sync::Once = std::sync::Once::new();
    LISTED.call_once(listed);
    CREATED[usize::from(p.computes())].fetch_add(1, Ordering::Relaxed);
    let p = shared(p);
    let is_graphics = !p.computes();
    let is_lasting = p.lasting();
    let is_drawn = is_graphics && keep_drawn_pipeline(p.key());
    if should_queue_at_start(
        is_graphics,
        is_lasting,
        is_drawn,
        crate::hwrt::requested(),
        keep_drawn_only_mode(),
    ) {
        queue(&p);
    } else {
        SKIPPED_HWRT_CREATED.fetch_add(1, Ordering::Relaxed);
    }
    p
}

/// Queues every pipeline the list of earlier runs names
/// (`super::super::created`), on a thread of its own, and starts the progress
/// ([`progress`]). The title creates its first pipelines in its first
/// seconds, before its menu; from then the workers have the whole set, the
/// second batch included, which the title itself creates only when its
/// world loads.
///
/// Prewarms quad mask variants ([`Pending::quad_of`]) only for pipeline keys
/// a previous draw requested. Many pipelines share render targets with fading
/// draws but never use the mask. A first request for a new variant is handled
/// by [`ready`], including its usual cache lookup.
///
/// Whether startup (`listed()` / `created()`) should queue a pipeline during
/// startup `HOLD`.
/// Under `VICTORY_HW_RT=1` with `keep_drawn_only` (default fps2: drawn graphics
/// + lasting bake/compute), skip non-lasting undrawn graphics pipelines on
/// startup so first-run RT startup compiles only active PSOs instead of ~88k;
/// any unseen graphics PSO needed later compiles lazily on first draw via
/// `ready()` under `VICTORY_LS_PIPELINE_WAIT_MS`.
fn should_queue_at_start(
    is_graphics: bool,
    is_lasting: bool,
    is_drawn: bool,
    hw_rt: bool,
    keep_drawn_only: bool,
) -> bool {
    !hw_rt || !keep_drawn_only || !is_graphics || is_lasting || is_drawn
}

fn listed() {
    log_startup_once();
    HOLD.store(true, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("victory-pipelines-listed".into())
        .spawn(|| {
            let began = Instant::now();
            let bytes = super::super::created::container_bytes();
            let mut stored = super::super::created::ListedShaders::new(&bytes);
            let with_variant = super::super::created::quads();
            let hw_rt = crate::hwrt::requested();
            let keep_drawn_only = keep_drawn_only_mode();
            let [mut queued, mut variants, mut nv_twins, mut without_shader, mut skipped_hwrt_undrawn] =
                [0u64; 5];
            super::super::created::visit_list(|listed| {
                let shaders: Option<Vec<Arc<Shader>>> = listed
                    .shaders
                    .iter()
                    .map(|(stage, hash)| stored.resolve(stage, hash))
                    .collect();
                let Some(shaders) = shaders else {
                    without_shader += 1;
                    return;
                };
                let graphics = listed.graphics();
                let p_cand = Pending::new(shaders, graphics);
                let is_graphics = !p_cand.computes();
                let is_lasting = p_cand.lasting();
                let is_drawn = is_graphics && keep_drawn_pipeline(p_cand.key());
                if !should_queue_at_start(
                    is_graphics,
                    is_lasting,
                    is_drawn,
                    hw_rt,
                    keep_drawn_only,
                ) {
                    skipped_hwrt_undrawn += 1;
                    return;
                }
                // Pre-warm NVIDIA Group-G / heavy compute `-nv` twins alongside
                // stock compute pipelines when armed.
                if !is_graphics
                    && let Some(nv_shaders) =
                        super::super::nvidia_override::warm_twin_shaders(&p_cand.shaders)
                {
                    let nv = shared(Pending::new(nv_shaders, None));
                    queue(&nv);
                    nv_twins += 1;
                }
                let p = shared(p_cand);
                queue(&p);
                queued += 1;
                if p.graphics.is_some()
                    && with_variant.contains(p.key())
                    && let Some(quad) = Pending::quad_of(&p)
                {
                    queue(&shared(quad));
                    variants += 1;
                }
            });
            tracing::info!(
                listed = queued + without_shader + skipped_hwrt_undrawn,
                queued,
                skipped_hwrt_undrawn,
                quad_mask_variants = variants,
                nv_twins,
                without_a_stored_shader = without_shader,
                ms = began.elapsed().as_millis() as u64,
                "pipelines: those of the title's creations in earlier runs are queued"
            );
            LISTED_QUEUED.store(true, Ordering::Relaxed);
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "pipelines: no thread to queue the listed ones");
        LISTED_QUEUED.store(true, Ordering::Relaxed);
    }
    progress();
}

/// Whether [`listed`] has queued all it had.
static LISTED_QUEUED: AtomicBool = AtomicBool::new(false);

/// Whether the title is kept at its menu ([`holding_input`]).
static HOLD: AtomicBool = AtomicBool::new(false);

/// Live pre-creation progress state exposed to `host::panel` (replaces larp's
/// `overlay` without porting larp's overlay crate).
static PROGRESS_VISIBLE: AtomicBool = AtomicBool::new(false);
static PROGRESS_MADE: AtomicU64 = AtomicU64::new(0);
static PROGRESS_OF: AtomicU64 = AtomicU64::new(0);

/// Returns `Some((made, of))` while a pre-creation batch is actively running
/// and should be displayed by `host::panel`.
pub(crate) fn progress_state() -> Option<(u64, u64)> {
    PROGRESS_VISIBLE
        .load(Ordering::Relaxed)
        .then(|| (PROGRESS_MADE.load(Ordering::Relaxed), PROGRESS_OF.load(Ordering::Relaxed)))
}

/// Whether the title gets no input yet: from its first creation of a
/// pipeline until the workers' queue has been empty for [`HOLD_EMPTY`]
/// with the listed pipelines queued.
pub(crate) fn holding_input() -> bool {
    HOLD.load(Ordering::Relaxed)
}

const HOLD_EMPTY: Duration = Duration::from_secs(3);

/// Whether the title stands in [`wait_until_all_made`] (its watchdog is
/// fed meanwhile, [`feeder`]).
static AT_PHASES: AtomicBool = AtomicBool::new(false);

/// Returns when no pipeline is queued or being made: called on the
/// title's thread where the title itself waits for all its pipeline jobs,
/// at the end of the routine that builds its render phases
/// (`frame_render_phases_create`).
pub(crate) fn wait_until_all_made() {
    let began = Instant::now();
    let waiting = WAITING.load(Ordering::Relaxed);
    feeder();
    AT_PHASES.store(true, Ordering::Relaxed);
    while WAITING.load(Ordering::Relaxed) > 0 {
        std::thread::sleep(Duration::from_millis(50));
    }
    AT_PHASES.store(false, Ordering::Relaxed);
    tracing::info!(
        queued_at_its_start = waiting,
        ms = began.elapsed().as_millis() as u64,
        "pipelines: the title's render phases are built, it was held until every queued pipeline was made"
    );
}

/// Pipelines made of those ever queued (by workers and by title threads).
static FINISHED: AtomicU64 = AtomicU64::new(0);

/// One left the queue made.
fn finished() {
    FINISHED.fetch_add(1, Ordering::Relaxed);
    if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
        say_drained();
    }
}

/// Starts the thread that tracks the queue's progress for `host::panel`,
/// `tracing::info!`, and 1 Hz `[LS:PIPELINES]` periodic counters, and that ends
/// the menu hold once the queue stands empty for [`HOLD_EMPTY`].
fn progress() {
    /// A batch smaller than this after the hold is not shown: a handful
    /// made in play would flash the bar.
    const SHOWN_FROM: u64 = 10;
    const LOG_EVERY: Duration = Duration::from_secs(5);
    const DIAG_EVERY: Duration = Duration::from_secs(1);
    let spawned = std::thread::Builder::new()
        .name("victory-pipelines-progress".into())
        .spawn(|| {
            let mut batch_from = FINISHED.load(Ordering::Relaxed);
            let mut batch_made_from = super::super::blobs::MADE.load(Ordering::Relaxed);
            let mut batch_loaded_from = super::super::blobs::LOADED.load(Ordering::Relaxed);
            let mut empty_since: Option<Instant> = None;
            let mut shown: Option<(u64, u64, bool)> = None;
            let mut last_logged: Option<Instant> = None;
            let mut last_diag = Instant::now();
            let mut last_diag_finished = 0u64;
            let mut last_commit_sample = Instant::now();
            let mut commit_warning_active = false;
            loop {
                std::thread::sleep(Duration::from_millis(250));
                if (keep_graphics_pipelines() || keep_drawn_pipelines_enabled())
                    && last_commit_sample.elapsed() >= COMMIT_SAMPLE_INTERVAL
                {
                    last_commit_sample = Instant::now();
                    if let Some(commit) = SystemCommit::sample() {
                        if keep_graphics_pipelines() {
                            let low = commit.headroom() < LOW_COMMIT_HEADROOM_BYTES;
                            if low && !commit_warning_active {
                                commit.report(LOW_COMMIT_HEADROOM_BYTES, "running");
                            }
                            commit_warning_active = low;
                        }
                        if keep_drawn_pipelines_enabled()
                            && drawn_commit_headroom_low(commit.headroom())
                        {
                            refresh_drawn_commit_guard();
                        }
                    }
                }
                let waiting = WAITING.load(Ordering::Relaxed);
                let finished_total = FINISHED.load(Ordering::Relaxed);
                let made = finished_total.saturating_sub(batch_from);
                let of = made + waiting;
                let compiled = super::super::blobs::MADE
                    .load(Ordering::Relaxed)
                    .saturating_sub(batch_made_from);
                let loaded = super::super::blobs::LOADED
                    .load(Ordering::Relaxed)
                    .saturating_sub(batch_loaded_from);
                let loading_cache = loaded > 0 && loaded >= compiled;
                let hold = HOLD.load(Ordering::Relaxed);

                // §10: 1 Hz `[LS:PIPELINES]` periodic counters via `diag_log::raw_line`.
                if last_diag.elapsed() >= DIAG_EVERY {
                    last_diag = Instant::now();
                    if waiting > 0 || finished_total != last_diag_finished {
                        last_diag_finished = finished_total;
                        let line = format!(
                            "waiting={waiting} finished={finished_total} made={} loaded={} skipped={} kept_draws={} kept_drawn={} kept_compute={} released={} queued_writes={} workers={} hold={} commit_low={}",
                            super::super::blobs::MADE.load(Ordering::Relaxed),
                            super::super::blobs::LOADED.load(Ordering::Relaxed),
                            super::super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                            KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                            KEPT_DRAWN.load(Ordering::Relaxed),
                            KEPT_COMPUTE.load(Ordering::Relaxed),
                            RELEASED.load(Ordering::Relaxed),
                            super::super::blobs::queued_writes(),
                            WORKERS.load(Ordering::Relaxed),
                            u8::from(hold),
                            u8::from(DRAWN_COMMIT_LOW.load(Ordering::Relaxed)),
                        );
                        crate::host::diag_log::raw_line("LS:PIPELINES", line);
                    }
                }

                if waiting == 0 {
                    let since = *empty_since.get_or_insert_with(Instant::now);
                    if hold
                        && LISTED_QUEUED.load(Ordering::Relaxed)
                        && since.elapsed() >= HOLD_EMPTY
                    {
                        HOLD.store(false, Ordering::Relaxed);
                        tracing::info!(
                            made,
                            resident_graphics = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
                            loaded_with_blob = super::super::blobs::LOADED.load(Ordering::Relaxed),
                            skipped_with_blob = super::super::blobs::PASSED_OVER.load(Ordering::Relaxed),
                            created_without_blob = super::super::blobs::MADE.load(Ordering::Relaxed),
                            skipped_hwrt_created = SKIPPED_HWRT_CREATED.load(Ordering::Relaxed),
                            "pipelines: every queued one is made, the title gets its input"
                        );
                        if preload_enabled() {
                            preload_done(made);
                        }
                    }
                    if !HOLD.load(Ordering::Relaxed) {
                        batch_from = FINISHED.load(Ordering::Relaxed);
                        batch_made_from = super::super::blobs::MADE.load(Ordering::Relaxed);
                        batch_loaded_from = super::super::blobs::LOADED.load(Ordering::Relaxed);
                        if shown.take().is_some() {
                            PROGRESS_VISIBLE.store(false, Ordering::Relaxed);
                            last_logged = None;
                        }
                        continue;
                    }
                } else {
                    empty_since = None;
                }
                if (hold || of >= SHOWN_FROM) && shown != Some((made, of, loading_cache)) {
                    shown = Some((made, of, loading_cache));
                    PROGRESS_MADE.store(made, Ordering::Relaxed);
                    PROGRESS_OF.store(of, Ordering::Relaxed);
                    PROGRESS_VISIBLE.store(true, Ordering::Relaxed);
                    if last_logged.is_none_or(|t| t.elapsed() >= LOG_EVERY) {
                        last_logged = Some(Instant::now());
                        tracing::info!(
                            made,
                            of,
                            loading_cache,
                            holding_input = hold,
                            "pipelines: {} host pipelines ({made} / {of})",
                            if loading_cache { "loading" } else { "compiling" }
                        );
                    }
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(
            error = %e,
            "pipelines: no thread for their progress, the title is not held at its menu"
        );
        HOLD.store(false, Ordering::Relaxed);
    }
}

/// Title pipelines created (with shaders): graphics and mesh, compute.
static CREATED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Waits for `p` while frame `frame` has budget left ([`WAIT_BUDGET`]).
///
/// The frame's budget is one for all threads together: a thread that
/// waits takes what is left of it and gives back what it did not use.
fn run_with_frame_budget(
    spent_lock: &Mutex<(u64, Duration)>,
    budget: Duration,
    frame: u64,
    f: impl FnOnce(Duration),
) {
    let left = {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = budget.saturating_sub(spent.1);
        spent.1 += left;
        left
    };
    if left.is_zero() {
        return;
    }
    let started = Instant::now();
    f(left);
    let elapsed_wait = started.elapsed();
    victory_core::larp_bus::spike_attr::add_pipe_wait_us(elapsed_wait.as_micros() as u64);
    let waited = elapsed_wait.min(left);
    {
        let mut spent = spent_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            spent.1 = spent.1.saturating_sub(left - waited);
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

fn wait(p: &Pending, frame: u64) {
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, WAIT_BUDGET, frame, |left| {
        if !p.computes() && claim(p) {
            make_here(p);
        } else {
            until_made(p, left);
        }
    });
}

/// Waits up to `budget` per title frame (shared across all threads) for a
/// worker to finish `p`, never calling `make_here()` on the title thread.
fn wait_budgeted(p: &Pending, frame: u64, budget: Duration) {
    static SPENT: Mutex<(u64, Duration)> = Mutex::new((u64::MAX, Duration::ZERO));
    run_with_frame_budget(&SPENT, budget, frame, |left| {
        until_made(p, left);
    });
}

/// Where a pipeline stands with the makers.
const NOT_QUEUED: u8 = 0;
/// Listed, or created by the title, and asked for by nothing yet.
const QUEUED: u8 = 1;
/// A draw or dispatch asks for it now ([`ready`]): ahead of the queued.
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

struct Queue {
    /// Compute pipelines, made ahead of the graphics variants: the slowest
    /// to make start with every worker free, not as the last few.
    compute_queued: VecDeque<Arc<Pending>>,
    queued: VecDeque<Arc<Pending>>,
    requested: VecDeque<Arc<Pending>>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            compute_queued: VecDeque::new(),
            queued: VecDeque::new(),
            requested: VecDeque::new(),
        }
    }

    /// Queues a pipeline, or puts a queued one among those asked for.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if p.computes() {
            self.compute_queued.push_back(p.clone());
        } else {
            self.queued.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    fn pop(&mut self) -> Option<Arc<Pending>> {
        // A requested entry can have been claimed by a title thread ([`claim`]).
        let requested = std::iter::from_fn(|| self.requested.pop_front())
            .find(|p| p.queue_state.load(Ordering::Relaxed) == REQUESTED);
        // A queued entry can have been asked for since, and claimed.
        let p = requested
            .or_else(|| {
                std::iter::from_fn(|| self.compute_queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })
            .or_else(|| {
                std::iter::from_fn(|| self.queued.pop_front())
                    .find(|p| p.queue_state.load(Ordering::Relaxed) == QUEUED)
            })?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Queues `p`, or puts it ahead of the queued for a draw that asks. Queue
/// changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if priority != REQUESTED && p.queue_state.load(Ordering::Relaxed) >= priority {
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
        AVAILABLE.notify_one();
    }
}

fn next() -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(p) = queue.pop() {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

fn parse_preload_threads(env_val: Option<&str>, logical: usize) -> Option<usize> {
    match env_val
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("low") => Some((logical / 4).max(1)),
        Some("medium" | "med") => Some((logical / 2).max(2)),
        Some("high") => Some((logical * 3 / 4).clamp(2, 24)),
        Some("max" | "full") => Some(logical.clamp(2, 32)),
        Some(n) => n.parse::<usize>().ok().map(|v| v.clamp(1, 32)),
        None => None,
    }
}

/// RAM-scaled `(steady, hold)` caps for concurrent DXR 1.1 RayQuery
/// shader/PSO compilations (`VICTORY_HW_RT=1`) so peak driver compiler RAM
/// stays safely below OOM while startup `HOLD` can use extra workers that
/// exit via [`leaves`].
fn hwrt_worker_caps(ram_gib: Option<u64>) -> (usize, usize) {
    // (A PC sold with n GiB reports a little under it: 31 for 32.)
    match ram_gib {
        Some(0..=16) => (3, 4),
        Some(17..=24) => (4, 6),
        Some(25..=32) => (6, 8),
        Some(33..=64) => (10, 12),
        Some(65..) => (12, 16),
        None => (6, 6),
    }
}

fn effective_workers_for(logical: usize, ram_gib: Option<u64>, hw_rt: bool) -> (usize, usize) {
    let mut steady = default_workers_for(logical, ram_gib);
    let mut held = hold_workers_for(logical, ram_gib);
    if hw_rt {
        let (rt_steady, rt_hold) = hwrt_worker_caps(ram_gib);
        steady = steady.min(rt_steady);
        held = held.min(rt_hold).max(steady);
    }
    (steady, held)
}

fn resolved_worker_counts(logical: usize, ram_gib: Option<u64>) -> (usize, usize) {
    let env_val = std::env::var("VICTORY_LS_PRELOAD_THREADS")
        .or_else(|_| std::env::var("VICTORY_LS_PRELOAD_CPU"))
        .ok();
    match parse_preload_threads(env_val.as_deref(), logical) {
        Some(n) => (n, n),
        None => effective_workers_for(logical, ram_gib, crate::hwrt::requested()),
    }
}

/// How many workers make pipelines: fewer on a PC with less memory
/// ([`default_workers_for`]), and more while the title is held at its menu
/// ([`hold_workers_for`]): the second count, of which those past the first
/// leave when the hold ends. `VICTORY_LS_PRELOAD_THREADS` (or
/// `VICTORY_LS_PRELOAD_CPU`) sets one count for both: `low`, `medium`,
/// `high`, `max` or a number.
fn worker_count() -> (usize, usize) {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    let ram_gib = total_ram_gib();
    let (workers, while_held) = resolved_worker_counts(logical, ram_gib);
    tracing::info!(
        workers,
        while_held,
        logical,
        ram_gib = ?ram_gib,
        "host pipeline workers: started (VICTORY_LS_PIPELINES)"
    );
    (workers, while_held)
}

/// Installed physical RAM in GiB (rounded down), or `None` if unavailable.
fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        // SAFETY: MEMORYSTATUSEX is a plain Win32 POD struct.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `dwLength` is initialized to the struct's exact size.
    if unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0 {
        Some(mem.ullTotalPhys >> 30)
    } else {
        None
    }
}

/// Default pipeline compiler worker count: scaled to CPU threads AND capped by
/// physical RAM so concurrent D3D12 driver compiles (~400–600 MB working set each)
/// do not exhaust system memory or thrash the pagefile on 16–32 GiB PCs.
fn default_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    let cpu_target = (logical * 3 / 4).clamp(2, 24);
    cpu_target.min(memory_cap(ram_gib)).max(2)
}

/// The most workers a PC's memory lets compile at once.
fn memory_cap(ram_gib: Option<u64>) -> usize {
    // (A PC sold with n GiB reports a little under it: 31 for 32.)
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

/// How many workers make pipelines while the title is held at its menu
/// ([`holding_input`]): one for each logical processor, up to 24 and to what
/// the memory lets ([`memory_cap`]).
fn hold_workers_for(logical: usize, ram_gib: Option<u64>) -> usize {
    logical
        .clamp(2, 24)
        .min(memory_cap(ram_gib))
        .max(default_workers_for(logical, ram_gib))
}

/// Whether worker `index` leaves: one of those only the hold has
/// ([`hold_workers_for`]), once the hold is over.
fn leaves(index: usize, steady: usize, holding: bool) -> bool {
    index >= steady && !holding
}

/// Optional worker stack size (`VICTORY_LS_WORKER_STACK_MB=<n>`, `0` = default).
fn worker_stack() -> Option<usize> {
    let mb = std::env::var("VICTORY_LS_WORKER_STACK_MB")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok());
    match mb {
        Some(0) | None => None,
        Some(mb) => Some(mb.min(1024) << 20),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        log_startup_once();
        let mut running = false;
        let (steady, while_held) = worker_count();
        for i in 0..while_held {
            let mut builder = std::thread::Builder::new().name(format!("victory-ls-pipelines-{i}"));
            if let Some(stack) = worker_stack() {
                builder = builder.stack_size(stack);
            }
            let spawned = builder.spawn(move || {
                let mut raised: Option<bool> = None;
                loop {
                    if leaves(i, steady, holding_input()) {
                        WORKERS.fetch_sub(1, Ordering::Relaxed);
                        return;
                    }
                    let asked = Instant::now();
                    let p = next();
                    // Below the title's own threads (loading, recording),
                    // or normal while held at the menu if asked ([`raise_in_hold`]).
                    let raise = raised_now(holding_input(), raise_in_hold());
                    if raised != Some(raise) {
                        raised = Some(raise);
                        // SAFETY: a plain call on our own thread.
                        unsafe {
                            use windows::Win32::System::Threading::*;
                            let priority = if raise {
                                THREAD_PRIORITY_NORMAL
                            } else {
                                THREAD_PRIORITY_BELOW_NORMAL
                            };
                            let _ = SetThreadPriority(GetCurrentThread(), priority);
                        }
                    }
                    let began = Instant::now();
                    BUSY.fetch_add(1, Ordering::Relaxed);
                    p.make();
                    BUSY.fetch_sub(1, Ordering::Relaxed);
                    let ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                    WORKER_NS[0].fetch_add(ns(began - asked), Ordering::Relaxed);
                    WORKER_NS[1].fetch_add(ns(began.elapsed()), Ordering::Relaxed);
                    finished();
                }
            });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "host pipeline workers: one not started");
            } else {
                WORKERS.fetch_add(1, Ordering::Relaxed);
                running = true;
            }
        }
        running
    })
}

/// Whether the workers run at normal priority while the title is held at
/// its menu ([`holding_input`]), and below normal only from then on.
/// `VICTORY_LS_PIPELINE_HOLD_PRIORITY=normal|below`.
fn raise_in_hold() -> bool {
    static RAISE: OnceLock<bool> = OnceLock::new();
    *RAISE.get_or_init(|| {
        parse_raise_in_hold(
            std::env::var("VICTORY_LS_PIPELINE_HOLD_PRIORITY")
                .ok()
                .as_deref(),
        )
    })
}

fn parse_raise_in_hold(value: Option<&str>) -> bool {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("normal" | "1") => true,
        Some("below" | "below_normal" | "0") => false,
        _ => RAISE_IN_HOLD_DEFAULT,
    }
}

const RAISE_IN_HOLD_DEFAULT: bool = false;

/// Whether a worker runs at normal priority for the pipeline it makes next.
fn raised_now(holding: bool, raise_in_hold: bool) -> bool {
    holding && raise_in_hold
}

/// `VICTORY_LS_PRELOAD=1` (off unless set): the run only makes the pipelines
/// the list of earlier runs names, then leaves before any input, once the list
/// and the blobs are on disk. `VICTORY_LS_PRELOAD_FLUSH_S` (default 120): how
/// long it waits at most for the blob writer before leaving.
fn preload_done(made: u64) {
    super::super::blobs::save_created();
    let limit = Duration::from_secs(flush_limit_s(
        std::env::var("VICTORY_LS_PRELOAD_FLUSH_S").ok().as_deref(),
    ));
    let began = Instant::now();
    while !flushed(super::super::blobs::queued_writes(), began.elapsed(), limit) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let not_written = super::super::blobs::queued_writes();
    tracing::info!(
        made,
        blobs_not_written = not_written,
        "pipelines: preload done, leaving"
    );
    std::process::exit(0);
}

const PRELOAD_FLUSH_S: u64 = 120;

/// Whether `VICTORY_LS_PRELOAD`'s value asks for a preload run.
fn preload_asked(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

fn preload_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| preload_asked(std::env::var("VICTORY_LS_PRELOAD").ok().as_deref()))
}

/// `VICTORY_LS_PRELOAD_FLUSH_S`'s value in seconds, [`PRELOAD_FLUSH_S`] when
/// unset or not a number.
fn flush_limit_s(value: Option<&str>) -> u64 {
    value.and_then(|s| s.trim().parse().ok()).unwrap_or(PRELOAD_FLUSH_S)
}

/// Whether a preload run leaves: the blob writer has none queued (and had a
/// moment to be handed the last), or `limit` has passed.
fn flushed(queued: u64, waited: Duration, limit: Duration) -> bool {
    waited >= limit || (queued == 0 && waited >= Duration::from_secs(1).min(limit))
}

/// The workers' time since the start, in ns: waiting for a pipeline to
/// make, and making them. Read by [`say_drained`].
static WORKER_NS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: the "host pipelines: all made" line, after
/// a batch of 10 or more.
fn say_drained() {
    use super::super::blobs::{LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        let (resident, _) = crate::host::process_memory();
        tracing::debug!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            made_by_title_threads = MADE_HERE.load(Ordering::Relaxed),
            kept_for_draws = KEPT_FOR_DRAWS.load(Ordering::Relaxed),
            kept_drawn_before = KEPT_DRAWN.load(Ordering::Relaxed),
            kept_compute = KEPT_COMPUTE.load(Ordering::Relaxed),
            released_unasked = RELEASED.load(Ordering::Relaxed),
            not_made_blob_on_disk = super::super::blobs::PASSED_OVER.load(Ordering::Relaxed),
            lasting_waits_kept = KEPT[0].load(Ordering::Relaxed),
            lasting_waits_lost = KEPT[1].load(Ordering::Relaxed),
            lasting_wait_ms = KEPT_MS.load(Ordering::Relaxed),
            created_graphics = CREATED[0].load(Ordering::Relaxed),
            created_compute = CREATED[1].load(Ordering::Relaxed),
            short_wait_episodes = SHORT[0].load(Ordering::Relaxed),
            short_wait_episode_ms = SHORT[1].load(Ordering::Relaxed),
            watchdog_feeds = FEEDS.load(Ordering::Relaxed),
            resident_gb = format_args!("{:.1}", resident as f64 / 1e9),
            workers_waiting_s = WORKER_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            workers_making_s = WORKER_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            translating_s = super::super::TRANSLATION_NS[0].load(Ordering::Relaxed) / 1_000_000_000,
            waiting_for_translations_s =
                super::super::TRANSLATION_NS[1].load(Ordering::Relaxed) / 1_000_000_000,
            "host pipelines: all made"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_headroom_saturates_at_zero() {
        let commit = SystemCommit {
            used: 60 << 30,
            limit: 64 << 30,
        };
        assert_eq!(commit.headroom(), 4 << 30);
        let over_limit = SystemCommit {
            used: 65 << 30,
            ..commit
        };
        assert_eq!(over_limit.headroom(), 0);
    }

    #[test]
    fn only_disk_warmed_unasked_pipelines_become_eligible_for_recreation() {
        let ps = Arc::new(Shader {
            stage: "pixel",
            hash: "0123456789abcdef".to_owned(),
            container: Vec::new(),
            ambient: None,
            mirror: None,
            translated: OnceLock::new(),
            masked: false,
            masked_twin: OnceLock::new(),
        });
        let base = Arc::new(Pending::new(vec![ps], None));
        let quad = Pending::quad_of(&base).expect("pixel pipeline has quad variant");
        for pipeline in [&*base, &quad] {
            pipeline.queue_state.store(MAKING, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(true));
            assert!(!pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(0, Ordering::Relaxed);
            assert!(!pipeline.release_if_unasked(false));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), MAKING);

            pipeline.asked.store(u64::MAX, Ordering::Relaxed);
            assert!(pipeline.release_if_unasked(false));
            assert!(pipeline.warmed.load(Ordering::Relaxed));
            assert_eq!(pipeline.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        }
    }

    #[test]
    fn preload_runs_only_when_asked_for() {
        assert!(!preload_asked(None));
        for off in ["0", "0 ", " 0", "", " ", "off", "OFF", "false", "no"] {
            assert!(!preload_asked(Some(off)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "True", "yes"] {
            assert!(preload_asked(Some(on)), "{on:?}");
        }
    }

    #[test]
    fn flush_limit_reads_a_padded_number() {
        assert_eq!(flush_limit_s(None), PRELOAD_FLUSH_S);
        assert_eq!(flush_limit_s(Some("30")), 30);
        assert_eq!(flush_limit_s(Some("30 ")), 30);
        assert_eq!(flush_limit_s(Some("soon")), PRELOAD_FLUSH_S);
    }

    #[test]
    fn parse_wait_budget_handles_opt_in_values() {
        assert_eq!(parse_wait_budget(None), None);
        assert_eq!(parse_wait_budget(Some("")), None);
        assert_eq!(parse_wait_budget(Some("0")), None);
        assert_eq!(parse_wait_budget(Some(" 0 ")), None);
        assert_eq!(parse_wait_budget(Some("-5")), None);
        assert_eq!(parse_wait_budget(Some("invalid")), None);
        assert_eq!(parse_wait_budget(Some("8")), Some(Duration::from_millis(8)));
        assert_eq!(parse_wait_budget(Some(" 12 ")), Some(Duration::from_millis(12)));
    }

    #[test]
    fn default_workers_are_capped_by_memory_and_never_exceed_the_processors_share() {
        assert_eq!(default_workers_for(12, Some(31)), 9);
        assert_eq!(default_workers_for(12, Some(32)), 9);
        assert_eq!(default_workers_for(24, Some(31)), 12);
        assert_eq!(default_workers_for(12, Some(15)), 4);
        assert_eq!(default_workers_for(12, Some(23)), 6);
        assert_eq!(default_workers_for(12, Some(63)), 9);
        assert_eq!(default_workers_for(12, None), 8);
        assert_eq!(default_workers_for(32, Some(63)), 16);
        assert_eq!(default_workers_for(32, Some(127)), 24);
        assert_eq!(default_workers_for(64, Some(255)), 24);
        assert_eq!(default_workers_for(1, Some(7)), 2);
        assert_eq!(default_workers_for(4, Some(127)), 3);
    }

    fn pending(stage: &'static str, name: &str) -> Arc<Pending> {
        let shader = Arc::new(Shader {
            stage,
            hash: name.to_owned(),
            container: Vec::new(),
            ambient: None,
            mirror: None,
            translated: OnceLock::new(),
            masked: false,
            masked_twin: OnceLock::new(),
        });
        Arc::new(Pending::new(vec![shader], None))
    }

    fn drained(queue: &mut Queue) -> Vec<String> {
        std::iter::from_fn(|| queue.pop())
            .map(|p| p.shaders[0].hash.clone())
            .collect()
    }

    #[test]
    fn queue_makes_asked_first_then_compute_then_graphics() {
        let mut queue = Queue::new();
        let [v1, c1, v2, c2] = [
            pending("vertex", "v1"),
            pending("compute", "c1"),
            pending("vertex", "v2"),
            pending("compute", "c2"),
        ];
        for p in [&v1, &c1, &v2, &c2] {
            assert_eq!(queue.push(p, QUEUED), Some(true));
        }
        // Queued again changes nothing; asked for, it goes ahead of all.
        assert_eq!(queue.push(&v1, QUEUED), None);
        assert_eq!(queue.push(&v2, REQUESTED), Some(false));
        assert_eq!(drained(&mut queue), ["v2", "c1", "c2", "v1"]);
        assert_eq!(v1.queue_state.load(Ordering::Relaxed), MAKING);
    }

    #[test]
    fn queue_passes_over_one_a_title_thread_claimed() {
        let mut queue = Queue::new();
        let [a, b] = [pending("compute", "a"), pending("compute", "b")];
        queue.push(&a, QUEUED);
        queue.push(&b, QUEUED);
        a.queue_state.store(MAKING, Ordering::Relaxed);
        assert_eq!(drained(&mut queue), ["b"]);
    }

    #[test]
    fn hold_priority_switch_parses() {
        assert!(parse_raise_in_hold(Some("normal")));
        assert!(parse_raise_in_hold(Some(" 1 ")));
        assert_eq!(parse_raise_in_hold(Some("other")), RAISE_IN_HOLD_DEFAULT);
        assert!(!parse_raise_in_hold(Some("Below")));
        assert!(!parse_raise_in_hold(Some("0")));
        assert_eq!(parse_raise_in_hold(None), RAISE_IN_HOLD_DEFAULT);
    }

    #[test]
    fn the_hold_has_a_worker_for_each_processor_within_the_memory_and_the_extra_leave_after() {
        assert_eq!(hold_workers_for(12, Some(31)), 12);
        assert_eq!(hold_workers_for(12, Some(15)), 4);
        assert_eq!(hold_workers_for(12, Some(23)), 6);
        assert_eq!(hold_workers_for(16, Some(31)), 12);
        assert_eq!(hold_workers_for(32, Some(63)), 16);
        assert_eq!(hold_workers_for(64, Some(255)), 24);
        assert_eq!(hold_workers_for(1, None), 2);
        for (logical, ram) in [
            (1, None),
            (4, Some(7)),
            (12, Some(31)),
            (32, Some(127)),
            (128, Some(15)),
        ] {
            assert!(
                hold_workers_for(logical, ram) >= default_workers_for(logical, ram),
                "{logical} {ram:?}"
            );
        }
        assert!(!leaves(8, 9, false));
        assert!(!leaves(9, 9, true));
        assert!(leaves(9, 9, false));
        assert!(leaves(11, 9, false));
    }

    #[test]
    fn a_preload_run_leaves_when_the_writer_has_none_queued_or_at_its_limit() {
        let s = Duration::from_secs;
        assert!(!flushed(5, s(0), s(120)));
        assert!(!flushed(5, s(119), s(120)));
        assert!(flushed(5, s(120), s(120)));
        assert!(!flushed(0, Duration::from_millis(500), s(120)));
        assert!(flushed(0, s(1), s(120)));
        assert!(flushed(0, s(0), s(0)));
    }

    #[test]
    fn a_wait_is_said_only_when_long_and_in_play() {
        assert!(long_in_play(LONG_WAIT, false));
        assert!(long_in_play(Duration::from_secs(5), false));
        assert!(!long_in_play(LONG_WAIT - Duration::from_millis(1), false));
        assert!(!long_in_play(Duration::from_secs(5), true));
    }

    #[test]
    fn workers_are_raised_only_while_the_title_is_held_and_only_if_asked() {
        assert!(raised_now(true, true));
        assert!(!raised_now(false, true));
        assert!(!raised_now(true, false));
        assert!(!raised_now(false, false));
    }

    #[test]
    fn drawn_pipeline_residency_follows_ls_pipelines_with_explicit_overrides_and_commit_guard() {
        // When VICTORY_LS_PIPELINES=1: defaults ON, overridable via =0/off/false/no.
        assert!(parse_keep_drawn_pipelines(None, true));
        assert!(parse_keep_drawn_pipelines(Some(""), true));
        assert!(parse_keep_drawn_pipelines(Some("1"), true));
        assert!(parse_keep_drawn_pipelines(Some("on"), true));
        assert!(!parse_keep_drawn_pipelines(Some("0"), true));
        assert!(!parse_keep_drawn_pipelines(Some("off"), true));
        assert!(!parse_keep_drawn_pipelines(Some("FALSE"), true));
        assert!(!parse_keep_drawn_pipelines(Some(" no "), true));

        // When VICTORY_LS_PIPELINES=0: defaults OFF, overridable via =1/on/true/yes.
        assert!(!parse_keep_drawn_pipelines(None, false));
        assert!(!parse_keep_drawn_pipelines(Some(""), false));
        assert!(!parse_keep_drawn_pipelines(Some("0"), false));
        assert!(parse_keep_drawn_pipelines(Some("1"), false));
        assert!(parse_keep_drawn_pipelines(Some("on"), false));
        assert!(parse_keep_drawn_pipelines(Some("TRUE"), false));
        assert!(parse_keep_drawn_pipelines(Some(" yes "), false));

        assert!(drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES - 1));
        assert!(!drawn_commit_headroom_low(DRAWN_LOW_COMMIT_HEADROOM_BYTES));
        assert!(!drawn_commit_headroom_low(16 << 30));
    }

    #[test]
    fn hw_rt_startup_filter_keeps_compute_lasting_and_drawn_graphics_skips_undrawn() {
        // RT=OFF: everything queues at start.
        assert!(should_queue_at_start(true, false, false, false, true));
        assert!(should_queue_at_start(true, true, false, false, true));
        assert!(should_queue_at_start(true, false, true, false, true));
        assert!(should_queue_at_start(false, true, false, false, true));

        // RT=ON with keep_drawn_only=false (preload / keep_graphics / keep_drawn=0): everything queues.
        assert!(should_queue_at_start(true, false, false, true, false));

        // RT=ON with keep_drawn_only=true:
        // - compute (!is_graphics) always queues
        assert!(should_queue_at_start(false, true, false, true, true));
        assert!(should_queue_at_start(false, false, false, true, true));
        // - lasting graphics (13 BAKE_PIXEL_SHADERS) always queue even when undrawn
        assert!(should_queue_at_start(true, true, false, true, true));
        // - drawn graphics always queue
        assert!(should_queue_at_start(true, false, true, true, true));
        // - non-lasting undrawn graphics are deferred to lazy first-draw creation
        assert!(!should_queue_at_start(true, false, false, true, true));
    }

    #[test]
    fn hwrt_worker_caps_scale_with_ram_and_cap_effective_workers() {
        assert_eq!(hwrt_worker_caps(Some(0)), (3, 4));
        assert_eq!(hwrt_worker_caps(Some(15)), (3, 4));
        assert_eq!(hwrt_worker_caps(Some(16)), (3, 4));
        assert_eq!(hwrt_worker_caps(Some(17)), (4, 6));
        assert_eq!(hwrt_worker_caps(Some(23)), (4, 6));
        assert_eq!(hwrt_worker_caps(Some(24)), (4, 6));
        assert_eq!(hwrt_worker_caps(Some(25)), (6, 8));
        assert_eq!(hwrt_worker_caps(Some(31)), (6, 8));
        assert_eq!(hwrt_worker_caps(Some(32)), (6, 8));
        assert_eq!(hwrt_worker_caps(Some(33)), (10, 12));
        assert_eq!(hwrt_worker_caps(Some(63)), (10, 12));
        assert_eq!(hwrt_worker_caps(Some(64)), (10, 12));
        assert_eq!(hwrt_worker_caps(Some(65)), (12, 16));
        assert_eq!(hwrt_worker_caps(Some(127)), (12, 16));
        assert_eq!(hwrt_worker_caps(None), (6, 6));

        // RT=OFF keeps existing default/hold worker scaling untouched.
        assert_eq!(effective_workers_for(12, Some(31), false), (9, 12));
        assert_eq!(effective_workers_for(32, Some(127), false), (24, 24));

        // RT=ON applies RAM-based caps while respecting CPU limits.
        assert_eq!(effective_workers_for(12, Some(15), true), (3, 4));
        assert_eq!(effective_workers_for(12, Some(23), true), (4, 6));
        assert_eq!(effective_workers_for(12, Some(31), true), (6, 8));
        assert_eq!(effective_workers_for(16, Some(31), true), (6, 8));
        assert_eq!(effective_workers_for(24, Some(63), true), (10, 12));
        assert_eq!(effective_workers_for(32, Some(127), true), (12, 16));
        assert_eq!(effective_workers_for(12, None, true), (6, 6));
        // Small CPU count is never raised above its CPU share.
        assert_eq!(effective_workers_for(4, Some(31), true), (3, 4));
    }

    #[test]
    fn quad_mask_variants_skip_wait_budget_while_normal_pipelines_keep_multi_frame_budget() {
        let b = Some(Duration::from_millis(35));
        for lasting in [false, true] {
            for is_quad in [false, true] {
                for dropped_frames in [0u32, 1, MAX_BUDGET_DROP_FRAMES] {
                    for allow_quad_skip in [false, true] {
                        assert_eq!(
                            budgeted_wait(lasting, is_quad, dropped_frames, None, allow_quad_skip),
                            BudgetedWait::DefaultPath
                        );
                    }
                }
            }
        }
        // Lasting (compute + 13 BAKE_PIXEL_SHADERS) ALWAYS wait in full.
        assert_eq!(budgeted_wait(true, false, 0, b, true), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, true, 0, b, true), BudgetedWait::DefaultPath);
        assert_eq!(budgeted_wait(true, true, 0, b, false), BudgetedWait::DefaultPath);
        // Default (`VICTORY_QUAD_BASE_FALLBACK=1`): quad mask variants fall back to base at 0 ms cost.
        assert_eq!(budgeted_wait(false, true, 0, b, true), BudgetedWait::SkipQuadVariant);
        assert_eq!(budgeted_wait(false, true, 10, b, true), BudgetedWait::SkipQuadVariant);
        // `VICTORY_QUAD_BASE_FALLBACK=0`: quad mask variants do NOT skip waiting; they use the
        // normal budgeted/blocking wait path.
        assert_eq!(
            budgeted_wait(false, true, 0, b, false),
            BudgetedWait::Wait(Duration::from_millis(35))
        );
        assert_eq!(
            budgeted_wait(false, true, MAX_BUDGET_DROP_FRAMES - 1, b, false),
            BudgetedWait::Wait(Duration::from_millis(35))
        );
        assert_eq!(
            budgeted_wait(false, true, MAX_BUDGET_DROP_FRAMES, b, false),
            BudgetedWait::DefaultPath
        );
        // Non-lasting graphics/mesh PSOs stay budgeted across frames 0..MAX_BUDGET_DROP_FRAMES
        // so a 2.4s monster compile does not freeze frame 2, with safety backstop at ceiling.
        assert_eq!(budgeted_wait(false, false, 0, b, true), BudgetedWait::Wait(Duration::from_millis(35)));
        assert_eq!(budgeted_wait(false, false, 1, b, true), BudgetedWait::Wait(Duration::from_millis(35)));
        assert_eq!(
            budgeted_wait(false, false, MAX_BUDGET_DROP_FRAMES - 1, b, true),
            BudgetedWait::Wait(Duration::from_millis(35))
        );
        assert_eq!(
            budgeted_wait(false, false, MAX_BUDGET_DROP_FRAMES, b, true),
            BudgetedWait::DefaultPath
        );
        // Fallback parsing: VICTORY_LS_PIPELINE_WAIT_MS overrides VICTORY_PIPELINE_WAIT_MS,
        // and explicit 0 disables even when fallback is set.
        assert_eq!(parse_wait_budget_env(Some("35"), Some("500")), Some(Duration::from_millis(35)));
        assert_eq!(parse_wait_budget_env(Some("0"), Some("500")), None);
        assert_eq!(parse_wait_budget_env(None, Some("40")), Some(Duration::from_millis(40)));
    }

    #[test]
    fn lasting_covers_compute_and_all_bake_and_lut_pixel_shaders_never_dropped() {
        // Every compute pipeline is lasting (never enters wait_budgeted).
        assert!(pending("compute", "0123456789abcdef").lasting());

        // Every one of the 12+1 BAKE_PIXEL_SHADERS (decoration bake, blend,
        // env BRDF / area light / hair phase LUT) is lasting.
        assert_eq!(crate::draw::BAKE_PIXEL_SHADERS.len(), 13);
        for hash in crate::draw::BAKE_PIXEL_SHADERS {
            let vs = Arc::new(Shader {
                stage: "vertex",
                hash: "1111111111111111".to_owned(),
                container: Vec::new(),
                ambient: None,
                mirror: None,
                translated: OnceLock::new(),
                masked: false,
                masked_twin: OnceLock::new(),
            });
            let ps = Arc::new(Shader {
                stage: "pixel",
                hash: hash.to_owned(),
                container: Vec::new(),
                ambient: None,
                mirror: None,
                translated: OnceLock::new(),
                masked: false,
                masked_twin: OnceLock::new(),
            });
            let p = Pending::new(vec![vs, ps], Some(Box::new(GraphicsState::default())));
            assert!(
                p.lasting(),
                "bake/LUT pixel shader {hash} must be lasting so wait_budgeted never drops it"
            );
        }

        // Ordinary graphics/mesh pipelines are NOT lasting (eligible for wait_budgeted).
        let ordinary = Pending::new(
            vec![
                Arc::new(Shader {
                    stage: "mesh",
                    hash: "aaaaaaaaaaaaaaaa".to_owned(),
                    container: Vec::new(),
                    ambient: None,
                    mirror: None,
                    translated: OnceLock::new(),
                    masked: false,
                    masked_twin: OnceLock::new(),
                }),
                Arc::new(Shader {
                    stage: "pixel",
                    hash: "bbbbbbbbbbbbbbbb".to_owned(),
                    container: Vec::new(),
                    ambient: None,
                    mirror: None,
                    translated: OnceLock::new(),
                    masked: false,
                    masked_twin: OnceLock::new(),
                }),
            ],
            Some(Box::new(GraphicsState::default())),
        );
        assert!(!ordinary.lasting());
    }

    #[test]
    fn ls_pipelines_flag_defaults_off_and_holding_input_is_false() {
        if std::env::var_os("VICTORY_LS_PIPELINES").is_none() {
            assert!(!crate::pipeline::ls_pipelines_on());
            assert!(!crate::pipeline::use_blobs_cache());
            assert!(!crate::pipeline::holding_input());
            assert!(crate::pipeline::progress_state().is_none());
        }
    }
}
