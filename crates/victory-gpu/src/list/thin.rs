//! List calls that only write down their arguments (`VICTORY_THIN=1`); what
//! they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title makes 45,000 to 60,000 list calls a frame. Each was
//! translated inside the call, 3.5 us of it, 160 to 190 ms of processor time a
//! frame on the title's five recording threads; its own code between the calls
//! is a tenth of that. Nothing else of the title's frame could go on
//! meanwhile: recording took 55 of 65 ms, and behind it the card stood idle
//! for half the frame (timeline waits-3). On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a list
//! of ours ([`Recording::back`]) that the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), several
//! lists at a time. A submission goes into the line of submissions
//! (`crate::queue::behind`) as it was made, by the recordings' names; the
//! thread that serves the line goes on with it when they are translated.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the card of the console looks at when the list runs (descriptor heaps,
//! constants, upload memory, indirect arguments): it must stay as it is until
//! the list has run, and no fence behind the list is set before. What D3D12
//! reads at the call is copied at the call: the arrays and structures passed,
//! and the render target and depth views, whose slots may be written again
//! right after. Objects named (pipelines, resources) must live until the list
//! has run; a recording the title resets or releases without submitting it is
//! not run any further.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::descriptor::RtvRecord;
use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads.
const CHUNK: usize = 1024;
/// Words after which a stream is handed over under `VICTORY_W4_THIN_FAST=1`,
/// keeping whole medium command lists on one worker thread so `LIST_VIEWS`
/// and per-epoch caches are not wiped mid-recording.
const CHUNK_FAST: usize = 4096;

#[inline]
fn chunk_words() -> usize {
    if super::w4_thin_fast() { CHUNK_FAST } else { CHUNK }
}

/// Whether list calls are only written down (`VICTORY_THIN=1`; needs the line
/// of submissions, which it turns on).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wanted() && crate::host::host().is_some() && crate::queue::line_on() && {
            start();
            true
        }
    })
}

/// How a list that binds a pipeline of the title's decoration bake is
/// translated (`VICTORY_THIN_BAKE`; 2 when unset): 0, by our threads like
/// any other, as before; 1, at the title's calls from that bind on, until it
/// binds another pipeline, once what was written of the list before is
/// translated; 2, as 1, and once all that any list handed over before is
/// translated as well.
///
/// Why: the pass ahead of a bake draw (`crate::draw` `State::early_textures`)
/// uploads into the bake's list every texture slot due at that moment, and a
/// slot that is not due any more was taken by a list recorded, and so
/// submitted, before. That holds when each call is translated at the call.
/// Translated later and several lists at a time, a list recorded after the
/// bake's (and submitted after it) could take a slot first: the bake then
/// sampled a texture whose upload had not run, blocks of coloured noise baked
/// into clothes for the whole scene (the opening of a new game: run
/// intro-s-fino against intro-s-grosso). A frame has a handful of bake draws.
fn in_order() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_THIN_BAKE").ok().as_deref().map(str::trim) {
        Some("0") => 0,
        Some("1") => 1,
        _ => 2,
    })
}

/// Whether a draw with `pipeline` bound is translated at the call
/// ([`in_order`]).
fn bakes(pipeline: This) -> bool {
    #[cfg(not(test))]
    let bakes = |p| crate::draw::bake_pipeline(p);
    #[cfg(test)]
    let bakes = |p| {
        let _ = crate::draw::bake_pipeline;
        p == tests::BAKE
    };
    in_order() > 0 && !pipeline.is_null() && bakes(pipeline)
}

/// Whether it is asked for.
pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN").is_some_and(|v| v == "1"))
}

const SHADOW_ROOT_SLOTS: usize = 32;
const SHADOW_CONST_WORDS: usize = 16;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ShadowRoot {
    #[default]
    Unknown,
    Empty,
    /// `(handle, fill_seq)` where `fill_seq != 0` tags a Group 11 table fill so
    /// a freshly refilled table at the same `handle` is never falsely elided.
    Table(u64, u64),
    View(u64),
    Constants {
        min_len: u8,
        exact_len: bool,
        known_mask: u16,
        vals: [u32; SHADOW_CONST_WORDS],
    },
}

/// Per-front-list shadow of pure `with_binding` state (`VICTORY_W4_THIN_FAST=1`).
/// Only elides calls that are guaranteed pure no-ops on `crate::draw::State`
/// (including zero change to `State::rebinds` and `HostList::title_calls`).
struct FrontShadow {
    active: bool,
    pipeline: Option<usize>,
    heaps: Option<(u8, [usize; 2])>,
    graphics: [ShadowRoot; SHADOW_ROOT_SLOTS],
    compute: [ShadowRoot; SHADOW_ROOT_SLOTS],
    index: Option<IndexView>,
    vertex: [Option<VertexView>; 32],
}

impl FrontShadow {
    fn new_unknown_active() -> Box<Self> {
        Box::new(Self {
            active: true,
            pipeline: None,
            heaps: None,
            graphics: [ShadowRoot::Unknown; SHADOW_ROOT_SLOTS],
            compute: [ShadowRoot::Unknown; SHADOW_ROOT_SLOTS],
            index: None,
            vertex: [None; 32],
        })
    }

    fn reset(&mut self, pipeline: usize) {
        self.active = true;
        self.pipeline = Some(pipeline);
        self.heaps = Some((0, [0, 0]));
        self.graphics = [ShadowRoot::Empty; SHADOW_ROOT_SLOTS];
        self.compute = [ShadowRoot::Empty; SHADOW_ROOT_SLOTS];
        self.index = Some(IndexView::default());
        self.vertex = [Some(VertexView::default()); 32];
    }

    #[inline]
    fn invalidate(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        self.pipeline = None;
        self.heaps = None;
        self.graphics = [ShadowRoot::Unknown; SHADOW_ROOT_SLOTS];
        self.compute = [ShadowRoot::Unknown; SHADOW_ROOT_SLOTS];
        self.index = None;
        self.vertex = [None; 32];
    }

    #[inline]
    fn roots_mut(&mut self, compute: bool) -> &mut [ShadowRoot; SHADOW_ROOT_SLOTS] {
        if compute { &mut self.compute } else { &mut self.graphics }
    }
}

/// What a title list keeps: the recording being written and the words of it
/// not handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    closed: bool,
    submitted: bool,
    /// Calls are translated here, at the call ([`in_order`]).
    here: bool,
    /// Where in `words` the call [`Self::put`] wrote last begins.
    last: Option<usize>,
    shadow: Option<Box<FrontShadow>>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    #[inline]
    fn invalidate_shadow(&mut self) {
        if let Some(shadow) = &mut self.shadow {
            shadow.invalidate();
        }
    }

    #[inline]
    fn shadow_mut(&mut self) -> &mut FrontShadow {
        let shadow = self.shadow.get_or_insert_with(FrontShadow::new_unknown_active);
        shadow.active = true;
        shadow
    }

    #[inline]
    fn same_pipeline(&self, pipeline: usize) -> bool {
        self.shadow
            .as_ref()
            .is_some_and(|s| s.active && s.pipeline == Some(pipeline))
    }

    #[inline]
    fn note_pipeline(&mut self, pipeline: usize) {
        self.shadow_mut().pipeline = Some(pipeline);
    }

    #[inline]
    fn same_or_note_heaps(&mut self, heaps: &[This]) -> bool {
        let s = self.shadow_mut();
        if heaps.len() > 2 {
            s.heaps = None;
            return false;
        }
        let mut arr = [0usize; 2];
        for (i, &h) in heaps.iter().enumerate() {
            arr[i] = h as usize;
        }
        let key = (heaps.len() as u8, arr);
        if s.heaps == Some(key) {
            return true;
        }
        s.heaps = Some(key);
        false
    }

    #[inline]
    fn same_or_note_table(
        &mut self,
        compute: bool,
        slot: u32,
        handle: u64,
        fill_seq: Option<u64>,
    ) -> bool {
        let Some(entry) = self.shadow_mut().roots_mut(compute).get_mut(slot as usize) else {
            return false;
        };
        if let Some(seq) = fill_seq {
            // A freshly refilled table carries a unique monotonic `seq`: never elide it
            // against an older bind of the same `handle`, and record the new `(handle, seq)`.
            let same = *entry == ShadowRoot::Table(handle, seq);
            *entry = ShadowRoot::Table(handle, seq);
            return same;
        }
        if matches!(*entry, ShadowRoot::Table(prev_handle, _) if prev_handle == handle) {
            return true;
        }
        *entry = ShadowRoot::Table(handle, 0);
        false
    }

    #[inline]
    fn same_or_note_view(&mut self, compute: bool, slot: u32, address: u64) -> bool {
        let Some(entry) = self.shadow_mut().roots_mut(compute).get_mut(slot as usize) else {
            return false;
        };
        if *entry == ShadowRoot::View(address) {
            return true;
        }
        *entry = ShadowRoot::View(address);
        false
    }

    fn same_or_note_constants(
        &mut self,
        compute: bool,
        slot: u32,
        total_count: usize,
        prefix: &[u32],
        offset: usize,
    ) -> bool {
        let Some(entry) = self.shadow_mut().roots_mut(compute).get_mut(slot as usize) else {
            return false;
        };
        let end = offset.saturating_add(total_count);
        let mask_range = |from: usize, to: usize| -> u16 {
            let from = from.min(SHADOW_CONST_WORDS);
            let to = to.min(SHADOW_CONST_WORDS);
            if from >= to {
                0
            } else {
                (((1u32 << (to - from)) - 1) << from) as u16
            }
        };
        match entry {
            ShadowRoot::Constants { min_len, exact_len, known_mask, vals } => {
                if end <= usize::from(*min_len) && end <= SHADOW_CONST_WORDS {
                    let needed = mask_range(offset, end);
                    if (*known_mask & needed) == needed && vals[offset..end] == prefix[..total_count] {
                        return true;
                    }
                }
                let old_min = usize::from(*min_len);
                if end > old_min {
                    for v in vals.iter_mut().take(end.min(SHADOW_CONST_WORDS)).skip(old_min.min(SHADOW_CONST_WORDS)) {
                        *v = 0;
                    }
                    if *exact_len {
                        *known_mask |= mask_range(old_min, end);
                    }
                    *min_len = end.min(usize::from(u8::MAX)) as u8;
                }
                let copy_end = end.min(SHADOW_CONST_WORDS);
                if offset < copy_end {
                    let n = copy_end - offset;
                    vals[offset..copy_end].copy_from_slice(&prefix[..n]);
                    *known_mask |= mask_range(offset, copy_end);
                }
                false
            }
            ref prev => {
                let zero_filled = !matches!(prev, ShadowRoot::Unknown);
                let mut vals = [0u32; SHADOW_CONST_WORDS];
                let mut known_mask = if zero_filled { mask_range(0, end) } else { 0 };
                let copy_end = end.min(SHADOW_CONST_WORDS);
                if offset < copy_end {
                    let n = copy_end - offset;
                    vals[offset..copy_end].copy_from_slice(&prefix[..n]);
                    known_mask |= mask_range(offset, copy_end);
                }
                *entry = ShadowRoot::Constants {
                    min_len: end.min(usize::from(u8::MAX)) as u8,
                    exact_len: zero_filled,
                    known_mask,
                    vals,
                };
                false
            }
        }
    }

    #[inline]
    fn same_or_note_index(&mut self, view: IndexView) -> bool {
        let s = self.shadow_mut();
        if s.index == Some(view) {
            return true;
        }
        s.index = Some(view);
        false
    }

    fn same_or_note_vertex_clear(&mut self, start: u32, count: u32) -> bool {
        let s = self.shadow_mut();
        let from = (start as usize).min(32);
        let to = from.saturating_add(count as usize).min(32);
        let empty = Some(VertexView::default());
        if s.vertex[from..to].iter().all(|&slot| slot == empty) {
            return true;
        }
        for slot in &mut s.vertex[from..to] {
            *slot = empty;
        }
        false
    }

    fn same_or_note_vertex(&mut self, start: u32, count: u32, views: *const VertexView) -> bool {
        let s = self.shadow_mut();
        let from = (start as usize).min(32);
        let to = from.saturating_add(count as usize).min(32);
        let n = to - from;
        let mut incoming = [VertexView::default(); 32];
        for (i, dst) in incoming[..n].iter_mut().enumerate() {
            // SAFETY: `views` is non-null and holds at least `count` (`>= n`) items.
            *dst = unsafe { views.add(i).read_unaligned() };
        }
        if s.vertex[from..to]
            .iter()
            .zip(&incoming[..n])
            .all(|(&held, &next)| held == Some(next))
        {
            return true;
        }
        for (slot, &next) in s.vertex[from..to].iter_mut().zip(&incoming[..n]) {
            *slot = Some(next);
        }
        false
    }

    /// Lets go of the recording there is: one never submitted is not run any
    /// further.
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
        self.last = None;
        self.invalidate_shadow();
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        let recording = Arc::new(Recording::new(kind));
        {
            let mut live = held(&LIVE);
            if live.len() >= 256 && live.len().is_power_of_two() {
                live.retain(|r| r.strong_count() > 0);
            }
            live.push(Arc::downgrade(&recording));
        }
        self.recording = Some(recording);
        self.closed = false;
        self.submitted = false;
        self.here = false;
        self.bound(bakes(pipeline));
        self.put(RESET, &[pipeline as u64]);
        if super::w4_thin_fast() {
            self.shadow_mut().reset(pipeline as usize);
        } else {
            self.invalidate_shadow();
        }
    }

    /// A pipeline is bound: whether one of the bake's ([`in_order`]). From
    /// one on calls are translated at the call, once what is due before is
    /// translated; from another one on they are written down again.
    fn bound(&mut self, bakes: bool) {
        if bakes == self.here || self.closed {
            return;
        }
        if !bakes {
            self.here = false;
            return;
        }
        let Some(recording) = self.recording.clone() else { return };
        self.hand_over();
        let began = std::time::Instant::now();
        if in_order() >= 2 {
            let live: Vec<Arc<Recording>> = held(&LIVE).iter().filter_map(std::sync::Weak::upgrade).collect();
            for other in live.iter().filter(|r| !Arc::ptr_eq(r, &recording)) {
                other.caught_up();
            }
        }
        recording.caught_up();
        STATS[5].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        self.here = true;
    }

    /// Translates what was written just now, here ([`Self::here`]).
    fn run_here(&mut self) {
        let Some(recording) = &self.recording else { return };
        let words = std::mem::take(&mut self.words);
        self.last = None;
        let count_mesh = victory_shader::emit::w2_bake_parity_mask()
            & victory_shader::emit::W2_BAKE_THIN_IN_ORDER
            != 0;
        let draw = words.first().is_some_and(|&w| {
            let op = w & 0xffff;
            op == Plain::DRAW as u64
                || op == Plain::DRAW_INDEXED as u64
                || op == Plain::EXECUTE_INDIRECT as u64
                || (count_mesh && (op == Plain::DISPATCH_MESH as u64 || op == Plain::DISPATCH_MESH_X as u64))
        });
        STATS[4].fetch_add(u64::from(draw), Relaxed);
        recording.translate_one(words);
    }

    #[inline]
    fn put(&mut self, op: u64, args: &[u64]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if !super::w4_thin_fast() {
            self.invalidate_shadow();
        }
        if coalesce() && repeats(&self.words, self.last, op, args) {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
        self.last = Some(self.words.len());
        self.words.push(op | (args.len() as u64) << 16);
        self.words.extend_from_slice(args);
        if self.here {
            self.run_here();
        } else if self.words.len() >= chunk_words() {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if !super::w4_thin_fast() {
            self.invalidate_shadow();
        }
        let at = self.words.len();
        self.last = None;
        self.words.push(0);
        self.words.extend_from_slice(args);
        for blob in blobs {
            let from = self.words.len();
            self.words.resize(from + blob.len().div_ceil(8), 0);
            // SAFETY: the words just made hold the bytes; plain data.
            unsafe {
                std::ptr::copy_nonoverlapping(blob.as_ptr(), self.words.as_mut_ptr().add(from).cast(), blob.len())
            };
        }
        let len = (self.words.len() - at - 1) as u64;
        self.words[at] = op | len << 16;
        if self.here {
            self.run_here();
        } else if self.words.len() >= chunk_words() {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = held(&WORDS).pop().unwrap_or_else(|| Vec::with_capacity(chunk_words() + 256));
        let words = std::mem::replace(&mut self.words, fresh);
        self.last = None;
        CHUNKS.fetch_add(1, Relaxed);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            inner.handed += 1;
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if schedule {
            {
                let mut ready = held(&READY);
                ready.push_back(recording.clone());
                crate::timeline::point("recording queued", std::sync::Arc::as_ptr(recording) as u64);
            }
            WORK.notify_one();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put(CLOSE, &[]);
        self.closed = true;
        self.hand_over();
        self.invalidate_shadow();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Vec<Vec<u64>>> = Mutex::new(Vec::new());
/// Recordings with words to translate.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();
/// The recordings begun, for [`Front::bound`] (some are gone).
static LIVE: Mutex<Vec<std::sync::Weak<Recording>>> = Mutex::new(Vec::new());
/// Lists of ours nobody uses, closed.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
/// Since the last line of the log: streams handed over; calls translated and
/// the microseconds that took (all threads), recordings translated, and
/// recordings let go of in the middle; draws of the bake translated at the
/// call ([`in_order`]) and the microseconds the title waited before them.
static CHUNKS: AtomicU64 = AtomicU64::new(0);
static STATS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Per-call THIN worker translation profiler (`VICTORY_THIN_PROFILE=1`, default OFF).
/// Checked once per chunk in [`Recording::translate_on`], so when OFF the per-call
/// translation loop executes zero extra instructions and touches zero extra atomics.
#[inline]
fn profile_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_THIN_PROFILE").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "VICTORY_THIN_PROFILE on: profiling THIN worker translation by call type (draw/dispatch/set-table/set-CB/barrier)"
            );
        }
        on
    })
}

