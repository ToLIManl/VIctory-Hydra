//! What the card's time goes to, by kind of list and (under `VICTORY_PASS_METER=1`
//! or `VICTORY_CARD_METER_PIPELINES=1`) by state prelude, BVH compute shader, and
//! pipeline, in every run.
//!
//! Here a Direct list gets one timestamp where a span begins and one where it ends,
//! both resolved into one read-back buffer by the same open `ID3D12GraphicsCommandList`.
//! `SpanGuard` tracks every open pair by raw command-list pointer and purges open pairs
//! whenever a command list is discarded or `Reset()` (`abandon_list`), while `begin()`
//! enforces `D3D12_COMMAND_LIST_TYPE_DIRECT` — making mismatched `EndQuery` /
//! `ResolveQueryData` `Close() -> E_INVALIDARG (0x80070057)` impossible by construction.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// What a timed list or sub-span is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Ours: changed bytes go up to copies in the card's memory and their
    /// pieces are hashed again (`Host::card_before`).
    Sync,
    /// Ours: the compare of the pieces a submission's shaders may have
    /// written, and the fetch of the flagged ones inside the flight.
    Check,
    /// Ours (`HostList::prelude`): resource barriers, twin copies, `card_copy`,
    /// and GPU detile dispatches submitted immediately ahead of a `HostList`.
    Prelude,
    /// Every other host list: the title's own, our present copies.
    Lists,
    /// Inside one of those: from where a pipeline is bound to where the
    /// next one is, or the list ends ([`begin_pipeline`]).
    Pipeline { bvh: bool },
}

/// Major GPU rendering pass bucket for the S16 F3 performance panel & `[PANEL]` log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum GpuPass {
    Shadow = 0,
    GBuffer = 1,
    Light = 2,
    Water = 3,
    Post = 4,
    Dlss = 5,
    Ui = 6,
    Other = 7,
}

impl GpuPass {
    pub(crate) const COUNT: usize = 8;
}

/// Zero-allocation case-insensitive ASCII substring search.
#[inline]
fn contains_ascii_icase(haystack: &str, needle: &[u8]) -> bool {
    let h = haystack.as_bytes();
    if needle.is_empty() || h.len() < needle.len() {
        return false;
    }
    h.windows(needle.len())
        .any(|w| w.iter().zip(needle).all(|(&a, &b)| a.to_ascii_lowercase() == b))
}