#[repr(usize)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallKind {
    Draw = 0,
    Indirect = 1,
    Dispatch = 2,
    SetTable = 3,
    SetCb = 4,
    SetView = 5,
    Barrier = 6,
    State = 7,
    Other = 8,
}

impl CallKind {
    const COUNT: usize = 9;
    const NAMES: [&'static str; Self::COUNT] = [
        "draw",
        "indirect",
        "dispatch",
        "set-table",
        "set-CB",
        "set-view",
        "barrier",
        "state",
        "other",
    ];
}

static PROFILE_COUNTS: [AtomicU64; CallKind::COUNT] = [const { AtomicU64::new(0) }; CallKind::COUNT];
static PROFILE_NS: [AtomicU64; CallKind::COUNT] = [const { AtomicU64::new(0) }; CallKind::COUNT];

#[inline]
const fn call_kind(op: u64) -> CallKind {
    match op {
        op if op == Plain::DRAW as u64
            || op == Plain::DRAW_INDEXED as u64
            || op == Plain::DISPATCH_MESH as u64
            || op == Plain::DISPATCH_MESH_X as u64 => CallKind::Draw,
        op if op == Plain::EXECUTE_INDIRECT as u64 => CallKind::Indirect,
        op if op == Plain::DISPATCH as u64 || op == Plain::DISPATCH_X as u64 => CallKind::Dispatch,
        op if op == Plain::COMPUTE_TABLE as u64
            || op == Plain::GRAPHICS_TABLE as u64
            || op == COMPUTE_TABLE_FILLED
            || op == GRAPHICS_TABLE_FILLED
            || op == COMPUTE_TABLE_LS
            || op == GRAPHICS_TABLE_LS => CallKind::SetTable,
        op if op == Plain::COMPUTE_CONSTANT as u64
            || op == Plain::GRAPHICS_CONSTANT as u64
            || op == COMPUTE_CONSTANTS
            || op == GRAPHICS_CONSTANTS => CallKind::SetCb,
        op if op == Plain::COMPUTE_VIEW as u64 || op == Plain::GRAPHICS_VIEW as u64 => {
            CallKind::SetView
        }
        op if op == BARRIER
            || op == BARRIER_GROUPS
            || op == Plain::SYNC_CACHE as u64
            || op == Plain::SYNC as u64
            || op == Plain::WRITE32 as u64
            || op == Plain::WRITE64 as u64
            || op == Plain::WAIT_VALUE as u64
            || op == Plain::WAIT_VALUE64 as u64 => CallKind::Barrier,
        op if op == Plain::TOPOLOGY as u64
            || op == Plain::STENCIL_REF as u64
            || op == Plain::DEPTH_BOUNDS as u64
            || op == Plain::SET_PIPELINE as u64
            || op == Plain::CLEAR_STATE as u64
            || op == Plain::SAMPLE_MASK as u64
            || op == VIEWPORTS
            || op == SCISSORS
            || op == BLEND_FACTOR
            || op == HEAPS
            || op == INDEX_BUFFER
            || op == VERTEX_BUFFERS
            || op == TARGETS => CallKind::State,
        _ => CallKind::Other,
    }
}

#[inline]
fn record_profile_batch(counts: &[u64; CallKind::COUNT], ns: &[u64; CallKind::COUNT]) {
    for k in 0..CallKind::COUNT {
        if counts[k] != 0 {
            PROFILE_COUNTS[k].fetch_add(counts[k], Relaxed);
            PROFILE_NS[k].fetch_add(ns[k], Relaxed);
        }
    }
}

fn format_profile_line(
    counts: &[u64; CallKind::COUNT],
    ns: &[u64; CallKind::COUNT],
    frames: f64,
) -> String {
    let f = frames.max(1.0);
    let mut parts = Vec::with_capacity(CallKind::COUNT);
    for (k, name) in CallKind::NAMES.iter().enumerate() {
        let count = counts[k];
        let total_ns = ns[k];
        let calls_f = count as f64 / f;
        let us_f = total_ns as f64 / 1000.0 / f;
        let us_call = if count > 0 {
            total_ns as f64 / 1000.0 / count as f64
        } else {
            0.0
        };
        parts.push(format!("{name}: {calls_f:.0}/f {us_f:.0}us/f ({us_call:.2}us/c)"));
    }
    format!("VICTORY_THIN_PROFILE (per frame, all threads): {}", parts.join(" | "))
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One recording of a title list: what was written of it and not translated
/// yet, and the list of ours it goes to.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    moved: Condvar,
    abandoned: AtomicBool,
    /// When the title last submitted it (`crate::heap_twin::stamp`; 0
    /// without the twin).
    pub(crate) twin_seq: AtomicU64,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
    /// Streams handed over, and of them translated (in order).
    handed: u64,
    translated: u64,
    /// Threads waiting in [`Recording::caught_up`].
    waiters: u32,
    /// Microseconds of translation so far.
    #[cfg(feature = "diagnostics")]
    us: u64,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            twin_seq: AtomicU64::new(0),
        }
    }

    pub(crate) fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// Waits until it is translated.
    pub(crate) fn wait(&self) {
        let mut inner = held(&self.inner);
        while !self.done() {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// The list of ours it went to (null: it was never begun).
    pub(crate) fn back(&self) -> This {
        held(&self.inner).back as This
    }

    /// Translates what there is.
    fn run(&self) {
        loop {
            let (chunk, back) = {
                let mut inner = held(&self.inner);
                let Some(chunk) = inner.chunks.pop_front() else {
                    inner.scheduled = false;
                    return;
                };
                if inner.back == 0 {
                    inner.back = back_list(self.kind) as usize;
                }
                (chunk, inner.back as This)
            };
            let closed = self.translate_on(back, &chunk);
            self.translated(chunk, closed, true);
        }
    }

    /// Waits until all that was handed over of it by now is translated.
    fn caught_up(&self) {
        let mut inner = held(&self.inner);
        let target = inner.handed;
        inner.waiters += 1;
        while inner.translated < target {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
        inner.waiters -= 1;
    }

    /// Translates `words` here: nothing of it is handed over nor being
    /// translated elsewhere ([`Front::here`]).
    fn translate_one(&self, words: Vec<u64>) {
        let back = {
            let mut inner = held(&self.inner);
            if inner.back == 0 {
                inner.back = back_list(self.kind) as usize;
            }
            inner.back as This
        };
        let closed = self.translate_on(back, &words);
        self.translated(words, closed, false);
    }

    /// [`translate`] of a stream, counted; whether it closed the list.
    fn translate_on(&self, back: This, stream: &[u64]) -> bool {
        let began = std::time::Instant::now();
        let span = crate::timeline::span("translate list chunk");
        #[cfg(not(test))]
        let (calls, closed) = if profile_on() {
            translate_profiled(back, stream, || self.abandoned.load(Acquire))
        } else {
            translate(back, stream, || self.abandoned.load(Acquire))
        };
        #[cfg(test)]
        let (calls, closed) = tests::translate(back, stream);
        span.end();
        let us = began.elapsed().as_micros() as u64;
        STATS[0].fetch_add(calls, Relaxed);
        STATS[1].fetch_add(us, Relaxed);
        crate::panel_stats::add_thin(us, calls);
        #[cfg(feature = "diagnostics")]
        if repeat::on() {
            held(&self.inner).us += us;
        }
        closed
    }

    /// A stream is translated (`handed`: one that was handed over).
    fn translated(&self, chunk: Vec<u64>, closed: bool, handed: bool) {
        let mut inner = held(&self.inner);
        inner.kept.push(chunk);
        if handed {
            inner.translated += 1;
            if inner.waiters > 0 {
                self.moved.notify_all();
            }
        }
        if closed {
            inner.closed = true;
            let kept = std::mem::take(&mut inner.kept);
            crate::timeline::point("recording closed", std::ptr::from_ref(self) as u64);
            #[cfg(feature = "diagnostics")]
            let us = std::mem::take(&mut inner.us);
            self.done.store(true, Release);
            self.moved.notify_all();
            drop(inner);
            #[cfg(feature = "diagnostics")]
            if repeat::on() {
                repeat::closed(&kept, us);
            }
            give_back(kept);
            STATS[2].fetch_add(1, Relaxed);
            // (Not in the tests, which have no line.)
            #[cfg(test)]
            let _ = crate::queue::line_moved;
            #[cfg(not(test))]
            crate::queue::line_moved();
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                STATS[3].fetch_add(1, Relaxed);
                super::close(inner.back as This);
            }
            held(&BACKS).push(inner.back);
        }
    }
}

fn give_back(streams: Vec<Vec<u64>>) {
    let mut words = held(&WORDS);
    for mut s in streams {
        if words.len() < 1024 && s.capacity() <= 16 * CHUNK {
            s.clear();
            words.push(s);
        }
    }
}

/// A list of ours, closed (in the tests: none).
#[cfg(test)]
fn back_list(_kind: u32) -> This {
    std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast()
}

/// A list of ours, closed.
#[cfg(not(test))]
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    let list: This = Box::into_raw(super::boxed(kind, std::ptr::null(), false)).cast_const().cast();
    super::close(list);
    list
}

fn start() {
    let threads = std::env::var("VICTORY_THIN_THREADS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(8usize).clamp(1, 32);
    for i in 0..threads {
        let worker = move || {
            crate::cores::keep_list_worker("victory-list");
            crate::queue::no_drain_here();
            loop {
                let recording = {
                    let mut ready = held(&READY);
                    loop {
                        match ready.pop_front() {
                            Some(r) => break r,
                            None => ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner()),
                        }
                    }
                };
                crate::timeline::point("recording dequeued", std::sync::Arc::as_ptr(&recording) as u64);
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recording.run())).is_err() {
                    crate::host::fail(format_args!("a thread that translates lists panicked"));
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("victory-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "a thread less to translate lists");
        }
    }
    tracing::info!(threads, "list calls are written down and translated by threads of ours (VICTORY_THIN=1)");
    let _ = profile_on();
    crate::descriptor::stage::init();
}

/// The recordings of submitted lists, in order (one that was not begun is left
/// out).
pub(crate) fn submitted(lists: &[This]) -> Arc<[Arc<Recording>]> {
    let seq = crate::heap_twin::stamp();
    lists
        .iter()
        .filter(|l| !l.is_null())
        .filter_map(|&l| {
            // SAFETY: the title passes its lists, which nobody records into now.
            let front = unsafe { &mut (*l.cast_mut().cast::<List>()).thin };
            front.close();
            front.submitted = true;
            if let Some(r) = &front.recording {
                r.twin_seq.store(seq, std::sync::atomic::Ordering::SeqCst);
            }
            front.recording.clone()
        })
        .collect()
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !wanted() || !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "list calls translated by threads of ours per frame (VICTORY_THIN): {:.0} in {:.1} ms (all threads), {:.1} lists, {:.1} pieces; left in the middle {:.2}; bake draws translated at the call {:.2} ({:.0} since the last line), the title waited {:.2} ms a frame before them (VICTORY_THIN_BAKE={}); repeated state calls left out {:.0}",
        s[0],
        s[1] / 1000.0,
        s[2],
        CHUNKS.swap(0, Relaxed) as f64 / frames,
        s[3],
        s[4],
        s[4] * frames,
        s[5] / 1000.0,
        in_order(),
        REPEATS.swap(0, Relaxed) as f64 / frames
    );
    if profile_on() {
        let mut counts = [0u64; CallKind::COUNT];
        let mut ns = [0u64; CallKind::COUNT];
        for k in 0..CallKind::COUNT {
            counts[k] = PROFILE_COUNTS[k].swap(0, Relaxed);
            ns[k] = PROFILE_NS[k].swap(0, Relaxed);
        }
        tracing::info!("{}", format_profile_line(&counts, &ns, frames));
    }
    #[cfg(feature = "diagnostics")]
    if repeat::on() {
        repeat::line(frames);
    }
}

#[inline]
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64, This);
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// Whether a state call written again right after itself is left out of the
/// stream (`VICTORY_THIN_COALESCE=1`, off by default).
fn coalesce() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_COALESCE").is_some_and(|v| v == "1"))
}

/// Calls left out as repeats since the last line of the log.
static REPEATS: AtomicU64 = AtomicU64::new(0);

/// Whether the call `op` with `args` is the one that begins at `last` in
/// `words` once more, with nothing written since, and run twice in a row it
/// does what it does run once: true of the plain ops up to `SET_PIPELINE`
/// (root arguments, the pipeline, topology, stencil reference, depth
/// bounds). Draws, dispatches, copies, writes and waits behind them do their
/// work each time and are never left out.
fn repeats(words: &[u64], last: Option<usize>, op: u64, args: &[u64]) -> bool {
    op <= Plain::SET_PIPELINE as u64
        && last.is_some_and(|at| {
            words.len() == at + 1 + args.len()
                && words[at] == op | (args.len() as u64) << 16
                && words[at + 1..] == *args
        })
}

/// The methods whose arguments are all plain values: the one the title calls,
/// and the call made of it later.
macro_rules! plain {
    ($($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($op),* , END }
        $(pub(super) extern "system" fn $name(this: This $(, $a: $t)*) {
            front(this).put(Plain::$op as u64, &[$(Word::word($a)),*]);
        })*
        /// Whether `op` was one of them; done on `list`.
        #[inline]
        fn run_plain(op: u64, list: This, w: &[u64]) -> bool {
            match op {
                $(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    $was(list $(, $a)*);
                })*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    COMPUTE_TABLE put_compute_table = state::compute_table, (slot: u32, handle: u64);
    GRAPHICS_TABLE put_graphics_table = state::graphics_table, (slot: u32, handle: u64);
    COMPUTE_CONSTANT put_compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT put_graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW put_compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW put_graphics_view = state::graphics_view, (slot: u32, address: u64);
    COMPUTE_SRV_SIZED put_compute_srv_sized = state::compute_srv_sized, (slot: u32, address: u64, size: u64);
    GRAPHICS_SRV_SIZED put_graphics_srv_sized = state::graphics_srv_sized, (slot: u32, address: u64, size: u64);
    SET_PIPELINE put_pipeline = super::set_pipeline, (pipeline: This);
    CLEAR_STATE put_clear_state = super::clear_state, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u64);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC sync = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
    SAMPLE_MASK sample_mask = super::sample_mask_x, (mask: u64);
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
/// Work of ours (`super::external`), boxed.
const EXTERNAL: u64 = after(17);
/// Group 11 (`VICTORY_LARP_TABLE_FILL=1`): compute/graphics table bind carrying
/// title-thread fill metadata `[slot, handle, layout_ptr, packed_hdr, seq]`.
const COMPUTE_TABLE_FILLED: u64 = after(18);
const GRAPHICS_TABLE_FILLED: u64 = after(19);
/// S7 (`VICTORY_LS_COPYBACK=1`): readback item copy into a layer block (`ThinOp::CopyIntoBlock`).
const COPY_INTO_BLOCK: u64 = after(20);
/// S8 (`VICTORY_LS_STAGE=1`): `SetComputeRootDescriptorTable` /
/// `SetGraphicsRootDescriptorTable` carrying the TLS `tablefill::noted`
/// `layout` captured on the game thread before handing off to THIN workers.
const COMPUTE_TABLE_LS: u64 = after(21);
const GRAPHICS_TABLE_LS: u64 = after(22);

/// Typed thin-list operations queued directly by layer hooks on the title's
/// recording thread (`VICTORY_THIN=1`).
pub(super) enum ThinOp {
    CopyIntoBlock {
        resource: This,
        subresource: u32,
        buffer: windows::Win32::Graphics::Direct3D12::ID3D12Resource,
        footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    },
}

/// Pure metadata payload for `ThinOp::CopyIntoBlock` (used for stream framing
/// verification and unit testing without requiring a live D3D12 device).
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CopyIntoBlockMeta {
    pub(super) resource: usize,
    pub(super) subresource: u32,
    pub(super) offset: u64,
    pub(super) format: i32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) depth: u32,
    pub(super) row_pitch: u32,
}

#[cfg(test)]
impl CopyIntoBlockMeta {
    pub(super) fn encode(&self) -> [u64; 5] {
        [
            self.resource as u64,
            u64::from(self.subresource) | (u64::from(self.format as u32) << 32),
            self.offset,
            u64::from(self.width) | (u64::from(self.height) << 32),
            u64::from(self.depth) | (u64::from(self.row_pitch) << 32),
        ]
    }

    pub(super) fn decode(w: &[u64]) -> Option<Self> {
        if w.len() < 5 {
            return None;
        }
        Some(Self {
            resource: w[0] as usize,
            subresource: w[1] as u32,
            format: (w[1] >> 32) as u32 as i32,
            offset: w[2],
            width: w[3] as u32,
            height: (w[3] >> 32) as u32,
            depth: w[4] as u32,
            row_pitch: (w[4] >> 32) as u32,
        })
    }
}

/// Queues a `ThinOp::CopyIntoBlock` at this place in title list `this`'s thin
/// stream; gives it back if thin mode is off or the list is not open.
pub(super) fn put_copy_into_block(this: This, op: ThinOp) -> Result<(), ThinOp> {
    if !wanted() || !on() {
        return Err(op);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(op);
    }
    front.put(COPY_INTO_BLOCK, &[Box::into_raw(Box::new(op)) as u64]);
    Ok(())
}

/// Writes down work of ours at this place of a title list's stream
/// ([`super::external`]); gives it back if the list is not written down.
pub(super) fn put_external(this: This, work: super::External) -> Result<(), super::External> {
    if !wanted() || !on() {
        return Err(work);
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return Err(work);
    }
    front.put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);
    Ok(())
}

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A view's record as it is now (zeros for no view), so that its slot may be
/// written again: the copy stands for the handle.
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a descriptor slot the title passes (they are larger).
        unsafe {
            std::ptr::copy_nonoverlapping(handle as *const u8, words.as_mut_ptr().cast(), size_of::<RtvRecord>())
        };
    }
    words
}
const RECORD: usize = size_of::<RtvRecord>().div_ceil(8);