/// Zero-allocation case-insensitive ASCII word/token search respecting non-alphanumeric
/// and CamelCase boundaries so short tokens (`aa`, `ui`, `gi`, `ao`, `ped`, `ssr`, `dof`)
/// never false-match hex shader hashes or unrelated identifiers.
#[inline]
fn contains_word_icase(haystack: &str, word: &[u8]) -> bool {
    let h = haystack.as_bytes();
    let n = word.len();
    if n == 0 || h.len() < n {
        return false;
    }
    let mut i = 0;
    while i + n <= h.len() {
        if h[i..i + n]
            .iter()
            .zip(word)
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            let left_ok = i == 0
                || !h[i - 1].is_ascii_alphanumeric()
                || (h[i - 1].is_ascii_lowercase() && h[i].is_ascii_uppercase());
            let end = i + n;
            let right_ok = end == h.len()
                || !h[end].is_ascii_alphanumeric()
                || (h[end - 1].is_ascii_lowercase() && h[end].is_ascii_uppercase())
                || (h[i].is_ascii_uppercase()
                    && h[end - 1].is_ascii_uppercase()
                    && h[end].is_ascii_uppercase()
                    && end + 1 < h.len()
                    && h[end + 1].is_ascii_lowercase());
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Pure zero-allocation classifier mapping a RAGE 9 shader/pipeline label to its [`GpuPass`].
pub(crate) fn classify_gpu_pass(label: &str) -> GpuPass {
    // 1. Upscaling (DLSS / FSR / Streamline)
    if contains_ascii_icase(label, b"dlss")
        || contains_ascii_icase(label, b"fsr")
        || contains_ascii_icase(label, b"streamline")
        || contains_ascii_icase(label, b"upscal")
        || contains_ascii_icase(label, b"xess")
        || contains_ascii_icase(label, b"fidelityfx")
    {
        return GpuPass::Dlss;
    }
    // 2. UI / HUD / Scaleform / Fonts / Video
    if contains_ascii_icase(label, b"scaleform")
        || contains_ascii_icase(label, b"imgui")
        || contains_ascii_icase(label, b"bink")
        || contains_ascii_icase(label, b"movie")
        || contains_ascii_icase(label, b"font")
        || contains_ascii_icase(label, b"minimap")
        || contains_word_icase(label, b"ui")
        || contains_word_icase(label, b"hud")
    {
        return GpuPass::Ui;
    }
    // 3. Shadows (CSM / Cascades / RT shadows)
    if contains_ascii_icase(label, b"shadow")
        || contains_ascii_icase(label, b"csm")
        || contains_ascii_icase(label, b"cascad")
        || contains_word_icase(label, b"vsm")
        || contains_word_icase(label, b"esm")
    {
        return GpuPass::Shadow;
    }
    // 4. Water / Ocean / River / Transmission
    if contains_ascii_icase(label, b"water")
        || contains_ascii_icase(label, b"ocean")
        || contains_ascii_icase(label, b"river")
        || contains_ascii_icase(label, b"tv_")
        || contains_ascii_icase(label, b"transmission")
        || contains_ascii_icase(label, b"caustic")
        || contains_ascii_icase(label, b"underwater")
    {
        return GpuPass::Water;
    }
    // 5. Explicit G-Buffer before Post/Light
    if contains_ascii_icase(label, b"gbuf") || contains_ascii_icase(label, b"g_buf") {
        return GpuPass::GBuffer;
    }
    // 6. Post-processing (Tone / Bloom / DoF / TAA / AA / MotionBlur / Sharpen / SSR / Lens)
    if contains_ascii_icase(label, b"post")
        || contains_ascii_icase(label, b"tone")
        || contains_ascii_icase(label, b"bloom")
        || contains_ascii_icase(label, b"taa")
        || contains_ascii_icase(label, b"fxaa")
        || contains_ascii_icase(label, b"smaa")
        || contains_ascii_icase(label, b"msaa")
        || contains_ascii_icase(label, b"motionblur")
        || contains_ascii_icase(label, b"motion_blur")
        || contains_ascii_icase(label, b"sharpen")
        || contains_ascii_icase(label, b"lens")
        || contains_ascii_icase(label, b"bokeh")
        || contains_ascii_icase(label, b"depthoffield")
        || contains_ascii_icase(label, b"vignette")
        || contains_ascii_icase(label, b"chromatic")
        || contains_ascii_icase(label, b"grading")
        || contains_word_icase(label, b"dof")
        || contains_word_icase(label, b"aa")
        || contains_word_icase(label, b"ssr")
        || contains_word_icase(label, b"lut")
    {
        return GpuPass::Post;
    }
    // 7. Lighting / Deferred / GI / Irradiance / AO / Probes / Volumetrics / Fog / Sky / Cloud
    if contains_ascii_icase(label, b"light")
        || contains_ascii_icase(label, b"deferred")
        || contains_ascii_icase(label, b"irrad")
        || contains_ascii_icase(label, b"ssao")
        || contains_ascii_icase(label, b"hbao")
        || contains_ascii_icase(label, b"gtao")
        || contains_ascii_icase(label, b"rtao")
        || contains_ascii_icase(label, b"probe")
        || contains_ascii_icase(label, b"volum")
        || contains_ascii_icase(label, b"sky")
        || contains_ascii_icase(label, b"cloud")
        || contains_ascii_icase(label, b"atmos")
        || contains_ascii_icase(label, b"raytrace")
        || contains_ascii_icase(label, b"raymiss")
        || contains_ascii_icase(label, b"radiance")
        || contains_ascii_icase(label, b"ambient")
        || contains_word_icase(label, b"gi")
        || contains_word_icase(label, b"ao")
        || contains_word_icase(label, b"fog")
    {
        return GpuPass::Light;
    }
    // 8. Geometry / Peds / Vehicles / Terrain / Decals / Foliage
    if contains_ascii_icase(label, b"geometry")
        || contains_ascii_icase(label, b"terrain")
        || contains_ascii_icase(label, b"decal")
        || contains_ascii_icase(label, b"foliage")
        || contains_ascii_icase(label, b"vegetation")
        || contains_ascii_icase(label, b"pedestrian")
        || contains_ascii_icase(label, b"vehicle")
        || contains_ascii_icase(label, b"zprepass")
        || contains_ascii_icase(label, b"prepass")
        || contains_ascii_icase(label, b"visbuf")
        || contains_ascii_icase(label, b"vbuffer")
        || contains_word_icase(label, b"ped")
        || contains_word_icase(label, b"veh")
        || contains_word_icase(label, b"veg")
        || contains_word_icase(label, b"geo")
    {
        return GpuPass::GBuffer;
    }
    GpuPass::Other
}

/// Since the last frame-rate line: microseconds and lists of ours that bring
/// the card's copies up to date (sync), of ours that compare (check), and of
/// every other host list.
static TOTALS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// W4 per-second accumulators (microseconds) for `has_bvh` pipeline spans,
/// `HostList::prelude()` spans, and guarded unpaired/stale query closes dropped.
static W4_BVH_GPU_US: AtomicU64 = AtomicU64::new(0);
static W4_PRELUDE_GPU_US: AtomicU64 = AtomicU64::new(0);
static DROPPED_UNPAIRED: AtomicU64 = AtomicU64::new(0);

/// S16-B per-second GPU pass accumulators (microseconds) published by `cardmeter::line`
/// into `panel_stats` without disturbing `W4_*` counters consumed by `take_w4_gpu_us`.
static PASS_US: [AtomicU64; GpuPass::COUNT] = [const { AtomicU64::new(0) }; GpuPass::COUNT];
static PASS_SAMPLES: AtomicU64 = AtomicU64::new(0);
static PANEL_PRELUDE_US: AtomicU64 = AtomicU64::new(0);
static PANEL_BVH_US: AtomicU64 = AtomicU64::new(0);

/// Default pairs in the ring when only whole lists are timed (`512 KiB` readback).
const PAIRS_BASE: u32 = 32_768;
/// Expanded pairs when per-pipeline / `VICTORY_PASS_METER=1` spans are timed
/// (`~2,200` PSO switches/frame * `25` fps * `1.0 s` = `~55k` pairs -> `262,144` never wraps).
const PAIRS_DETAILED: u32 = 262_144;
/// A pair is read this long after it was recorded.
const AFTER: std::time::Duration = std::time::Duration::from_millis(1000);

/// Pure state machine proving every `EndQuery(pair*2+1)` + `ResolveQueryData(pair*2, 2)`
/// matches an open `EndQuery(pair*2)` recorded on the **same** un-reset Direct command list.
#[derive(Default)]
pub(crate) struct SpanGuard {
    open_on: HashMap<u32, usize>,
    by_list: HashMap<usize, Vec<u32>>,
}

impl SpanGuard {
    pub(crate) fn record_open(&mut self, pair: u32, list_ptr: usize) {
        if let Some(prev_list) = self.open_on.insert(pair, list_ptr)
            && let Some(vec) = self.by_list.get_mut(&prev_list)
        {
            vec.retain(|&p| p != pair);
        }
        self.by_list.entry(list_ptr).or_default().push(pair);
    }

    pub(crate) fn try_close(&mut self, pair: u32, list_ptr: usize) -> bool {
        if pair == u32::MAX || list_ptr == 0 {
            return false;
        }
        match self.open_on.get(&pair).copied() {
            Some(owner) if owner == list_ptr => {
                self.open_on.remove(&pair);
                if let Some(vec) = self.by_list.get_mut(&list_ptr) {
                    vec.retain(|&p| p != pair);
                }
                true
            }
            _ => false,
        }
    }

    /// Purges all open query pairs recorded on `list_ptr` before `ID3D12GraphicsCommandList::Reset`
    /// or unsubmitted discard, returning how many open spans were invalidated.
    pub(crate) fn abandon_list(&mut self, list_ptr: usize) -> usize {
        let Some(pairs) = self.by_list.remove(&list_ptr) else {
            return 0;
        };
        let mut removed = 0usize;
        for p in pairs {
            if self.open_on.get(&p).copied() == Some(list_ptr) {
                self.open_on.remove(&p);
                removed += 1;
            }
        }
        removed
    }
}

/// A pair being recorded: its place in the ring, or none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Span(u32);

impl Span {
    pub(crate) const NONE: Span = Span(u32::MAX);
    /// For keeping in an atomic.
    pub(crate) fn raw(self) -> u32 {
        self.0
    }
    pub(crate) fn from_raw(raw: u32) -> Span {
        Span(raw)
    }
}

struct Meter {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// The read-back buffer's bytes, mapped for good.
    mapped: usize,
    /// Ticks a second of the queue's clock.
    frequency: u64,
    pairs: u32,
    next: u32,
    guard: SpanGuard,
    /// Pairs recorded and not read yet: place, kind, when recorded.
    pending: VecDeque<(u32, Kind, std::time::Instant)>,
    /// What the list or pipeline of a pair is, by place, until the pair is read.
    names: HashMap<u32, String>,
    /// Since the last table: by name, the lists and their microseconds.
    by_name: HashMap<String, (u64, u64)>,
    /// The same by pipeline ([`begin_pipeline`]): the times it was bound,
    /// the microseconds until the next one was, and its cached [`GpuPass`].
    by_pipeline: HashMap<String, (u64, u64, GpuPass)>,
    /// Prelude list count and microseconds since the last table.
    prelude_table: (u64, u64),
    /// Frames since the last table.
    frames: u64,
    /// What each place held when it was last read: a place the card has
    /// not written since (its list never ran) still holds that, and is
    /// not counted again.
    seen: Vec<(u64, u64)>,
}

// SAFETY: host objects (free-threaded) and a mapping only read, behind a lock.
unsafe impl Send for Meter {}

static METER: Mutex<Option<Option<Meter>>> = Mutex::new(None);

/// Whether lists are timed.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os("VICTORY_CARD_METER") {
        Some(v) => v != "0",
        // On in every build: two timestamps and a resolve a list.
        None => true,
    })
}