extern "system" fn set_pipeline(this: This, pipeline: This) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    let fast = super::w4_thin_fast();
    if fast {
        if f.same_pipeline(pipeline as usize) {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
    } else {
        f.invalidate_shadow();
    }
    // Before it is written down: the bind is the first call translated at
    // the call, or the first written down again ([`in_order`]).
    f.bound(bakes(pipeline));
    if fast {
        f.note_pipeline(pipeline as usize);
    }
    put_pipeline(this, pipeline);
}
pub(super) extern "system" fn clear_state(this: This, pipeline: This) {
    if !crate::draw::fix_ped_blotch() {
        return;
    }
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    f.invalidate_shadow();
    f.bound(bakes(pipeline));
    put_clear_state(this, pipeline);
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if victory_core::larp_bus::ls_stage_on() {
        crate::tablefill::init();
        if let Some(layout) = crate::tablefill::noted(handle) {
            if super::w4_thin_fast() {
                static LS_FILL_SEQ: AtomicU64 = AtomicU64::new(1);
                let seq = LS_FILL_SEQ.fetch_add(1, Relaxed);
                let _ = f.same_or_note_table(true, slot, handle, Some(seq));
            }
            f.put(COMPUTE_TABLE_LS, &[u64::from(slot), handle, layout]);
            return;
        }
    }
    if victory_core::larp_bus::table_fill_on() {
        crate::descriptor::stage::init();
        if let Some(meta) = crate::descriptor::stage::take_fill_for(handle) {
            if super::w4_thin_fast() {
                let _ = f.same_or_note_table(true, slot, handle, Some(meta.seq));
            }
            f.put(
                COMPUTE_TABLE_FILLED,
                &[u64::from(slot), handle, meta.layout_ptr, meta.pack_header_word(), meta.seq],
            );
            return;
        }
    }
    if super::w4_thin_fast() && f.same_or_note_table(true, slot, handle, None) {
        REPEATS.fetch_add(1, Relaxed);
        return;
    }
    put_compute_table(this, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if victory_core::larp_bus::ls_stage_on() {
        crate::tablefill::init();
        if let Some(layout) = crate::tablefill::noted(handle) {
            if super::w4_thin_fast() {
                static LS_FILL_SEQ: AtomicU64 = AtomicU64::new(1);
                let seq = LS_FILL_SEQ.fetch_add(1, Relaxed);
                let _ = f.same_or_note_table(false, slot, handle, Some(seq));
            }
            f.put(GRAPHICS_TABLE_LS, &[u64::from(slot), handle, layout]);
            return;
        }
    }
    if victory_core::larp_bus::table_fill_on() {
        crate::descriptor::stage::init();
        if let Some(meta) = crate::descriptor::stage::take_fill_for(handle) {
            if super::w4_thin_fast() {
                let _ = f.same_or_note_table(false, slot, handle, Some(meta.seq));
            }
            f.put(
                GRAPHICS_TABLE_FILLED,
                &[u64::from(slot), handle, meta.layout_ptr, meta.pack_header_word(), meta.seq],
            );
            return;
        }
    }
    if super::w4_thin_fast() && f.same_or_note_table(false, slot, handle, None) {
        REPEATS.fetch_add(1, Relaxed);
        return;
    }
    put_graphics_table(this, slot, handle);
}
extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if super::w4_thin_fast() && f.same_or_note_constants(true, slot, 1, &[value], offset as usize) {
        REPEATS.fetch_add(1, Relaxed);
        return;
    }
    put_compute_constant(this, slot, value, offset);
}
extern "system" fn graphics_constant(this: This, slot: u32, value: u32, offset: u32) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if super::w4_thin_fast() && f.same_or_note_constants(false, slot, 1, &[value], offset as usize) {
        REPEATS.fetch_add(1, Relaxed);
        return;
    }
    put_graphics_constant(this, slot, value, offset);
}
extern "system" fn compute_view(this: This, slot: u32, address: u64) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if super::w4_thin_fast() && f.same_or_note_view(true, slot, address) {
        REPEATS.fetch_add(1, Relaxed);
        return;
    }
    put_compute_view(this, slot, address);
}
extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if super::w4_thin_fast() && f.same_or_note_view(false, slot, address) {
        REPEATS.fetch_add(1, Relaxed);
        return;
    }
    put_graphics_view(this, slot, address);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    let size = crate::rootsize::bound(true, false, slot, address).unwrap_or(0);
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if size == 0 {
        if super::w4_thin_fast() && f.same_or_note_view(true, slot, address) {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
        put_compute_view(this, slot, address);
    } else {
        if super::w4_thin_fast()
            && let Some(entry) = f.shadow_mut().roots_mut(true).get_mut(slot as usize)
        {
            *entry = ShadowRoot::Unknown;
        }
        put_compute_srv_sized(this, slot, address, size);
    }
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    let size = crate::rootsize::bound(false, false, slot, address).unwrap_or(0);
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if size == 0 {
        if super::w4_thin_fast() && f.same_or_note_view(false, slot, address) {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
        put_graphics_view(this, slot, address);
    } else {
        if super::w4_thin_fast()
            && let Some(entry) = f.shadow_mut().roots_mut(false).get_mut(slot as usize)
        {
            *entry = ShadowRoot::Unknown;
        }
        put_graphics_srv_sized(this, slot, address, size);
    }
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    let _ = crate::rootsize::bound(true, true, slot, address);
    compute_view(this, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    let _ = crate::rootsize::bound(false, true, slot, address);
    graphics_view(this, slot, address);
}
extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}
extern "system" fn allocate_upload(this: This, size: u64, alignment: u64) -> *mut u8 {
    let align = usize::try_from(alignment).unwrap_or(0).max(16);
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let front = front(this);
    if front.closed || front.recording.is_none() {
        return std::ptr::null_mut();
    }
    let Some(mut block) = Upload::new(len) else {
        return std::ptr::null_mut();
    };
    let start = block.start();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    front.put(UPLOAD, &[Box::into_raw(Box::new(block)) as u64]);
    place
}
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        front(this).put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    if count > 0 && crate::barriers::on() {
        let packed = crate::barriers::pack_thin(count, groups);
        front(this).put_with(
            BARRIER_GROUPS,
            &[u64::from(packed.len() as u32) | (1u64 << 62)],
            &[&packed],
        );
        return;
    }
    if count > 0 && crate::host::place::narrow_groups() {
        match super::pack_barrier_groups(count, groups) {
            super::PackedGroups::Skip => {
                crate::host::place::NARROW_STATS[1].fetch_add(1, Relaxed);
                // Keep a zero-item marker so replay still invokes `state.synced()`.
                front(this).put(BARRIER_GROUPS, &[1u64 << 63]);
                return;
            }
            super::PackedGroups::Narrow(items) => {
                front(this).put_with(
                    BARRIER_GROUPS,
                    &[u64::from(items.len() as u32) | (1u64 << 63)],
                    &[bytes_of(items.as_ptr(), items.len())],
                );
                return;
            }
            super::PackedGroups::Global => {}
        }
    }
    front(this).put(BARRIER_GROUPS, &[u64::from(count)]);
}
extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if super::w4_thin_fast() {
        // SAFETY: when `count > 0`, `items` is non-null and holds `count` handles.
        let slice = if count == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(items, count as usize) }
        };
        if f.same_or_note_heaps(slice) {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
    }
    f.put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, compute: bool, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    if super::w4_thin_fast() {
        let prefix_len = (count as usize).min(SHADOW_CONST_WORDS);
        let mut prefix = [0u32; SHADOW_CONST_WORDS];
        if prefix_len > 0 {
            // SAFETY: `values` is non-null and holds at least `prefix_len` dwords.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    values.cast::<u8>(),
                    prefix.as_mut_ptr().cast::<u8>(),
                    prefix_len * size_of::<u32>(),
                );
            }
        }
        if f.same_or_note_constants(compute, slot, count as usize, &prefix[..prefix_len], offset as usize) {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
    }
    f.put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, true, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, false, GRAPHICS_CONSTANTS, slot, count, values, offset);
}
extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    let given = !view.is_null();
    if super::w4_thin_fast() {
        // SAFETY: `view` is non-null when `given` is true.
        let next = if given { unsafe { view.read_unaligned() } } else { IndexView::default() };
        if f.same_or_note_index(next) {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
    }
    f.put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let f = front(this);
    if f.closed || f.recording.is_none() {
        return;
    }
    let given = !views.is_null();
    if super::w4_thin_fast() {
        let same = if given {
            f.same_or_note_vertex(start, count, views)
        } else {
            f.same_or_note_vertex_clear(start, count)
        };
        if same {
            REPEATS.fetch_add(1, Relaxed);
            return;
        }
    }
    f.put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, count as usize)],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views of 128 bytes.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let boxed = !source_box.is_null();
    front(this).put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

/// Calls that only bind state (no shader, draw, copy, or clear): a second full
/// wait after them waits for no more than one before them (`super::wait_share`).
fn binds_only(op: u64) -> bool {
    [
        Plain::TOPOLOGY as u64,
        Plain::STENCIL_REF as u64,
        Plain::DEPTH_BOUNDS as u64,
        Plain::COMPUTE_TABLE as u64,
        Plain::GRAPHICS_TABLE as u64,
        COMPUTE_TABLE_FILLED,
        GRAPHICS_TABLE_FILLED,
        COMPUTE_TABLE_LS,
        GRAPHICS_TABLE_LS,
        Plain::COMPUTE_CONSTANT as u64,
        Plain::GRAPHICS_CONSTANT as u64,
        Plain::COMPUTE_VIEW as u64,
        Plain::GRAPHICS_VIEW as u64,
        Plain::SET_PIPELINE as u64,
        Plain::SAMPLE_MASK as u64,
        VIEWPORTS,
        SCISSORS,
        BLEND_FACTOR,
        HEAPS,
        COMPUTE_CONSTANTS,
        GRAPHICS_CONSTANTS,
        INDEX_BUFFER,
        VERTEX_BUFFERS,
    ]
    .contains(&op)
}

/// Calls that may record a full wait and nothing else on the card.
fn waits(op: u64) -> bool {
    op == BARRIER || op == BARRIER_GROUPS || op == Plain::SYNC as u64 || op == Plain::SYNC_CACHE as u64
}

/// Ends [`super::QUIET`] when a stream finishes or unwinds.
struct Quiet;

impl Drop for Quiet {
    fn drop(&mut self) {
        super::QUIET.set(None);
    }
}

/// Executes one command directly against an already-locked `(host, state)` pair
/// during `VICTORY_W4_THIN_FAST=1` chunk translation. Returns `false` for ops
/// (`RESET`, `CLOSE`, barriers, copies, clears, waits, writes, `EXTERNAL`) that
/// must run on the outer path after releasing `state`.
#[inline]
fn translate_fast_op(
    op: u64,
    w: &[u64],
    list_ref: &List,
    host: &crate::host::HostList,
    state: &mut crate::draw::State,
    share: bool,
) -> bool {
    let arg = |idx: usize| w.get(idx).copied().unwrap_or(0);
    if op == UPLOAD {
        // SAFETY: made by `allocate_upload`, named once.
        let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
        held(&list_ref.uploads).push(block);
        return true;
    }
    if op == Plain::TOPOLOGY as u64 {
        host.title_call_keeping_mesh();
        state.set_topology(host, Word::unword(arg(0)));
        return true;
    }
    if op == Plain::STENCIL_REF as u64 {
        host.title_call_keeping_mesh();
        state.set_stencil_ref(host, Word::unword(arg(0)));
        return true;
    }
    if op == Plain::DEPTH_BOUNDS as u64 {
        host.title_call_keeping_mesh();
        state.set_depth_bounds(host, Word::unword(arg(0)), Word::unword(arg(1)));
        return true;
    }
    if op == Plain::COMPUTE_TABLE as u64 {
        state.set_table(true, Word::unword(arg(0)), arg(1));
        return true;
    }
    if op == Plain::GRAPHICS_TABLE as u64 {
        state.set_table(false, Word::unword(arg(0)), arg(1));
        return true;
    }
    if op == COMPUTE_TABLE_FILLED {
        let meta = crate::descriptor::stage::TableFillMeta::unpack_header_word(
            arg(1),
            arg(2),
            arg(3),
            arg(4),
        );
        state.set_table_filled(true, Word::unword(arg(0)), arg(1), meta);
        return true;
    }
    if op == GRAPHICS_TABLE_FILLED {
        let meta = crate::descriptor::stage::TableFillMeta::unpack_header_word(
            arg(1),
            arg(2),
            arg(3),
            arg(4),
        );
        state.set_table_filled(false, Word::unword(arg(0)), arg(1), meta);
        return true;
    }
    if op == COMPUTE_TABLE_LS {
        state.set_table_with_layout(true, Word::unword(arg(0)), arg(1), Some(arg(2)));
        return true;
    }
    if op == GRAPHICS_TABLE_LS {
        state.set_table_with_layout(false, Word::unword(arg(0)), arg(1), Some(arg(2)));
        return true;
    }
    if op == Plain::COMPUTE_CONSTANT as u64 {
        state.set_constants(true, Word::unword(arg(0)), &[Word::unword(arg(1))], Word::unword(arg(2)));
        return true;
    }
    if op == Plain::GRAPHICS_CONSTANT as u64 {
        state.set_constants(false, Word::unword(arg(0)), &[Word::unword(arg(1))], Word::unword(arg(2)));
        return true;
    }
    if op == Plain::COMPUTE_VIEW as u64 {
        state.set_view(true, Word::unword(arg(0)), arg(1));
        return true;
    }
    if op == Plain::GRAPHICS_VIEW as u64 {
        state.set_view(false, Word::unword(arg(0)), arg(1));
        return true;
    }
    if op == Plain::COMPUTE_SRV_SIZED as u64 {
        state.set_view_sized(true, Word::unword(arg(0)), arg(1), arg(2));
        return true;
    }
    if op == Plain::GRAPHICS_SRV_SIZED as u64 {
        state.set_view_sized(false, Word::unword(arg(0)), arg(1), arg(2));
        return true;
    }
    if op == Plain::SET_PIPELINE as u64 {
        let pipeline: This = Word::unword(arg(0));
        crate::pipeline::bound(pipeline);
        state.set_pipeline(pipeline);
        return true;
    }
    if op == Plain::SAMPLE_MASK as u64 {
        let mask = arg(0);
        state.set_sample_mask(mask);
        super::note_sample_mask(mask);
        return true;
    }
    if op == Plain::DRAW as u64 {
        if share {
            super::QUIET.set(Some(0));
        }
        super::count_draw();
        host.title_call();
        state.draw(
            host,
            Word::unword(arg(0)),
            Word::unword(arg(1)),
            Word::unword(arg(2)),
            Word::unword(arg(3)),
        );
        return true;
    }
    if op == Plain::DRAW_INDEXED as u64 {
        if share {
            super::QUIET.set(Some(0));
        }
        super::count_draw();
        host.title_call();
        state.draw_indexed(
            host,
            Word::unword(arg(0)),
            Word::unword(arg(1)),
            Word::unword(arg(2)),
            Word::unword(arg(3)),
            Word::unword(arg(4)),
        );
        return true;
    }
    if op == Plain::DISPATCH as u64 {
        if share {
            super::QUIET.set(Some(0));
        }
        super::count_dispatch();
        host.title_call();
        state.dispatch(host, Word::unword(arg(0)), Word::unword(arg(1)), Word::unword(arg(2)), 0);
        return true;
    }
    if op == Plain::DISPATCH_X as u64 {
        if share {
            super::QUIET.set(Some(0));
        }
        super::count_dispatch();
        host.title_call();
        state.dispatch(
            host,
            Word::unword(arg(0)),
            Word::unword(arg(1)),
            Word::unword(arg(2)),
            Word::unword(arg(3)),
        );
        return true;
    }
    if op == Plain::DISPATCH_MESH as u64 {
        if share {
            super::QUIET.set(Some(0));
        }
        super::count_draw();
        host.title_call();
        state.dispatch_mesh(host, [Word::unword(arg(0)), Word::unword(arg(1)), Word::unword(arg(2))]);
        return true;
    }
    if op == Plain::DISPATCH_MESH_X as u64 {
        if share {
            super::QUIET.set(Some(0));
        }
        super::count_draw();
        if arg(2) != 0 {
            super::warn_indirect_mesh_dispatch();
        } else {
            host.title_call();
            state.dispatch_mesh(host, [Word::unword(arg(0)), 1, 1]);
        }
        return true;
    }
    if op == Plain::EXECUTE_INDIRECT as u64 {
        if share {
            super::QUIET.set(Some(0));
        }
        super::execute_indirect_fast(
            host,
            state,
            Word::unword(arg(0)),
            Word::unword(arg(1)),
            Word::unword(arg(2)),
            arg(3),
            Word::unword(arg(4)),
            arg(5),
        );
        return true;
    }
    let n = w.first().map_or(0, |&n| n as usize);
    match op {
        VIEWPORTS => {
            let p: *const D3D12_VIEWPORT = at(w, 1, n);
            // SAFETY: `p` points to `n` `D3D12_VIEWPORT` values copied into `w`.
            let slice = if p.is_null() || n == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, n) } };
            host.title_call_keeping_mesh();
            state.set_viewports(host, slice);
            true
        }
        SCISSORS => {
            let p: *const RECT = at(w, 1, n);
            // SAFETY: `p` points to `n` `RECT` values copied into `w`.
            let slice = if p.is_null() || n == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, n) } };
            host.title_call_keeping_mesh();
            state.set_scissors(host, slice);
            true
        }
        BLEND_FACTOR => {
            let p: *const [f32; 4] = at(w, 1, n);
            host.title_call_keeping_mesh();
            // SAFETY: `p` is null or points to 4 floats copied into `w`.
            state.set_blend_factor(host, unsafe { p.as_ref() });
            true
        }
        HEAPS => {
            let p: *const This = at(w, 1, n);
            // SAFETY: `p` points to `n` `This` handles copied into `w`.
            let slice = if p.is_null() || n == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, n) } };
            state.set_heaps(slice);
            true
        }
        COMPUTE_CONSTANTS => {
            let count = arg(1) as usize;
            let p: *const u32 = at(w, 2, count);
            // SAFETY: `p` points to `count` dwords copied into `w`.
            let slice = if p.is_null() || count == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, count) } };
            state.set_constants(true, arg(0) as u32, slice, (arg(0) >> 32) as u32);
            true
        }
        GRAPHICS_CONSTANTS => {
            let count = arg(1) as usize;
            let p: *const u32 = at(w, 2, count);
            // SAFETY: `p` points to `count` dwords copied into `w`.
            let slice = if p.is_null() || count == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, count) } };
            state.set_constants(false, arg(0) as u32, slice, (arg(0) >> 32) as u32);
            true
        }
        INDEX_BUFFER => {
            let p: *const IndexView = at(w, 1, n);
            // SAFETY: `p` is null or points to one `IndexView` copied into `w`.
            state.set_index_buffer(unsafe { p.as_ref() });
            true
        }
        VERTEX_BUFFERS => {
            let (start, count) = (arg(0) as u32, (arg(0) >> 32) as u32);
            if arg(1) == 0 {
                state.clear_vertex_buffers(start, count);
            } else {
                let p: *const VertexView = at_or(w, 2);
                // SAFETY: `p` points to `count` `VertexView` values copied into `w`.
                let slice = if count == 0 { &[] } else { unsafe { std::slice::from_raw_parts(p, count as usize) } };
                state.set_vertex_buffers(start, slice);
            }
            true
        }
        TARGETS => {
            if share {
                super::QUIET.set(Some(0));
            }
            let mut handles = [0u64; 8];
            let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
            for (k, h) in handles.iter_mut().enumerate().take(n) {
                if arg(1) >> k & 1 != 0 {
                    *h = place(k);
                }
            }
            let depth = if arg(2) != 0 { place(n) } else { 0 };
            host.title_call_keeping_mesh();
            state.set_targets(host, &handles[..n], depth);
            true
        }
        _ => false,
    }
}

/// Runs one stream op on the outer (unlocked) path; returns `true` if the op
/// closed the list.
#[inline]
fn translate_slow_op(op: u64, w: &[u64], list: This, skip: bool, share: bool) -> bool {
    if op == UPLOAD {
        // SAFETY: made by `allocate_upload`, named once.
        let block = *unsafe { Box::from_raw(w[0] as *mut Upload) };
        // SAFETY: a list of ours.
        let uploads = unsafe { &(*list.cast::<List>()).uploads };
        held(uploads).push(block);
        return false;
    }
    if op == EXTERNAL {
        // SAFETY: made by `put_external`, named once.
        let work = *unsafe { Box::from_raw(w[0] as *mut super::External) };
        if share {
            super::QUIET.set(Some(0));
        }
        // (A recording let go of drops it unrun.)
        if !skip {
            super::run_external(list, work);
        }
        return false;
    }
    if op == COPY_INTO_BLOCK {
        // SAFETY: made by `put_copy_into_block`, named once.
        let boxed = *unsafe { Box::from_raw(w[0] as *mut ThinOp) };
        if share {
            super::QUIET.set(Some(0));
        }
        // (A recording let go of drops the COM resource ref cleanly unrun.)
        if !skip {
            let ThinOp::CopyIntoBlock {
                resource,
                subresource,
                buffer,
                footprint,
            } = boxed;
            super::copy_into_block_now(list, resource, subresource, &buffer, footprint);
        }
        return false;
    }
    if skip && op != CLOSE && op != RESET {
        return false;
    }
    if share && !binds_only(op) && !waits(op) {
        super::QUIET.set(Some(0));
    }
    if run_plain(op, list, w) {
        return false;
    }
    let n = w.first().map_or(0, |&n| n as usize);
    match op {
        RESET => {
            // (Only whether there is an allocator is looked at.)
            let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
            super::reset(list, allocator, w[0] as This);
        }
        CLOSE => {
            super::close(list);
            return true;
        }
        BARRIER => {
            super::barrier(list, n as u32, at_or(w, 1));
        }
        BARRIER_GROUPS => {
            if w[0] & (1u64 << 62) != 0 {
                super::replay_enhanced_barrier_groups(
                    list,
                    at_or(w, 1),
                    (w[0] & 0xFFFF_FFFF) as usize,
                );
            } else if w[0] & (1u64 << 63) != 0 {
                super::replay_narrow_barrier_groups(list, (w[0] & 0xFFFF_FFFF) as usize, at_or(w, 1));
            } else {
                super::barrier_groups(list, n as u32, std::ptr::null());
            }
        }
        VIEWPORTS => state::viewports(list, n as u32, at(w, 1, n)),
        SCISSORS => state::scissors(list, n as u32, at(w, 1, n)),
        BLEND_FACTOR => state::blend_factor(list, at(w, 1, n)),
        HEAPS => state::heaps(list, n as u32, at(w, 1, n)),
        COMPUTE_CONSTANTS => {
            state::compute_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
        }
        GRAPHICS_CONSTANTS => {
            state::graphics_constants(list, w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
        }
        COMPUTE_TABLE_FILLED => {
            let meta = crate::descriptor::stage::TableFillMeta::unpack_header_word(w[1], w[2], w[3], w[4]);
            state::compute_table_filled(list, w[0] as u32, w[1], meta);
        }
        GRAPHICS_TABLE_FILLED => {
            let meta = crate::descriptor::stage::TableFillMeta::unpack_header_word(w[1], w[2], w[3], w[4]);
            state::graphics_table_filled(list, w[0] as u32, w[1], meta);
        }
        COMPUTE_TABLE_LS => {
            state::compute_table_ls(list, w[0] as u32, w[1], w[2]);
        }
        GRAPHICS_TABLE_LS => {
            state::graphics_table_ls(list, w[0] as u32, w[1], w[2]);
        }
        INDEX_BUFFER => state::index_buffer(list, at(w, 1, n)),
        VERTEX_BUFFERS => {
            let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
            state::vertex_buffers(list, w[0] as u32, (w[0] >> 32) as u32, views);
        }
        TARGETS => {
            let mut handles = [0u64; 8];
            let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
            for (k, h) in handles.iter_mut().enumerate().take(n) {
                if w[1] >> k & 1 != 0 {
                    *h = place(k);
                }
            }
            let depth = if w[2] != 0 { place(n) } else { 0 };
            state::targets(list, n as u32, handles.as_ptr(), 0, &depth);
        }
        CLEAR_RTV => {
            super::clear_rtv(
                list,
                w[1..].as_ptr() as u64,
                at_or(w, 1 + RECORD),
                n as u32,
                at(w, 1 + RECORD + 2, n),
            );
        }
        CLEAR_DSV => {
            super::clear_dsv(
                list,
                w[3..].as_ptr() as u64,
                w[1] as u32,
                Word::unword(w[2]),
                (w[1] >> 32) as u8,
                n as u32,
                at(w, 3 + RECORD, n),
            );
        }
        COPY_TEXTURE => {
            let step = size_of::<CopyLocation>().div_ceil(8);
            let boxed = (w[1] >> 32) as usize;
            super::copy_texture_region(
                list,
                at_or(w, 2),
                w[0] as u32,
                (w[0] >> 32) as u32,
                w[1] as u32,
                at_or(w, 2 + step),
                at(w, 2 + 2 * step, boxed),
            );
        }
        _ => {}
    }
    false
}

/// Makes the calls of a stream on `list`: how many, and whether the last one
/// closed it. Once `left` says so only what must not be lost is done.
fn translate(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    let share = super::wait_share();
    let _quiet = share.then(|| {
        super::QUIET.set(Some(0));
        Quiet
    });
    while i < stream.len() {
        if !skip && !list.is_null() && super::w4_thin_fast() {
            // SAFETY: `list` is a non-null `back` `List` translated exclusively on
            // this thread; the inner loop exits and drops `state` and `list_ref`
            // before any op that can mutate `List` outside `state` and `uploads`.
            let list_ref = unsafe { &*list.cast::<List>() };
            if let Some(host) = list_ref.host.as_ref() {
                let mut state = list_ref.state.lock().unwrap_or_else(|e| e.into_inner());
                #[cfg(feature = "diagnostics")]
                let slice_started = std::time::Instant::now();
                #[cfg(feature = "diagnostics")]
                let mut slice_recorded = 0u64;
                while i < stream.len() {
                    if calls > 0 && calls % 64 == 0 {
                        skip = left();
                        if skip {
                            break;
                        }
                    }
                    let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
                    let w = &stream[i + 1..i + 1 + len];
                    if !translate_fast_op(op, w, list_ref, host, &mut state, share) {
                        break;
                    }
                    i += 1 + len;
                    calls += 1;
                    #[cfg(feature = "diagnostics")]
                    if op != UPLOAD {
                        slice_recorded += 1;
                    }
                }
                #[cfg(feature = "diagnostics")]
                if slice_recorded > 0 {
                    crate::copystat::recorded(slice_started);
                    if slice_recorded > 1 {
                        crate::copystat::add(crate::copystat::C::RecordCalls, slice_recorded - 1);
                    }
                }
                if i >= stream.len() {
                    break;
                }
            }
        }
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        if translate_slow_op(op, w, list, skip, share) {
            closed = true;
        }
    }
    (calls, closed)
}

/// Profiled twin of [`translate`] used ONLY when `VICTORY_THIN_PROFILE=1`.
/// Accumulates per-[`CallKind`] counts and nanoseconds on the stack and
/// flushes once at chunk end via `Relaxed` `fetch_add`.
#[cfg(not(test))]
fn translate_profiled(list: This, stream: &[u64], left: impl Fn() -> bool) -> (u64, bool) {
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = left();
    let share = super::wait_share();
    let _quiet = share.then(|| {
        super::QUIET.set(Some(0));
        Quiet
    });
    let mut prof_counts = [0u64; CallKind::COUNT];
    let mut prof_ns = [0u64; CallKind::COUNT];
    while i < stream.len() {
        if !skip && !list.is_null() && super::w4_thin_fast() {
            // SAFETY: same exclusive-translation invariant as `translate`.
            let list_ref = unsafe { &*list.cast::<List>() };
            if let Some(host) = list_ref.host.as_ref() {
                let mut state = list_ref.state.lock().unwrap_or_else(|e| e.into_inner());
                #[cfg(feature = "diagnostics")]
                let slice_started = std::time::Instant::now();
                #[cfg(feature = "diagnostics")]
                let mut slice_recorded = 0u64;
                while i < stream.len() {
                    if calls > 0 && calls % 64 == 0 {
                        skip = left();
                        if skip {
                            break;
                        }
                    }
                    let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
                    let w = &stream[i + 1..i + 1 + len];
                    let t0 = std::time::Instant::now();
                    if !translate_fast_op(op, w, list_ref, host, &mut state, share) {
                        break;
                    }
                    let k = call_kind(op) as usize;
                    prof_counts[k] += 1;
                    prof_ns[k] += t0.elapsed().as_nanos() as u64;
                    i += 1 + len;
                    calls += 1;
                    #[cfg(feature = "diagnostics")]
                    if op != UPLOAD {
                        slice_recorded += 1;
                    }
                }
                #[cfg(feature = "diagnostics")]
                if slice_recorded > 0 {
                    crate::copystat::recorded(slice_started);
                    if slice_recorded > 1 {
                        crate::copystat::add(crate::copystat::C::RecordCalls, slice_recorded - 1);
                    }
                }
                if i >= stream.len() {
                    break;
                }
            }
        }
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..i + 1 + len];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = left();
        }
        let t0 = std::time::Instant::now();
        if translate_slow_op(op, w, list, skip, share) {
            closed = true;
        }
        let k = call_kind(op) as usize;
        prof_counts[k] += 1;
        prof_ns[k] += t0.elapsed().as_nanos() as u64;
    }
    record_profile_batch(&prof_counts, &prof_ns);
    (calls, closed)
}