/// W4 rock-solid per-pass / per-shader GPU timestamp meter (`VICTORY_PASS_METER=1`, default `0`).
pub(crate) fn pass_meter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        on() && std::env::var_os("VICTORY_PASS_METER")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on"))
    })
}

/// Whether the card's time is also measured pipeline by pipeline inside the
/// title's Direct lists (`VICTORY_CARD_METER_PIPELINES=1` or `VICTORY_PASS_METER=1`).
pub(crate) fn pipelines() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        on() && (pass_meter()
            || std::env::var_os("VICTORY_CARD_METER_PIPELINES").is_some_and(|v| v == "1"))
    })
}

fn pass_meter_top() -> usize {
    static TOP: OnceLock<usize> = OnceLock::new();
    *TOP.get_or_init(|| {
        std::env::var("VICTORY_PASS_METER_TOP")
            .ok()
            .and_then(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(if pass_meter() { 64 } else { 48 })
    })
}

fn desired_pairs(detailed: bool) -> u32 {
    if detailed { PAIRS_DETAILED } else { PAIRS_BASE }
}

fn make() -> Option<Meter> {
    let host = crate::host::host()?;
    let device = &host.device;
    let pairs = desired_pairs(pipelines());
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(pairs) * 16,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation; the buffer is mapped once and stays so.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                    Count: pairs * 2,
                    NodeMask: 0,
                },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(
                &readback,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )
            .ok()?;
        let (heap, back) = (heap?, back?);
        let mut mapped = std::ptr::null_mut();
        back.Map(0, None, Some(&mut mapped)).ok()?;
        let frequency = host.timestamp_frequency();
        if mapped.is_null() || frequency == 0 {
            return None;
        }
        tracing::info!(
            pairs,
            pass_meter = pass_meter(),
            pipelines = pipelines(),
            "the card's time is measured by kind of list, a timestamp where each list begins and ends (VICTORY_CARD_METER=0: not)"
        );
        Some(Meter {
            heap,
            back,
            mapped: mapped as usize,
            frequency,
            pairs,
            next: 0,
            guard: SpanGuard::default(),
            pending: Default::default(),
            names: Default::default(),
            by_name: Default::default(),
            by_pipeline: Default::default(),
            prelude_table: (0, 0),
            frames: 0,
            seen: vec![(0, 0); pairs as usize],
        })
    }
}