/// The table of a list whose calls are written down: that of the others with
/// the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = sample_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 53] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (11, clear_state as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    // These go through `external`, which writes them down in their order.
    (53, super::clear_uav_uint as *const ()),
    (54, super::clear_uav_float as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync as *const ()),
    (137, list_reset_x as *const ()),
];

/// `VICTORY_THIN_REPEAT=1`: counts what of each translated list came one to
/// three frames before word for word (an upload's block left out): whole
/// lists, lists of the same calls with other words, single calls, and draws
/// with the calls since the draw before. What translating a list once and
/// running it again could save. Off by default; it only counts.
#[cfg(feature = "diagnostics")]
mod repeat {
    use super::*;
    use std::collections::HashMap;
    use std::sync::LazyLock;

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_REPEAT").is_some_and(|v| v == "1"))
    }

    /// Lists, again, their us; same calls again; calls, again; indirect, again;
    /// draws, again; draws with their state again, the calls of those.
    static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];

    /// Hash to the frame it was last seen in.
    #[derive(Default)]
    struct Seen {
        frame: u64,
        lists: HashMap<u64, u64>,
        shapes: HashMap<u64, u64>,
        calls: HashMap<u64, u64>,
        groups: HashMap<u64, u64>,
    }
    static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

    fn mix(h: u64, w: u64) -> u64 {
        (h.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95)
    }

    /// Seen in one of the three frames before `now`.
    fn again(m: &mut HashMap<u64, u64>, h: u64, now: u64) -> bool {
        m.insert(h, now).is_some_and(|f| f < now && f + 3 >= now)
    }

    fn is_draw(op: u64) -> bool {
        [Plain::DRAW, Plain::DRAW_INDEXED, Plain::DISPATCH, Plain::DISPATCH_X, Plain::DISPATCH_MESH]
            .into_iter()
            .chain([Plain::DISPATCH_MESH_X, Plain::EXECUTE_INDIRECT])
            .any(|p| p as u64 == op)
    }

    /// A list closed after `us` microseconds of translation; `kept` its words.
    pub(super) fn closed(kept: &[Vec<u64>], us: u64) {
        let (mut list, mut shape, mut group, mut in_group) = (0u64, 0u64, 0u64, 0u64);
        let mut calls: Vec<(u64, u64)> = Vec::new();
        let mut groups: Vec<(u64, u64)> = Vec::new();
        for stream in kept {
            let mut i = 0;
            while i < stream.len() {
                let head = stream[i];
                let (op, len) = (head & 0xffff, (head >> 16) as usize);
                let w = &stream[i + 1..i + 1 + len];
                i += 1 + len;
                if op == UPLOAD {
                    continue;
                }
                let call = w.iter().fold(mix(0, head), |h, &x| mix(h, x));
                list = mix(list, call);
                shape = mix(shape, op);
                group = mix(group, call);
                in_group += 1;
                calls.push((call, op));
                if is_draw(op) {
                    groups.push((group, in_group));
                    (group, in_group) = (0, 0);
                }
            }
        }
        let now = crate::queue::presented();
        let mut seen = held(&SEEN);
        let s = &mut *seen;
        if s.frame != now {
            s.frame = now;
            for m in [&mut s.lists, &mut s.shapes, &mut s.calls, &mut s.groups] {
                m.retain(|_, f| *f + 3 >= now);
            }
        }
        let mut c = [0u64; 12];
        c[0] = 1;
        if again(&mut s.lists, list, now) {
            c[1] = 1;
            c[2] = us;
        }
        c[3] = again(&mut s.shapes, shape, now) as u64;
        for &(h, op) in &calls {
            let a = again(&mut s.calls, h, now) as u64;
            c[4] += 1;
            c[5] += a;
            if op == Plain::EXECUTE_INDIRECT as u64 {
                c[6] += 1;
                c[7] += a;
            }
            if is_draw(op) {
                c[8] += 1;
                c[9] += a;
            }
        }
        for &(h, n) in &groups {
            if again(&mut s.groups, h, now) {
                c[10] += 1;
                c[11] += n;
            }
        }
        drop(seen);
        for (k, v) in c.into_iter().enumerate() {
            COUNTS[k].fetch_add(v, Relaxed);
        }
    }

    pub(super) fn line(frames: f64) {
        let c: Vec<f64> = COUNTS.iter().map(|c| c.swap(0, Relaxed) as f64 / frames).collect();
        tracing::info!(
            "translated lists word for word as one to three frames before, per frame (VICTORY_THIN_REPEAT): lists {:.1} of {:.1} ({:.1} ms of translation), same calls {:.1}; calls {:.0} of {:.0}, indirect {:.0} of {:.0}, draws {:.0} of {:.0}; draws with the calls in front {:.0} ({:.0} calls)",
            c[1],
            c[0],
            c[2] / 1000.0,
            c[3],
            c[5],
            c[4],
            c[7],
            c[6],
            c[9],
            c[8],
            c[10],
            c[11]
        );
    }
}

#[cfg(test)]
mod repeat_tests {
    use super::{CLOSE, Plain, repeats};

    /// A stream holding one call, and where it begins (behind another word).
    fn written(op: u64, args: &[u64]) -> (Vec<u64>, Option<usize>) {
        let mut words = vec![7, op | (args.len() as u64) << 16];
        words.extend_from_slice(args);
        (words, Some(1))
    }

    fn after(first: (u64, &[u64]), op: u64, args: &[u64]) -> bool {
        let (words, last) = written(first.0, first.1);
        repeats(&words, last, op, args)
    }

    #[test]
    fn a_state_call_written_again_is_a_repeat() {
        let pipeline = Plain::SET_PIPELINE as u64;
        let table = Plain::GRAPHICS_TABLE as u64;
        assert!(after((pipeline, &[0x1000]), pipeline, &[0x1000]));
        assert!(after((table, &[2, 0x5000]), table, &[2, 0x5000]));
    }

    #[test]
    fn another_call_or_other_words_are_not() {
        let table = Plain::GRAPHICS_TABLE as u64;
        assert!(!after((table, &[2, 0x5000]), table, &[2, 0x5008]));
        assert!(!after(
            (table, &[2, 0x5000]),
            Plain::COMPUTE_TABLE as u64,
            &[2, 0x5000]
        ));
        // The words that end a call are not taken for a call: a draw whose
        // base vertex is 4 and first instance 0 (TOPOLOGY's number), then
        // topology 4.
        let draw = Plain::DRAW_INDEXED as u64;
        assert!(!after(
            (draw, &[36, 1, 0, 4, 0]),
            Plain::TOPOLOGY as u64,
            &[4]
        ));
        // A constant at the offset that is CLOSE's number, then the close.
        assert!(!after(
            (Plain::COMPUTE_CONSTANT as u64, &[0, 7, CLOSE]),
            CLOSE,
            &[]
        ));
    }

    #[test]
    fn work_is_done_each_time() {
        for op in [
            Plain::DRAW,
            Plain::DISPATCH,
            Plain::COPY_RESOURCE,
            Plain::WRITE32,
            Plain::SYNC,
        ] {
            let op = op as u64;
            assert!(!after((op, &[1, 1, 1]), op, &[1, 1, 1]));
        }
        assert!(!after((CLOSE, &[]), CLOSE, &[]));
    }