/// Returns `(bvh_gpu_us, prelude_gpu_us, unpaired_queries_dropped)` accumulated since the last 1s tick.
pub(crate) fn take_w4_gpu_us() -> (u64, u64, u64) {
    (
        W4_BVH_GPU_US.swap(0, Relaxed),
        W4_PRELUDE_GPU_US.swap(0, Relaxed),
        DROPPED_UNPAIRED.load(Relaxed),
    )
}

/// For the frame-rate line, over `frames` frames: the card's time per frame
/// by kind of list, as read since the last line (of the frames a moment ago,
/// see the module's notes).
pub(crate) fn line(frames: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    let [sync_us, syncs, check_us, checks, lists_us, lists] =
        [0, 1, 2, 3, 4, 5].map(|i| TOTALS[i].swap(0, Relaxed));
    let prelude_us = PANEL_PRELUDE_US.swap(0, Relaxed);
    let bvh_us = PANEL_BVH_US.swap(0, Relaxed);
    let pass_samples = PASS_SAMPLES.swap(0, Relaxed);
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let mut pass_ms = [0.0f64; GpuPass::COUNT];
    for (dst, slot) in pass_ms.iter_mut().zip(&PASS_US) {
        *dst = ms(slot.swap(0, Relaxed));
    }
    crate::panel_stats::set_gpu_pass_ms(ms(lists_us), ms(sync_us), ms(check_us));
    crate::panel_stats::set_gpu_pass_breakdown(
        pass_samples > 0,
        pass_ms,
        ms(prelude_us),
        ms(bvh_us),
    );
    tracing::info!(
        "the card's time per frame by kind of list (card meter, read a second after the frames): {:.1} ms in the title's \
         {:.0} lists and our present copies, {:.1} ms in {:.0} of our lists that bring the card's copies up to date, \
         {:.1} ms in {:.0} of our compare lists",
        ms(lists_us),
        lists as f64 / frames,
        ms(sync_us),
        syncs as f64 / frames,
        ms(check_us),
        checks as f64 / frames
    );
}

/// Purges any open query pairs recorded on `list` before `Reset()` or unsubmitted discard.
pub(crate) fn abandon_list(list: &ID3D12GraphicsCommandList) {
    if !on() {
        return;
    }
    let list_ptr = list.as_raw() as usize;
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(m)) = meter.as_mut() {
        let _ = m.guard.abandon_list(list_ptr);
    }
}

/// A Direct list or sub-span of `kind` begins here: the first timestamp of a pair.
pub(crate) fn begin(list: &ID3D12GraphicsCommandList, kind: Kind) -> Span {
    if !on() {
        return Span::NONE;
    }
    // Hard D3D12 command-list type guard: `D3D12_QUERY_HEAP_TYPE_TIMESTAMP` only pairs
    // cleanly on `D3D12_COMMAND_LIST_TYPE_DIRECT` (0).
    if unsafe { list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return Span::NONE;
    }
    let list_ptr = list.as_raw() as usize;
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = meter.get_or_insert_with(make) else {
        return Span::NONE;
    };
    // The ring must not come round to pairs that were not read yet.
    if m.pending.len() as u32 >= m.pairs - 64 {
        return Span::NONE;
    }
    let pair = m.next;
    m.next = (m.next + 1) % m.pairs;
    m.guard.record_open(pair, list_ptr);
    m.pending.push_back((pair, kind, std::time::Instant::now()));
    // SAFETY: an open Direct list and our query heap.
    unsafe { list.EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, pair * 2) };
    Span(pair)
}

/// The span ends here: the pair's second timestamp, and both go to the
/// read-back buffer when the card has run the list. Guaranteed no-op if `span`
/// was not opened on this exact `ID3D12GraphicsCommandList` since its last `Reset()`.
pub(crate) fn end(list: &ID3D12GraphicsCommandList, span: Span) {
    if span.0 == u32::MAX {
        return;
    }
    let list_ptr = list.as_raw() as usize;
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(m)) = meter.as_mut() else {
        return;
    };
    if !m.guard.try_close(span.0, list_ptr) {
        DROPPED_UNPAIRED.fetch_add(1, Relaxed);
        return;
    }
    // SAFETY: verified open on this exact Direct list since last Reset(), our heap
    // and our read-back buffer, the pair's own sixteen bytes of it.
    unsafe {
        list.EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, span.0 * 2 + 1);
        list.ResolveQueryData(
            &m.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            span.0 * 2,
            2,
            &m.back,
            u64::from(span.0) * 16,
        );
    }
}

/// Begins a per-pipeline / per-shader span on `list`, tagging whether the bound PSO is a `has_bvh` shader.
pub(crate) fn begin_pipeline(
    list: &ID3D12GraphicsCommandList,
    name: String,
    is_bvh: bool,
) -> Span {
    let span = begin(list, Kind::Pipeline { bvh: is_bvh });
    if span.0 != u32::MAX {
        let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Some(m)) = meter.as_mut() {
            m.names.insert(span.0, name);
        }
    }
    span
}

/// [`end`] for one of the title's lists, with what it mostly is: the
/// pipelines it binds (`names`, in order, as the list keeps them).
pub(crate) fn end_named(
    list: &ID3D12GraphicsCommandList,
    span: Span,
    names: &BTreeSet<String>,
) {
    if span.0 == u32::MAX {
        return;
    }
    let list_ptr = list.as_raw() as usize;
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(m)) = meter.as_mut() else {
        return;
    };
    if !m.guard.try_close(span.0, list_ptr) {
        DROPPED_UNPAIRED.fetch_add(1, Relaxed);
        return;
    }
    // SAFETY: verified open on this exact Direct list since last Reset().
    unsafe {
        list.EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, span.0 * 2 + 1);
        list.ResolveQueryData(
            &m.heap,
            D3D12_QUERY_TYPE_TIMESTAMP,
            span.0 * 2,
            2,
            &m.back,
            u64::from(span.0) * 16,
        );
    }
    m.names.insert(span.0, name_of(names));
}

/// A list's name in the table: how many pipelines it binds and the first
/// two of them (the set is in the order of the names, so a pass has the
/// same name every frame).
fn name_of(names: &BTreeSet<String>) -> String {
    let short = |n: &String| n.chars().take(60).collect::<String>();
    let mut first = names.iter();
    match (first.next(), first.next()) {
        (None, _) => "no pipeline (copies, clears, barriers)".to_string(),
        (Some(a), None) => format!("1 pipeline: {}", short(a)),
        (Some(a), Some(b)) => format!("{} pipelines: {} / {}", names.len(), short(a), short(b)),
    }
}