    #[test]
    fn nothing_may_be_written_between() {
        let table = Plain::GRAPHICS_TABLE as u64;
        let (mut words, last) = written(table, &[2, 0x5000]);
        words.push(0);
        assert!(!repeats(&words, last, table, &[2, 0x5000]));
        assert!(!repeats(&words, None, table, &[2, 0x5000]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// The pipeline the tests take for one of the bake's.
    pub(super) const BAKE: This = 0x1000 as This;

    /// What the tests' translation saw: the value of each `TOPOLOGY` call,
    /// and whether the title's thread translated it.
    static LOG: Mutex<Vec<(u64, bool)>> = Mutex::new(Vec::new());
    thread_local! { static TITLE: Cell<bool> = const { Cell::new(false) }; }

    /// [`super::translate`] in the tests: no list is made, the calls are
    /// written into [`LOG`].
    pub(super) fn translate(_list: This, stream: &[u64]) -> (u64, bool) {
        let (mut i, mut calls, mut closed) = (0, 0, false);
        while i < stream.len() {
            let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
            let w = &stream[i + 1..i + 1 + len];
            i += 1 + len;
            calls += 1;
            if op == CLOSE {
                closed = true;
            } else if op == Plain::TOPOLOGY as u64 {
                held(&LOG).push((w[0], TITLE.get()));
            }
        }
        (calls, closed)
    }

    /// A list that binds a pipeline of the bake is translated at the
    /// title's calls from there on, after what it and other lists handed
    /// over before, and written down again once it binds another; the
    /// other lists are not.
    #[test]
    fn a_bake_is_translated_at_the_call_after_what_came_before() {
        TITLE.set(true);
        let stop = Arc::new(AtomicBool::new(false));
        // A slow thread of ours.
        let worker = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                loop {
                    let next = {
                        let ready = held(&READY);
                        let (mut ready, _) = WORK
                            .wait_timeout_while(ready, std::time::Duration::from_millis(10), |r| r.is_empty())
                            .unwrap_or_else(|e| e.into_inner());
                        ready.pop_front()
                    };
                    match next {
                        Some(r) => {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                            r.run();
                        }
                        None if stop.load(Acquire) => break,
                        None => {}
                    }
                }
            })
        };
        let topology = Plain::TOPOLOGY as u64;
        let (mut a, mut b) = (Front::default(), Front::default());
        a.begin(0, std::ptr::null());
        b.begin(0, std::ptr::null());
        b.put(topology, &[1]);
        b.hand_over();
        a.put(topology, &[2]);
        assert!(held(&LOG).is_empty());
        a.bound(bakes(BAKE));
        {
            let mut log = held(&LOG).clone();
            log.sort();
            assert_eq!(log, [(1, false), (2, false)]);
        }
        a.put(topology, &[3]);
        assert_eq!(held(&LOG).last(), Some(&(3, true)));
        b.put(topology, &[4]);
        a.bound(bakes(std::ptr::null()));
        a.put(topology, &[5]);
        assert_eq!(held(&LOG).len(), 3);
        a.close();
        b.close();
        a.recording.as_ref().unwrap().wait();
        b.recording.as_ref().unwrap().wait();
        let log = held(&LOG).clone();
        assert_eq!(log.len(), 5);
        assert!(log[3..].contains(&(4, false)) && log[3..].contains(&(5, false)));
        stop.store(true, Release);
        worker.join().unwrap();
    }