/// Microseconds between two timestamps of a clock of `frequency` ticks a
/// second; 0 if the second is not after the first (a pair the card has not
/// written, or a list that never ran).
fn micros(begin: u64, end: u64, frequency: u64) -> u64 {
    if end <= begin || frequency == 0 {
        return 0;
    }
    ((end - begin) as u128 * 1_000_000 / frequency as u128).min(10_000_000) as u64
}

/// The pairs recorded long enough ago are read and added to the totals the
/// frame-rate line prints ([`line`]). Called once a frame.
pub(crate) fn collect() {
    if !on() {
        return;
    }
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(m)) = meter.as_mut() else {
        return;
    };
    let now = std::time::Instant::now();
    while let Some(&(pair, kind, at)) = m.pending.front() {
        if now.duration_since(at) < AFTER {
            break;
        }
        m.pending.pop_front();
        // Ensure any stale unclosed open entry from >1s ago is retired.
        m.guard.open_on.remove(&pair);
        // SAFETY: the pair's sixteen bytes of the mapped read-back buffer;
        // the card wrote them long ago or never.
        let (begin, end) = unsafe {
            let p = (m.mapped as *const u64).add(pair as usize * 2);
            (p.read_volatile(), p.add(1).read_volatile())
        };
        if std::mem::replace(&mut m.seen[pair as usize], (begin, end)) == (begin, end) {
            m.names.remove(&pair);
            continue;
        }
        let us = micros(begin, end, m.frequency);
        match kind {
            Kind::Sync => {
                TOTALS[0].fetch_add(us, Relaxed);
                TOTALS[1].fetch_add(1, Relaxed);
            }
            Kind::Check => {
                TOTALS[2].fetch_add(us, Relaxed);
                TOTALS[3].fetch_add(1, Relaxed);
            }
            Kind::Prelude => {
                W4_PRELUDE_GPU_US.fetch_add(us, Relaxed);
                PANEL_PRELUDE_US.fetch_add(us, Relaxed);
                m.prelude_table.0 += 1;
                m.prelude_table.1 += us;
            }
            Kind::Lists => {
                TOTALS[4].fetch_add(us, Relaxed);
                TOTALS[5].fetch_add(1, Relaxed);
                if let Some(name) = m.names.remove(&pair) {
                    let e = m.by_name.entry(name).or_insert((0, 0));
                    e.0 += 1;
                    e.1 += us;
                }
            }
            Kind::Pipeline { bvh } => {
                if bvh {
                    W4_BVH_GPU_US.fetch_add(us, Relaxed);
                    PANEL_BVH_US.fetch_add(us, Relaxed);
                }
                if let Some(name) = m.names.remove(&pair) {
                    let e = m
                        .by_pipeline
                        .entry(name)
                        .or_insert_with_key(|k| (0, 0, classify_gpu_pass(k)));
                    e.0 += 1;
                    e.1 += us;
                    PASS_US[e.2 as usize].fetch_add(us, Relaxed);
                    PASS_SAMPLES.fetch_add(1, Relaxed);
                }
            }
        }
    }
    m.frames += 1;
    let report_every = if pass_meter() { 64 } else { 256 };
    if m.frames >= report_every {
        let frames = m.frames as f64;
        let top_n = pass_meter_top();
        let (pre_n, pre_us) = std::mem::take(&mut m.prelude_table);
        let mut table: Vec<(String, (u64, u64))> = m.by_name.drain().collect();
        table.sort_by_key(|&(_, (_, us))| std::cmp::Reverse(us));
        let all: u64 = table.iter().map(|&(_, (_, us))| us).sum();
        tracing::info!(
            "card time of the title's lists by what they bind, per frame over {} frames: {:.1} ms in {:.0} lists of {} kinds (plus {:.2} ms in {:.1} state preludes); the largest follow",
            m.frames,
            all as f64 / 1e3 / frames,
            table.iter().map(|&(_, (n, _))| n).sum::<u64>() as f64 / frames,
            table.len(),
            pre_us as f64 / 1e3 / frames,
            pre_n as f64 / frames,
        );
        for (name, (n, us)) in table.into_iter().take(top_n.min(48)) {
            tracing::info!(
                "  card {:6.2} ms a frame in {:5.1} lists: {name}",
                us as f64 / 1e3 / frames,
                n as f64 / frames
            );
        }
        if !m.by_pipeline.is_empty() {
            let mut table: Vec<(String, (u64, u64, GpuPass))> = m.by_pipeline.drain().collect();
            table.sort_by_key(|&(_, (_, us, _))| std::cmp::Reverse(us));
            let all: u64 = table.iter().map(|&(_, (_, us, _))| us).sum();
            tracing::info!(
                "card time by pipeline (from where it is bound to where the next is), per frame over {} frames: {:.1} ms in {:.0} bindings of {} pipelines; the largest {} follow",
                m.frames,
                all as f64 / 1e3 / frames,
                table.iter().map(|&(_, (n, _, _))| n).sum::<u64>() as f64 / frames,
                table.len(),
                top_n,
            );
            for (name, (n, us, _)) in table.into_iter().take(top_n) {
                tracing::info!(
                    "  pipeline {:6.2} ms a frame in {:6.1} bindings ({:7.1} us each): {name}",
                    us as f64 / 1e3 / frames,
                    n as f64 / frames,
                    us as f64 / n.max(1) as f64
                );
            }
        }
        m.frames = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_named_by_the_pipelines_it_binds() {
        let mut names = BTreeSet::new();
        assert_eq!(name_of(&names), "no pipeline (copies, clears, barriers)");
        names.insert("compute CS_Blur".to_string());
        assert_eq!(name_of(&names), "1 pipeline: compute CS_Blur");
        names.insert("mesh VS_A, pixel PS_B".to_string());
        names.insert("a".repeat(100));
        assert_eq!(
            name_of(&names),
            format!("3 pipelines: {} / compute CS_Blur", "a".repeat(60))
        );
    }

    #[test]
    fn a_pairs_length_is_in_microseconds_of_the_queues_clock() {
        assert_eq!(micros(1_000, 11_000, 10_000_000), 1_000);
        assert_eq!(micros(0, 25_000_000, 25_000_000), 1_000_000);
        // Not written, or the wrong way round: nothing.
        assert_eq!(micros(5, 5, 1_000), 0);
        assert_eq!(micros(9, 5, 1_000), 0);
        assert_eq!(micros(1, 2, 0), 0);
        // A stale second stamp from the ring's last round cannot add hours.
        assert_eq!(micros(1, u64::MAX, 1), 10_000_000);
    }

    #[test]
    fn span_guard_rejects_unpaired_reset_cross_list_and_double_closes() {
        let mut g = SpanGuard::default();
        let list_a = 0x1000usize;
        let list_b = 0x2000usize;

        // `Span::NONE` and unknown pairs never close:
        assert!(!g.try_close(Span::NONE.raw(), list_a));
        assert!(!g.try_close(7, list_a));

        // Open on list_a: closing on list_b is rejected, closing on list_a succeeds once,
        // and a second close is rejected:
        g.record_open(7, list_a);
        assert!(!g.try_close(7, list_b));
        assert!(g.try_close(7, list_a));
        assert!(!g.try_close(7, list_a));

        // Simulate `HostList::reset()` / `still_left_open()` wiping `list_a` without calling `close()`:
        // `pipeline_meter` pair 11 and `meter` pair 12 are invalidated by `abandon_list(list_a)`
        // and CANNOT emit a dangling `ResolveQueryData` after `list.Reset()`!
        g.record_open(11, list_a);
        g.record_open(12, list_a);
        g.record_open(13, list_b);
        assert_eq!(g.abandon_list(list_a), 2);
        assert!(!g.try_close(11, list_a));
        assert!(!g.try_close(12, list_a));
        // Unrelated `list_b` span stays intact:
        assert!(g.try_close(13, list_b));
    }

    #[test]
    fn detailed_mode_expands_ring_pairs_to_prevent_1s_wrap() {
        assert_eq!(desired_pairs(false), 32_768);
        assert_eq!(desired_pairs(true), 262_144);
    }

    #[test]
    fn classify_gpu_pass_matches_all_eight_categories_and_avoids_false_positives() {
        // Shadow
        assert_eq!(classify_gpu_pass("[BVH] [compute 0873f80dd84a3c5c (CS_RaytraceShadows_Mixed)]"), GpuPass::Shadow);
        assert_eq!(classify_gpu_pass("[BVH] [compute f607780aa8e502d0 (CS_IrradianceCache_ShadowTrace_WithFar)]"), GpuPass::Shadow);
        assert_eq!(classify_gpu_pass("VS_CSM_Cascade0 / PS_ShadowDepth"), GpuPass::Shadow);

        // G-Buffer / Geometry / Ped / Veh / Terrain / Decal / Foliage
        assert_eq!(classify_gpu_pass("[vertex 1234 (VS_GBuffer_Default), pixel 5678 (PS_GBuffer_Default)]"), GpuPass::GBuffer);
        assert_eq!(classify_gpu_pass("VS_PedSkin / PS_Ped_Default"), GpuPass::GBuffer);
        assert_eq!(classify_gpu_pass("VS_VehBody / PS_VehiclePaint"), GpuPass::GBuffer);
        assert_eq!(classify_gpu_pass("PS_Terrain_Blend"), GpuPass::GBuffer);
        assert_eq!(classify_gpu_pass("PS_Decal_RoadMark"), GpuPass::GBuffer);
        assert_eq!(classify_gpu_pass("VS_Foliage_Wind / PS_Geometry_Opaque"), GpuPass::GBuffer);

        // Light / Deferred / GI / Irradiance / AO / SSAO / Probes / Volumetrics / Fog / Sky / Cloud
        assert_eq!(classify_gpu_pass("CS_DeferredLighting_Tiled"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("[BVH] [compute f22a76fcb967ee59 (CS_ScreenProbes_TraceRays_BVH)]"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("CS_IrradianceCache_GatherVBuffer_WithFar"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("CS_GI_Update"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("CS_SSAO_Compute"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("CS_AO_Blur"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("CS_VolumetricFog_Inject"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("PS_SkyAtmosphere"), GpuPass::Light);
        assert_eq!(classify_gpu_pass("CS_CloudRaymarch"), GpuPass::Light);

        // Water / Ocean / River / tv_ / Transmission
        assert_eq!(classify_gpu_pass("PS_WaterSurface_High"), GpuPass::Water);
        assert_eq!(classify_gpu_pass("CS_OceanFFT_Simulate"), GpuPass::Water);
        assert_eq!(classify_gpu_pass("PS_RiverFlow"), GpuPass::Water);
        assert_eq!(classify_gpu_pass("PS_tv_water_refract"), GpuPass::Water);
        assert_eq!(classify_gpu_pass("CS_TransmissionPass"), GpuPass::Water);

        // Post / Tone / Bloom / DoF / TAA / AA / MotionBlur / Sharpen / SSR / Lens
        assert_eq!(classify_gpu_pass("CS_PostFX_Composite"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("PS_ToneMap_ACES"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("CS_Bloom_Downsample"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("CS_DOF_Bokeh"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("CS_TAA_Resolve"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("PS_AA_Edge"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("CS_MotionBlur_TileMax"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("CS_Sharpen_CAS"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("CS_SSR_Trace"), GpuPass::Post);
        assert_eq!(classify_gpu_pass("PS_LensFlare"), GpuPass::Post);

        // DLSS / FSR / Streamline / Upscale
        assert_eq!(classify_gpu_pass("CS_DLSS_Evaluate"), GpuPass::Dlss);
        assert_eq!(classify_gpu_pass("CS_FSR2_Accumulate"), GpuPass::Dlss);
        assert_eq!(classify_gpu_pass("Streamline_Reflex"), GpuPass::Dlss);
        assert_eq!(classify_gpu_pass("CS_TemporalUpscale"), GpuPass::Dlss);

        // UI / HUD / Scaleform / Font / ImGui / Bink / Movie
        assert_eq!(classify_gpu_pass("PS_UI_Blit"), GpuPass::Ui);
        assert_eq!(classify_gpu_pass("UIQuad"), GpuPass::Ui);
        assert_eq!(classify_gpu_pass("PS_HUD_Reticle"), GpuPass::Ui);
        assert_eq!(classify_gpu_pass("PS_Scaleform_Glyph"), GpuPass::Ui);
        assert_eq!(classify_gpu_pass("PS_Font_SDF"), GpuPass::Ui);
        assert_eq!(classify_gpu_pass("PS_ImGui_Draw"), GpuPass::Ui);
        assert_eq!(classify_gpu_pass("CS_Bink_Decode"), GpuPass::Ui);
        assert_eq!(classify_gpu_pass("PS_MovieOverlay"), GpuPass::Ui);

        // Other & false-positive resistance (hex hashes with `aa`, words containing `ui`/`ped`/`gi`/`ssr`)
        assert_eq!(classify_gpu_pass("[compute ce33eeaaf36bce05 (CS_FlushDummy)]"), GpuPass::Other);
        assert_eq!(classify_gpu_pass("[compute aa0123456789bcde]"), GpuPass::Other);
        assert_eq!(classify_gpu_pass("CS_BuildAcceleration"), GpuPass::Other);
        assert_eq!(classify_gpu_pass("CS_FluidSim_Step"), GpuPass::Other);
        assert_eq!(classify_gpu_pass("CS_SkippedDraws_BeginPassResolve"), GpuPass::Other);
        assert_eq!(classify_gpu_pass("no pipeline (copies, clears, barriers)"), GpuPass::Other);
    }
}