    /// Every method of the tables that records is written down too: what is
    /// left in both tables alike records nothing.
    #[test]
    fn every_recording_method_is_written_down() {
        const NOTHING: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 28, 29, 33, 34, 73, 99, 124];
        let mine: Vec<usize> = MINE.iter().map(|m| m.0).collect();
        for (slot, _) in METHODS.iter().chain(MORE_METHODS.iter()) {
            assert!(mine.contains(slot) != NOTHING.contains(slot), "slot {slot}");
        }
        for &slot in &mine {
            assert!(
                METHODS.iter().chain(MORE_METHODS.iter()).any(|m| m.0 == slot),
                "slot {slot} is written down and not there"
            );
        }
    }

    /// Arguments come out of a stream as they went in.
    #[test]
    fn a_stream_gives_back_what_was_written() {
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(Plain::DRAW_INDEXED as u64, &[3, 1, 0, Word::word(-7i32), 5]);
        let viewport = [1.0f32, 2.0, 3.0, 4.0, 0.0, 1.0];
        f.put_with(VIEWPORTS, &[1], &[bytes_of(viewport.as_ptr(), 6)]);
        f.put_with(COMPUTE_CONSTANTS, &[4 | 2 << 32, 3], &[bytes_of([7u32, 8, 9].as_ptr(), 3)]);
        let s = std::mem::take(&mut f.words);
        assert_eq!((s[0] & 0xffff, s[0] >> 16), (Plain::DRAW_INDEXED as u64, 5));
        assert_eq!(<i32 as Word>::unword(s[4]), -7);
        let w = &s[6..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16, w[1]), (VIEWPORTS, 4, 1));
        // SAFETY: what was written just now.
        assert_eq!(unsafe { *at::<[f32; 6]>(&w[1..], 1, 1) }, viewport);
        let w = &w[5..];
        assert_eq!((w[0] & 0xffff, w[0] >> 16), (COMPUTE_CONSTANTS, 4));
        // SAFETY: as above.
        assert_eq!(unsafe { *at::<[u32; 3]>(&w[1..], 2, 3) }, [7, 8, 9]);
        assert!(at::<u32>(&w[1..], 2, 0).is_null());
    }

    /// Work of ours written down in a stream is taken out of it once: run
    /// on the list the stream is translated on, or dropped unrun when the
    /// recording was let go of (or there is no host list).
    #[test]
    fn external_work_is_taken_out_once() {
        use std::sync::atomic::AtomicUsize;
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Relaxed);
            }
        }
        let dropped = Arc::new(AtomicUsize::new(0));
        let ran = Arc::new(AtomicUsize::new(0));
        let make = || -> super::super::External {
            let guard = Counted(dropped.clone());
            let ran = ran.clone();
            Box::new(move |_| {
                let _kept = &guard;
                ran.fetch_add(1, Relaxed);
                true
            })
        };
        let mut f = Front::default();
        f.recording = Some(Arc::new(Recording::new(0)));
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        f.put(Plain::TOPOLOGY as u64, &[4]);
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        let (calls, closed) = super::translate(std::ptr::null(), &s, || true);
        assert_eq!((calls, closed), (3, false));
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 2));
        // Not let go of, but without a host list behind it: dropped unrun.
        f.put(EXTERNAL, &[Box::into_raw(Box::new(make())) as u64]);
        let s = std::mem::take(&mut f.words);
        assert_eq!(super::translate(std::ptr::null(), &s, || false), (1, false));
        assert_eq!((ran.load(Relaxed), dropped.load(Relaxed)), (0, 3));
        f.recording = None;
    }

    /// A view's record is the one at the call, also if its slot is written
    /// again right after.
    #[test]
    #[allow(unused_assignments)] // slot[1] is written only to show the record keeps what was there at the call
    fn a_target_is_the_one_at_the_call() {
        let mut slot = [0x5256_5476u64, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let kept = record(slot.as_ptr() as u64);
        std::hint::black_box(&mut slot)[1] = 99;
        assert_eq!(kept[1], 2);
        assert_eq!(record(0), [0; RECORD]);
    }

    struct OwnedList(*mut List);

    impl OwnedList {
        fn new(thin: bool) -> Self {
            Self(Box::into_raw(super::super::boxed(0, std::ptr::null(), thin)))
        }

        fn this(&self) -> This {
            self.0.cast_const().cast()
        }

        fn list_ref(&self) -> &List {
            // SAFETY: `self.0` came from `Box::into_raw` and no mutable borrow is live.
            unsafe { &*self.0 }
        }
    }

    impl Drop for OwnedList {
        fn drop(&mut self) {
            // SAFETY: `self.0` was allocated once in `OwnedList::new` and is dropped once here.
            unsafe {
                drop(Box::from_raw(self.0));
            }
        }
    }

    #[test]
    fn w4_front_shadow_elides_interleaved_binding_repeats_and_preserves_changes() {
        let _off = super::super::push_test_w4_thin_fast(Some(false));
        assert_eq!(chunk_words(), CHUNK);
        drop(_off);

        let _on = super::super::push_test_w4_thin_fast(Some(true));
        assert_eq!(chunk_words(), CHUNK_FAST);

        let alloc: This = std::ptr::without_provenance(0x1000);
        let p1: This = std::ptr::without_provenance(0x2000);
        let p2: This = std::ptr::without_provenance(0x3000);
        let h_pair: [This; 2] = [
            std::ptr::without_provenance(0x4000),
            std::ptr::without_provenance(0x5000),
        ];
        let owned = OwnedList::new(true);
        let this = owned.this();

        assert_eq!(list_reset(this, alloc, p1), S_OK);
        let after_reset_len = front(this).words.len();
        // `p1` was supplied to `list_reset`, so binding `p1` immediately is redundant.
        set_pipeline(this, p1);
        assert_eq!(front(this).words.len(), after_reset_len);

        let c_vals = [10u32, 20, 30, 40];
        let ib = IndexView::new(0x9000, 128, 42);
        let vbs = [
            VertexView::new(0xa000, 256, 16),
            VertexView::new(0xb000, 512, 32),
        ];
        heaps(this, 2, h_pair.as_ptr());
        graphics_table(this, 0, 0x11000);
        compute_table(this, 1, 0x12000);
        graphics_view(this, 2, 0x13000);
        compute_view(this, 3, 0x14000);
        graphics_constants(this, 4, 4, c_vals.as_ptr(), 0);
        index_buffer(this, &ib);
        vertex_buffers(this, 0, 2, vbs.as_ptr());
        let first_bundle_len = front(this).words.len();
        assert!(first_bundle_len > after_reset_len);

        // Interleaved repeat of the entire binding bundle must add zero packets.
        heaps(this, 2, h_pair.as_ptr());
        graphics_table(this, 0, 0x11000);
        compute_table(this, 1, 0x12000);
        graphics_view(this, 2, 0x13000);
        compute_view(this, 3, 0x14000);
        graphics_constants(this, 4, 4, c_vals.as_ptr(), 0);
        graphics_constant(this, 4, 30, 2);
        index_buffer(this, &ib);
        vertex_buffers(this, 0, 2, vbs.as_ptr());
        assert_eq!(front(this).words.len(), first_bundle_len);

        // Real changes and non-binding ops must still be recorded.
        graphics_constant(this, 4, 99, 2);
        let after_const_change = front(this).words.len();
        assert!(after_const_change > first_bundle_len);
        graphics_constant(this, 4, 99, 2);
        assert_eq!(front(this).words.len(), after_const_change);

        set_pipeline(this, p2);
        let after_p2 = front(this).words.len();
        assert!(after_p2 > after_const_change);

        // Clearing vertex buffers once records, clearing the same range twice elides.
        vertex_buffers(this, 0, 2, std::ptr::null());
        let after_vb_clear = front(this).words.len();
        assert!(after_vb_clear > after_p2);
        vertex_buffers(this, 0, 2, std::ptr::null());
        assert_eq!(front(this).words.len(), after_vb_clear);

        front(this).leave();
    }

    #[test]
    fn w4_front_shadow_invalidates_on_reset_and_close() {
        let _on = super::super::push_test_w4_thin_fast(Some(true));
        let alloc: This = std::ptr::without_provenance(0x1000);
        let p1: This = std::ptr::without_provenance(0x2200);
        let h_pair: [This; 1] = [std::ptr::without_provenance(0x4400)];
        let ib = IndexView::new(0x9000, 64, 57);
        let vb = VertexView::new(0xa000, 128, 16);

        let owned = OwnedList::new(true);
        let this = owned.this();

        assert_eq!(list_reset(this, alloc, std::ptr::null()), S_OK);
        set_pipeline(this, p1);
        heaps(this, 1, h_pair.as_ptr());
        graphics_table(this, 0, 0x50000);
        graphics_view(this, 1, 0x60000);
        graphics_constant(this, 2, 77, 0);
        index_buffer(this, &ib);
        vertex_buffers(this, 0, 1, &vb);

        // Close must invalidate the shadow.
        assert_eq!(list_close(this), S_OK);
        assert!(!front(this).shadow.as_ref().is_some_and(|s| s.active));

        // Reset into a new recording: none of the previous recording's bindings may be elided.
        assert_eq!(list_reset(this, alloc, std::ptr::null()), S_OK);
        let mut prev_len = front(this).words.len();
        for step in 0..7 {
            match step {
                0 => set_pipeline(this, p1),
                1 => heaps(this, 1, h_pair.as_ptr()),
                2 => graphics_table(this, 0, 0x50000),
                3 => graphics_view(this, 1, 0x60000),
                4 => graphics_constant(this, 2, 77, 0),
                5 => index_buffer(this, &ib),
                _ => vertex_buffers(this, 0, 1, &vb),
            }
            let now_len = front(this).words.len();
            assert!(now_len > prev_len, "step {step} was unexpectedly elided after reset");
            prev_len = now_len;
        }
        front(this).leave();
    }

    #[test]
    fn w4_front_shadow_handles_live_0_to_1_to_0_ab_transitions() {
        let alloc: This = std::ptr::without_provenance(0x1000);
        let p1: This = std::ptr::without_provenance(0x2000);
        let p2: This = std::ptr::without_provenance(0x3000);
        let owned = OwnedList::new(true);
        let this = owned.this();

        // Phase 1 (`=0`): record initial state, including 4 root constants `[10, 20, 30, 40]` at slot 3.
        {
            let _off = super::super::push_test_w4_thin_fast(Some(false));
            assert_eq!(list_reset(this, alloc, p1), S_OK);
            graphics_table(this, 0, 0x1000);
            graphics_view(this, 1, 0x2000);
            graphics_constant(this, 2, 11, 0);
            let pre_c4 = [10u32, 20, 30, 40];
            graphics_constants(this, 3, 4, pre_c4.as_ptr(), 0);
            assert!(!front(this).shadow.as_ref().is_some_and(|s| s.active));
        }

        // Phase 2 (`0 -> 1`): shadow starts unknown, so first binds record, repeats elide.
        // Also verify sparse constant updates (`offset 0` then `offset 3` from `Unknown`) do NOT
        // mark gap dwords `1..3` (which hold `20, 30` in `draw::State`) as known zeros!
        {
            let _on = super::super::push_test_w4_thin_fast(Some(true));
            let base = front(this).words.len();
            set_pipeline(this, p1);
            graphics_table(this, 0, 0x1000);
            graphics_view(this, 1, 0x2000);
            graphics_constant(this, 2, 11, 0);
            let populated = front(this).words.len();
            assert!(populated > base);

            set_pipeline(this, p1);
            graphics_table(this, 0, 0x1000);
            graphics_view(this, 1, 0x2000);
            graphics_constant(this, 2, 11, 0);
            assert_eq!(front(this).words.len(), populated);

            graphics_constant(this, 3, 99, 0);
            let after_c0 = front(this).words.len();
            assert!(after_c0 > populated);
            graphics_constant(this, 3, 77, 3);
            let after_c3 = front(this).words.len();
            assert!(after_c3 > after_c0);

            // `[99, 0, 0, 77]` MUST NOT be elided because words `1..3` in `draw::State` were `20, 30`!
            let full_zero_gap = [99u32, 0, 0, 77];
            graphics_constants(this, 3, 4, full_zero_gap.as_ptr(), 0);
            let after_full = front(this).words.len();
            assert!(after_full > after_c3, "sparse Unknown -> offset 0 -> offset 3 falsely marked gap 1..3 as zero");
            // Once all 4 words are written under `=1`, an identical 4-dword write elides cleanly.
            graphics_constants(this, 3, 4, full_zero_gap.as_ptr(), 0);
            assert_eq!(front(this).words.len(), after_full);
        }

        // Phase 3 (`1 -> 0`): mutate state while fast-path is OFF; shadow must invalidate.
        {
            let _off = super::super::push_test_w4_thin_fast(Some(false));
            set_pipeline(this, p2);
            graphics_table(this, 0, 0x9000);
            graphics_view(this, 1, 0x8000);
            graphics_constant(this, 2, 22, 0);
            assert!(!front(this).shadow.as_ref().is_some_and(|s| s.active));
        }

        // Phase 4 (`0 -> 1` again): re-applying Phase 2 values must NOT be elided as stale hits.
        {
            let _on = super::super::push_test_w4_thin_fast(Some(true));
            let mut prev = front(this).words.len();
            set_pipeline(this, p1);
            assert!(front(this).words.len() > prev);
            prev = front(this).words.len();
            graphics_table(this, 0, 0x1000);
            assert!(front(this).words.len() > prev);
            prev = front(this).words.len();
            graphics_view(this, 1, 0x2000);
            assert!(front(this).words.len() > prev);
            prev = front(this).words.len();
            graphics_constant(this, 2, 11, 0);
            assert!(front(this).words.len() > prev);
        }
        front(this).leave();
    }

    #[test]
    fn w4_chunk_locked_translate_matches_stock_state_and_handles_ab_flips() {
        use std::sync::atomic::AtomicUsize;

        let build_stream = |ext_runs: &Arc<AtomicUsize>| -> Vec<u64> {
            let _off = super::super::push_test_w4_thin_fast(Some(false));
            let owned = OwnedList::new(true);
            let this = owned.this();
            let alloc: This = std::ptr::without_provenance(0x1000);
            let ib = IndexView::new(0x9000, 128, 42);
            let vb = VertexView::new(0xa000, 256, 16);
            let c4 = [1u32, 2, 3, 4];

            assert_eq!(list_reset(this, alloc, std::ptr::null()), S_OK);
            // Drop the leading RESET word so we translate purely onto an already-open back list.
            front(this).words.clear();
            front(this).last = None;

            // Use null pipeline in `super::translate` so `crate::pipeline::bound` never dereferences
            // a synthetic address while still exercising `Plain::SET_PIPELINE` in both paths.
            set_pipeline(this, std::ptr::null());
            graphics_table(this, 0, 0x11000);
            compute_table(this, 1, 0x22000);
            graphics_constants(this, 2, 4, c4.as_ptr(), 0);
            graphics_constant(this, 2, 9, 1);
            graphics_view(this, 3, 0x33000);
            index_buffer(this, &ib);
            vertex_buffers(this, 0, 1, &vb);
            assert!(!allocate_upload(this, 64, 16).is_null());

            // `EXTERNAL` forces `translate` to drop the chunk lock, run external work, and resume.
            let counter = ext_runs.clone();
            let work: super::super::External = Box::new(move |_| {
                counter.fetch_add(1, Relaxed);
                false
            });
            front(this).put(EXTERNAL, &[Box::into_raw(Box::new(work)) as u64]);

            set_pipeline(this, std::ptr::null());
            graphics_view(this, 3, 0x44000);
            vertex_buffers(this, 0, 1, std::ptr::null());

            let words = std::mem::take(&mut front(this).words);
            front(this).leave();
            words
        };

        let ext_stock = Arc::new(AtomicUsize::new(0));
        let ext_fast = Arc::new(AtomicUsize::new(0));
        let stream_stock = build_stream(&ext_stock);
        let stream_fast = build_stream(&ext_fast);

        let back_stock = OwnedList::new(false);
        let back_fast = OwnedList::new(false);

        let res_stock = {
            let _off = super::super::push_test_w4_thin_fast(Some(false));
            super::translate(back_stock.this(), &stream_stock, || false)
        };
        let res_fast = {
            let _on = super::super::push_test_w4_thin_fast(Some(true));
            super::translate(back_fast.this(), &stream_fast, || false)
        };

        assert_eq!(res_stock, res_fast);
        assert_eq!(held(&back_stock.list_ref().uploads).len(), 1);
        assert_eq!(held(&back_fast.list_ref().uploads).len(), 1);
        assert_eq!(ext_stock.load(Relaxed), ext_fast.load(Relaxed));
        let rebinds_stock = back_stock.list_ref().state.lock().unwrap().rebinds();
        let rebinds_fast = back_fast.list_ref().state.lock().unwrap().rebinds();
        assert_eq!(rebinds_stock, rebinds_fast);
    }

    #[test]
    fn thin_profile_call_kind_and_aggregation_format() {
        if std::env::var_os("VICTORY_THIN_PROFILE").is_none() {
            assert!(!profile_on());
        }
        assert_eq!(call_kind(Plain::DRAW as u64), CallKind::Draw);
        assert_eq!(call_kind(Plain::DRAW_INDEXED as u64), CallKind::Draw);
        assert_eq!(call_kind(Plain::DISPATCH_MESH as u64), CallKind::Draw);
        assert_eq!(call_kind(Plain::EXECUTE_INDIRECT as u64), CallKind::Indirect);
        assert_eq!(call_kind(Plain::DISPATCH as u64), CallKind::Dispatch);
        assert_eq!(call_kind(Plain::DISPATCH_X as u64), CallKind::Dispatch);
        assert_eq!(call_kind(Plain::GRAPHICS_TABLE as u64), CallKind::SetTable);
        assert_eq!(call_kind(Plain::COMPUTE_TABLE as u64), CallKind::SetTable);
        assert_eq!(call_kind(GRAPHICS_TABLE_FILLED), CallKind::SetTable);
        assert_eq!(call_kind(COMPUTE_TABLE_FILLED), CallKind::SetTable);
        assert_eq!(call_kind(Plain::GRAPHICS_CONSTANT as u64), CallKind::SetCb);
        assert_eq!(call_kind(GRAPHICS_CONSTANTS), CallKind::SetCb);
        assert_eq!(call_kind(Plain::GRAPHICS_VIEW as u64), CallKind::SetView);
        assert_eq!(call_kind(BARRIER), CallKind::Barrier);
        assert_eq!(call_kind(BARRIER_GROUPS), CallKind::Barrier);
        assert_eq!(call_kind(Plain::SYNC as u64), CallKind::Barrier);
        assert_eq!(call_kind(Plain::SET_PIPELINE as u64), CallKind::State);
        assert_eq!(call_kind(VIEWPORTS), CallKind::State);
        assert_eq!(call_kind(RESET), CallKind::Other);
        assert_eq!(call_kind(CLOSE), CallKind::Other);

        let mut counts = [0u64; CallKind::COUNT];
        let mut ns = [0u64; CallKind::COUNT];
        counts[CallKind::Draw as usize] = 200;
        ns[CallKind::Draw as usize] = 4_000_000; // 4000 us across 2 frames = 2000 us/f, 20.00 us/c
        counts[CallKind::SetTable as usize] = 400;
        ns[CallKind::SetTable as usize] = 2_000_000; // 1000 us/f, 5.00 us/c
        record_profile_batch(&counts, &ns);
        let line = format_profile_line(&counts, &ns, 2.0);
        assert!(line.contains("draw: 100/f 2000us/f (20.00us/c)"), "line={line}");
        assert!(line.contains("set-table: 200/f 1000us/f (5.00us/c)"), "line={line}");
        // Reset global test deltas so other tests stay clean.
        for k in 0..CallKind::COUNT {
            PROFILE_COUNTS[k].swap(0, Relaxed);
            PROFILE_NS[k].swap(0, Relaxed);
        }
    }

    #[test]
    fn front_shadow_never_falsely_elides_freshly_refilled_table() {
        let mut f = Front::default();
        f.shadow_mut().reset(0);

        let handle = 0x4000_8000u64;
        // First bind with fill_seq = 1: not elided.
        assert!(!f.same_or_note_table(false, 2, handle, Some(1)));
        // Identical bind WITHOUT a new refill: safely elided.
        assert!(f.same_or_note_table(false, 2, handle, None));
        // Freshly refilled table at the EXACT SAME handle (fill_seq = 2): MUST NOT be elided!
        assert!(!f.same_or_note_table(false, 2, handle, Some(2)));
        // Subsequent identical bind without another refill: elided again.
        assert!(f.same_or_note_table(false, 2, handle, None));
        // Different slot with same handle: not elided.
        assert!(!f.same_or_note_table(false, 3, handle, None));
        // Compute vs graphics separation: not elided.
        assert!(!f.same_or_note_table(true, 2, handle, None));
    }

    #[test]
    fn copyback_thin_op_copy_into_block_round_trip() {
        let meta = CopyIntoBlockMeta {
            resource: 0x0000_7FF6_1234_5678,
            subresource: 3,
            offset: 0x1000,
            format: 28, // DXGI_FORMAT_R8G8B8A8_UNORM
            width: 256,
            height: 128,
            depth: 1,
            row_pitch: 1024,
        };
        let encoded = meta.encode();
        assert_eq!(CopyIntoBlockMeta::decode(&encoded), Some(meta));
        assert_eq!(CopyIntoBlockMeta::decode(&encoded[..4]), None);
        assert_ne!(COPY_INTO_BLOCK, EXTERNAL);
        assert_ne!(COPY_INTO_BLOCK, COPY_TEXTURE);
    }
}
