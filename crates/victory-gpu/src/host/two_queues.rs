//! Two host queues (`VICTORY_ASYNC_QUEUE`): off by default (`0` / unset),
//! planning-only on the single direct queue (`plan`), or an active host
//! `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue beside `DIRECT` (`1` / `on` /
//! `compute`).
//!
//! What [`Plan`] orders between the two queues, each as a `queue.Wait` on the
//! value the other queue signalled behind a submission (eliding waits already
//! covered on that queue and waits on submissions whose host fence completed):
//!
//! - copies in the card's memory ([`Why::Card`]): sends of title bytes and
//!   post-list compares are numbered in queue order, so a submission with them
//!   waits for the last submission on the other queue that had them;
//! - steps done on the card behind flights ([`Why::Steps`]): wait for the
//!   other queue's last submission;
//! - textures ([`Why::Texture`]): whole-resource state tracking and single-queue
//!   write ownership order any submission naming a texture behind the last
//!   submission on the other queue that named it;
//! - memory-value waits passed ahead of an in-flight writer ([`Why::Value`]):
//!   behind that writer flight if it ran on the other queue;
//! - tile mappings made while preparing ([`Why::Tiles`]): behind the other
//!   queue's last submission;
//! - drawing-state handoff ([`Why::Handoff`]): when a compute submission names
//!   a texture currently in a graphics-only state (`!COMPUTE_STATES`), a tiny
//!   direct-queue list transitions it to a compute-legal state first, signals
//!   the direct fence, and the compute queue waits for that signal;
//! - internal host submissions such as present copies ([`Why::Ours`]): behind
//!   the other queue's last submission.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// The list type of a title queue whose work goes to the compute queue.
pub(crate) const COMPUTE: u32 = 2;

/// Operating mode of `VICTORY_ASYNC_QUEUE`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    Plan,
    Active,
}

/// Parses `VICTORY_ASYNC_QUEUE` (`0`/unset/`off` -> [`Mode::Off`],
/// `plan` -> [`Mode::Plan`], `1`/`on`/`true`/`compute` -> [`Mode::Active`]).
pub(crate) fn parse_mode(raw: Option<&str>) -> Mode {
    let Some(s) = raw.map(str::trim) else {
        return Mode::Off;
    };
    if s.eq_ignore_ascii_case("plan") {
        Mode::Plan
    } else if s.eq_ignore_ascii_case("1")
        || s.eq_ignore_ascii_case("on")
        || s.eq_ignore_ascii_case("true")
        || s.eq_ignore_ascii_case("compute")
    {
        Mode::Active
    } else {
        Mode::Off
    }
}

/// Configured `VICTORY_ASYNC_QUEUE` mode for this process.
pub(crate) fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let parsed = parse_mode(std::env::var("VICTORY_ASYNC_QUEUE").ok().as_deref());
        if victory_core::larp_bus::ls_queues_on() {
            if parsed != Mode::Off {
                tracing::error!(
                    mode = ?parsed,
                    "VICTORY_LS_QUEUES=1 conflicts with legacy VICTORY_ASYNC_QUEUE: disabling legacy two_queues.rs in favor of larp second DIRECT queue"
                );
            }
            return Mode::Off;
        }
        if crate::barriers::active_or_pending() {
            if parsed != Mode::Off {
                tracing::error!(
                    mode = ?parsed,
                    "VICTORY_LS_ENHANCED_BARRIERS=1 conflicts with legacy VICTORY_ASYNC_QUEUE: disabling legacy two_queues.rs in favor of direct-queue enhanced barrier layouts"
                );
            }
            return Mode::Off;
        }
        match parsed {
            Mode::Off => {}
            Mode::Plan => {
                tracing::info!(
                    "submissions are planned for a compute queue beside the direct queue (VICTORY_ASYNC_QUEUE=plan); everything runs as before"
                );
            }
            Mode::Active => {
                tracing::info!(
                    "the title's compute queues run on a host compute queue beside the direct queue (VICTORY_ASYNC_QUEUE=1)"
                );
            }
        }
        parsed
    })
}

static COMPUTE_READY: AtomicBool = AtomicBool::new(false);

/// Whether `VICTORY_ASYNC_QUEUE=1` asked for a real host compute queue.
pub(crate) fn wanted_active() -> bool {
    mode() == Mode::Active
}

/// Records whether [`ComputeSide::create`] succeeded on the host device.
pub(crate) fn set_ready(ready: bool) {
    COMPUTE_READY.store(ready, Release);
}

/// Whether the second host `COMPUTE` queue is live and accepting compute lists.
#[inline]
pub(crate) fn active() -> bool {
    COMPUTE_READY.load(Acquire) && mode() == Mode::Active
}

/// A host queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Engine {
    Direct = 0,
    Compute = 1,
}

impl Engine {
    #[inline]
    pub(crate) const fn other(self) -> Self {
        match self {
            Engine::Direct => Engine::Compute,
            Engine::Compute => Engine::Direct,
        }
    }

    #[inline]
    pub(crate) const fn d3d_type(self) -> D3D12_COMMAND_LIST_TYPE {
        match self {
            Engine::Direct => D3D12_COMMAND_LIST_TYPE_DIRECT,
            Engine::Compute => D3D12_COMMAND_LIST_TYPE_COMPUTE,
        }
    }
}

/// Host engine to record title command lists of `kind` onto.
#[inline]
pub(crate) fn list_engine(kind: u32) -> Engine {
    if kind == COMPUTE && active() {
        Engine::Compute
    } else {
        Engine::Direct
    }
}

/// What a submission of the title's compute queue holds that a compute list
/// cannot hold, as the layer records it now (bits of [`Ask::holds`]).
/// A texture read in both read states (0x40 | 0x80): on a compute list it
/// would be the first alone. Counted; the plan takes it as done.
pub(crate) const READ: u8 = 1;
/// A list begins or ends with a texture in a drawing state (render target,
/// depth, resolve, index, the pixel shader's read, ...) other than that read.
/// The submission stays on the direct queue.
pub(crate) const STATE: u8 = 2;
/// A depth texture with a colour twin: copied through a drawn pass. The
/// submission stays on the direct queue.
pub(crate) const TWINS: u8 = 4;
/// A texture it names is in a drawing state now: the move out of it is
/// made on the direct queue first ([`Why::Handoff`]).
pub(crate) const NOW: u8 = 8;

/// The resource state bits a compute list may name: vertex and constant
/// buffer, unordered access, non-pixel shader resource, indirect argument,
/// copy destination and source, acceleration structure.
pub(crate) const COMPUTE_STATES: u32 = 0x1 | 0x8 | 0x40 | 0x200 | 0x400 | 0x800 | 0x40_0000;
/// The pixel shader's read state.
const PIXEL_READ: u32 = 0x80;
/// Depth-stencil read state.
const DEPTH_READ: u32 = 0x20;
/// Non-pixel shader resource state.
const NON_PIXEL_READ: u32 = 0x40;

/// Valid `D3D12_BARRIER_SYNC` bits on a `COMPUTE` command list (`ALL`,
/// `COMPUTE_SHADING`, `RAYTRACING`, `COPY`, `EXECUTE_INDIRECT`,
/// `CLEAR_UNORDERED_ACCESS_VIEW`, and RTAS build/copy/postbuild).
pub(crate) const COMPUTE_BARRIER_SYNC: u32 =
    0x1 | 0x80 | 0x100 | 0x200 | 0x800 | 0x8000 | 0x80_0000 | 0x100_0000 | 0x200_0000;

/// Maps a requested `D3D12_RESOURCE_STATES` bitmask onto states legal inside a
/// `D3D12_COMMAND_LIST_TYPE_COMPUTE` command list (`(out & !COMPUTE_STATES) == 0`).
#[inline]
pub(crate) const fn compute_state(wanted: u32) -> u32 {
    let legal = wanted & COMPUTE_STATES;
    if legal != 0 {
        legal
    } else if wanted & (PIXEL_READ | DEPTH_READ) != 0 {
        NON_PIXEL_READ
    } else {
        0
    }
}

/// Maps `D3D12_BARRIER_SYNC` bits onto stages legal inside a `COMPUTE` command list.
#[inline]
pub(crate) const fn compute_sync(bits: u32) -> u32 {
    if bits == 0 {
        return 0;
    }
    let mut out = bits & COMPUTE_BARRIER_SYNC;
    if bits & 0x1000 != 0 {
        // `D3D12_BARRIER_SYNC_ALL_SHADING` -> `COMPUTE_SHADING`.
        out |= 0x80;
    }
    if out == 0 { 0x1 } else { out }
}

/// What [`READ`] and [`STATE`] say of a texture a list begins with `first`
/// and ends with `last`.
pub(crate) fn holds_of(first: u32, last: u32) -> u8 {
    let drawing = (first | last) & !COMPUTE_STATES;
    if drawing == 0 {
        0
    } else if drawing == PIXEL_READ {
        READ
    } else {
        STATE
    }
}

/// Why a submission waits for the other queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    Card = 0,
    Steps,
    Texture,
    Value,
    Tiles,
    Handoff,
    Ours,
}
const WHYS: usize = 7;

/// What is known of a submission when it is sent.
pub(crate) struct Ask<'a> {
    /// Its number among the submissions started.
    pub(crate) number: u64,
    /// The list type of the title queue it was given to (`None`: ours).
    pub(crate) title: Option<u32>,
    /// [`READ`], [`STATE`], [`TWINS`], [`NOW`].
    pub(crate) holds: u8,
    /// It has sends to copies in the card's memory or a compare behind it.
    pub(crate) card: bool,
    /// Steps of it are done on the card behind the flights.
    pub(crate) steps: bool,
    /// Tiles were mapped while it was prepared.
    pub(crate) tiles: bool,
    /// The host textures its lists name.
    pub(crate) textures: &'a [usize],
    /// The numbers of the submissions whose bottom-of-pipe writes met waits
    /// this submission passed.
    pub(crate) after: &'a [u64],
}

/// Where a submission would go: the queue, the value signalled behind it
/// there, and the wait put before it, if one is needed (the other queue's
/// value, and why).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Placed {
    pub(crate) engine: Engine,
    pub(crate) value: u64,
    pub(crate) wait: Option<(u64, Why)>,
}

/// Active placement of a real submission across `[Direct, Compute]`, aligned
/// with the authoritative hardware fence counters.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct ActivePlaced {
    pub(crate) engine: Engine,
    pub(crate) value: u64,
    pub(crate) wait: Option<(u64, Why)>,
    pub(crate) handoff_fence: Option<u64>,
    pub(crate) post_direct_fence: Option<u64>,
}

impl ActivePlaced {
    /// The `(Engine, fence_value)` whose completion proves the whole submission
    /// (including any trailing planar depth-twin pass on `Direct`) has run.
    #[inline]
    pub(crate) const fn flight_target(&self) -> (Engine, u64) {
        match self.post_direct_fence {
            Some(pf) => (Engine::Direct, pf),
            None => (self.engine, self.value),
        }
    }
}

/// A submission as the plan remembers it: number, queue, value.
type Sent = (u64, Engine, u64);

/// How many submissions are remembered for the waits for memory values
/// (a frame has about thirty).
const REMEMBERED: usize = 4096;

/// The two queues' order ([`Plan::place`]).
#[derive(Default)]
pub(crate) struct Plan {
    /// The value signalled behind the last submission on each queue.
    sent: [u64; 2],
    /// The other queue's value each queue waits behind already.
    waited: [u64; 2],
    /// Each queue's last submission, and its last with copies in the
    /// card's memory.
    last: [Option<Sent>; 2],
    card: [Option<Sent>; 2],
    /// The last submission that named each texture.
    textures: HashMap<usize, Sent>,
    /// The submissions lately, in order.
    recent: VecDeque<Sent>,
}

impl Plan {
    /// Places the submission `ask` sent now; `finished`: the submissions up to
    /// this number have finished (nothing waits for them).
    pub(crate) fn place(&mut self, ask: &Ask, finished: u64) -> Placed {
        let engine = match ask.title {
            Some(COMPUTE) if ask.holds & (STATE | TWINS) == 0 => Engine::Compute,
            _ => Engine::Direct,
        };
        let mut fences = self.sent;
        let active = self.place_active(
            ask,
            finished,
            engine == Engine::Compute,
            engine == Engine::Compute && ask.holds & NOW != 0,
            &[],
            &mut fences,
        );
        Placed {
            engine: active.engine,
            value: active.value,
            wait: active.wait,
        }
    }

    /// Places a submission using authoritative `[Direct, Compute]` hardware
    /// fence counters `fences`, keeping `Plan`'s stored fence values 1:1 with
    /// `ID3D12CommandQueue::Signal` even when internal `Direct` work
    /// (`card_back`, multi-group sync submits) advances `fences[0]`.
    pub(crate) fn place_active(
        &mut self,
        ask: &Ask,
        finished: u64,
        runs_compute: bool,
        need_handoff: bool,
        post_direct_textures: &[usize],
        fences: &mut [u64; 2],
    ) -> ActivePlaced {
        self.sent[0] = self.sent[0].max(fences[0]);
        self.sent[1] = self.sent[1].max(fences[1]);
        let engine = if runs_compute {
            Engine::Compute
        } else {
            Engine::Direct
        };
        let (q, o) = (engine as usize, 1 - engine as usize);
        // What it has to come behind, on the other queue: the highest value.
        let mut need: Option<(u64, Why)> = None;
        let mut behind = |dep: Option<Sent>, why: Why| {
            if let Some((number, on, value)) = dep
                && on != engine
                && number > finished
                && need.is_none_or(|(v, _)| value > v)
            {
                need = Some((value, why));
            }
        };
        if ask.title.is_none() {
            behind(self.last[o], Why::Ours);
        }
        if ask.steps {
            behind(self.last[o], Why::Steps);
        }
        if ask.tiles {
            behind(self.last[o], Why::Tiles);
        }
        if ask.card {
            behind(self.card[o], Why::Card);
        }
        for t in ask.textures {
            behind(self.textures.get(t).copied(), Why::Texture);
        }
        for &af in ask.after {
            if af > finished {
                let at = self.recent.partition_point(|s| s.0 < af);
                behind(self.recent.get(at).copied().filter(|s| s.0 == af), Why::Value);
            }
        }
        let mut handoff_fence = None;
        if engine == Engine::Compute && need_handoff {
            // A list on the direct queue, after everything sent there, with a
            // signal of its own.
            self.sent[Engine::Direct as usize] += 1;
            let hf = self.sent[Engine::Direct as usize];
            handoff_fence = Some(hf);
            let handoff = (u64::MAX, Engine::Direct, hf);
            self.last[Engine::Direct as usize] = Some(handoff);
            behind(Some(handoff), Why::Handoff);
        }
        let wait = need.filter(|&(value, _)| value > self.waited[q]);
        if let Some((value, _)) = wait {
            self.waited[q] = value;
        }
        self.sent[q] += 1;
        let value = self.sent[q];
        let sent = (ask.number, engine, value);
        self.last[q] = Some(sent);
        if ask.card {
            self.card[q] = Some(sent);
        }
        for &t in ask.textures {
            self.textures.insert(t, sent);
        }
        let mut post_direct_fence = None;
        let mut flight_sent = sent;
        if engine == Engine::Compute && !post_direct_textures.is_empty() {
            self.sent[Engine::Direct as usize] += 1;
            let pf = self.sent[Engine::Direct as usize];
            post_direct_fence = Some(pf);
            self.waited[Engine::Direct as usize] =
                self.waited[Engine::Direct as usize].max(value);
            let post = (ask.number, Engine::Direct, pf);
            self.last[Engine::Direct as usize] = Some(post);
            for &t in post_direct_textures {
                self.textures.insert(t, post);
            }
            flight_sent = post;
        }
        if self.textures.len() > 4 * REMEMBERED {
            self.textures.retain(|_, s| s.0 > finished);
        }
        self.recent.push_back(flight_sent);
        if self.recent.len() > REMEMBERED {
            self.recent.pop_front();
        }
        *fences = self.sent;
        ActivePlaced {
            engine,
            value,
            wait,
            handoff_fence,
            post_direct_fence,
        }
    }
}

/// Multi-engine prefix of [`super::LINE`] that can land once the host fences
/// `[Direct, Compute]` have reached `completed`. Stops at the first flight
/// whose engine's fence has not yet reached its target (treating `u64::MAX` as
/// device-removed / unreached so no flight lands on a lost device).
pub(crate) fn landable_engines(line: &[Option<(Engine, u64)>], completed: [u64; 2]) -> usize {
    line.iter()
        .position(|item| {
            item.is_some_and(|(engine, target)| {
                let done = completed[engine as usize];
                done == u64::MAX || done < target
            })
        })
        .unwrap_or(line.len())
}

type InFlightHelper = (
    u64,
    super::Prelude,
    Vec<Arc<crate::resource::HostTexture>>,
);

/// Host `D3D12_COMMAND_LIST_TYPE_COMPUTE` queue, its fence, and pooled
/// `DIRECT` helper command lists for [`Why::Handoff`] / planar depth-twin fixes.
pub(crate) struct ComputeSide {
    pub(crate) queue: ID3D12CommandQueue,
    pub(crate) fence: ID3D12Fence,
    submitted: AtomicU64,
    helpers: Mutex<(Vec<super::Prelude>, VecDeque<InFlightHelper>)>,
}

// SAFETY: D3D12 queues, fences, allocators and command lists are free-threaded;
// `helpers` is synchronized by its `Mutex` and `submitted` is updated under
// `Host::submitted`.
unsafe impl Send for ComputeSide {}
// SAFETY: as above.
unsafe impl Sync for ComputeSide {}

const HELPERS_KEPT: usize = 64;

impl ComputeSide {
    /// Creates the host compute queue and fence when `VICTORY_ASYNC_QUEUE=1`
    /// is enabled; returns `None` without creating any D3D12 object when off
    /// or `=plan`.
    pub(crate) fn create(device: &ID3D12Device) -> Option<Self> {
        if !wanted_active() {
            set_ready(false);
            return None;
        }
        // SAFETY: plain D3D12 compute queue and fence creation on our live device.
        let made: windows::core::Result<(ID3D12CommandQueue, ID3D12Fence)> = unsafe {
            (|| {
                let queue: ID3D12CommandQueue =
                    device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                        ..Default::default()
                    })?;
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                Ok((queue, fence))
            })()
        };
        match made {
            Ok((queue, fence)) => {
                super::name(&queue, || "victory compute queue".into());
                super::name(&fence, || "victory compute fence".into());
                set_ready(true);
                Some(ComputeSide {
                    queue,
                    fence,
                    submitted: AtomicU64::new(0),
                    helpers: Mutex::new((Vec::new(), VecDeque::new())),
                })
            }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "no host compute queue: the title's compute queues stay on the direct queue"
                );
                set_ready(false);
                None
            }
        }
    }

    #[inline]
    pub(crate) fn submitted(&self) -> u64 {
        self.submitted.load(Acquire)
    }

    #[inline]
    pub(crate) fn set_submitted(&self, value: u64) {
        self.submitted.store(value, Release);
    }

    #[inline]
    pub(crate) fn bump_submitted(&self) -> u64 {
        let next = self.submitted.load(Relaxed) + 1;
        self.submitted.store(next, Release);
        next
    }

    #[inline]
    pub(crate) fn completed(&self) -> u64 {
        // SAFETY: plain query on our live compute fence.
        unsafe { self.fence.GetCompletedValue() }
    }

    fn take_helper(&self, host: &super::Host) -> Option<super::Prelude> {
        // SAFETY: plain query on the host's direct fence.
        let done = unsafe { host.fence.GetCompletedValue() };
        let mut retired_over_cap = Vec::new();
        let cached = {
            let mut helpers = self.helpers.lock().unwrap_or_else(|e| e.into_inner());
            let (free, in_flight) = &mut *helpers;
            while let Some(&(target, _, _)) = in_flight.front() {
                if !super::fence_reached(done, target) {
                    break;
                }
                if let Some((_, prelude, held)) = in_flight.pop_front() {
                    if free.len() < HELPERS_KEPT {
                        free.push(prelude);
                        retired_over_cap.push((None, held));
                    } else {
                        retired_over_cap.push((Some(prelude), held));
                    }
                }
            }
            free.pop()
        };
        for (prelude, _held) in retired_over_cap {
            if prelude.is_some() {
                super::PRELUDES_ALIVE.fetch_sub(1, Relaxed);
            }
        }
        cached.or_else(|| host.make_prelude_for(Engine::Direct))
    }

    fn keep_helper(
        &self,
        direct_fence: u64,
        prelude: super::Prelude,
        held: Vec<Arc<crate::resource::HostTexture>>,
    ) {
        let mut helpers = self.helpers.lock().unwrap_or_else(|e| e.into_inner());
        helpers.1.push_back((direct_fence, prelude, held));
    }
}

/// Recorded `DIRECT` helper command list kept alive until its direct-queue
/// fence value completes.
pub(crate) struct PreparedHelper {
    pub(crate) cmd: ID3D12CommandList,
    prelude: super::Prelude,
    held: Vec<Arc<crate::resource::HostTexture>>,
}

/// Whether submissions are planned or routed across two host queues
/// (`VICTORY_ASYNC_QUEUE=plan` or `VICTORY_ASYNC_QUEUE=1`; off by default).
pub(crate) fn on() -> bool {
    mode() != Mode::Off
}

thread_local! {
    /// The title queue whose submission this thread sends now: its list
    /// type, and the submissions whose bottom-of-pipe writes met waits it
    /// passed ([`for_title`]).
    static TITLE: std::cell::RefCell<Option<(u32, Vec<u64>)>> = const { std::cell::RefCell::new(None) };
}

/// Runs `send`, which sends a submission of a title queue whose lists are of
/// type `kind`; `after` is the batch token from [`take_after`] (0: none).
pub(crate) fn for_title<R>(kind: Option<u32>, after: u64, send: impl FnOnce() -> R) -> R {
    let flights = if after != 0 {
        resolve_after_token(after)
    } else {
        Vec::new()
    };
    let was = TITLE.with(|t| t.replace(kind.map(|k| (k, flights))));
    struct Restore(Option<(u32, Vec<u64>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let prev = self.0.take();
            TITLE.with(|t| {
                *t.borrow_mut() = prev;
            });
        }
    }
    let _restore = Restore(was);
    send()
}

/// The list type of the title queue whose submission this thread sends.
pub(crate) fn title_kind() -> Option<u32> {
    TITLE.with(|t| t.borrow().as_ref().map(|x| x.0))
}

/// Waits for memory values passed because flights will write them, by the
/// title queue that passed them (its address) and the flights' numbers
/// (deduped, preserving every distinct flight across both engines).
static AFTER: Mutex<Vec<(usize, Vec<u64>)>> = Mutex::new(Vec::new());

/// Handed-out flight lists for [`take_after`] tokens `(next_token, [(token, queue, flights)])`,
/// preserving the `u64` signature across `queue` and `queue::behind` while carrying
/// the full `Vec<u64>` of flights into [`for_title`].
#[allow(clippy::type_complexity)]
static TAKEN_AFTER: Mutex<(u64, VecDeque<(u64, usize, Vec<u64>)>)> =
    Mutex::new((0, VecDeque::new()));

fn push_after_flight(after: &mut Vec<(usize, Vec<u64>)>, queue: usize, by: u64) {
    if by == 0 {
        return;
    }
    match after.iter_mut().find(|a| a.0 == queue) {
        Some((_, list)) => {
            if !list.contains(&by) {
                list.push(by);
            }
        }
        None => after.push((queue, vec![by])),
    }
}

fn mint_after_token(
    after: &mut Vec<(usize, Vec<u64>)>,
    taken: &mut (u64, VecDeque<(u64, usize, Vec<u64>)>),
    queue: usize,
) -> u64 {
    let Some(pos) = after.iter().position(|a| a.0 == queue) else {
        return 0;
    };
    let mut flights = after.swap_remove(pos).1;
    if flights.is_empty() {
        return 0;
    }
    // Merge any unconsumed token for the same queue (e.g. joined parts calling
    // `after = after.max(take_after(q))` before a single `for_title`).
    let mut i = 0;
    while i < taken.1.len() {
        if taken.1[i].1 == queue {
            if let Some((_, _, prev)) = taken.1.remove(i) {
                for f in prev {
                    if !flights.contains(&f) {
                        flights.push(f);
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    flights.sort_unstable();
    taken.0 = taken.0.wrapping_add(1).max(1);
    let token = taken.0;
    if taken.1.len() >= 256 {
        taken.1.pop_front();
    }
    taken.1.push_back((token, queue, flights));
    token
}

fn resolve_after_token(token: u64) -> Vec<u64> {
    if token == 0 {
        return Vec::new();
    }
    let mut taken = TAKEN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
    match taken.1.iter().position(|(t, _, _)| *t == token) {
        Some(i) => taken.1.remove(i).map_or_else(Vec::new, |(_, _, f)| f),
        None => Vec::new(),
    }
}

/// Queue `queue` passed `wait`: if a flight in the air meets it, its next
/// submission comes behind that flight.
pub(crate) fn value_passed(queue: usize, wait: &crate::list::ValueWait) {
    if !on() {
        return;
    }
    let Some(by) = super::late_met_by(wait) else {
        return;
    };
    let mut after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
    push_after_flight(&mut after, queue, by);
}

/// What queue `queue`'s next submission comes behind ([`value_passed`]; 0:
/// nothing), taken as a token resolved by [`for_title`].
pub(crate) fn take_after(queue: usize) -> u64 {
    if !on() {
        return 0;
    }
    let mut after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
    let mut taken = TAKEN_AFTER.lock().unwrap_or_else(|e| e.into_inner());
    mint_after_token(&mut after, &mut taken, queue)
}

/// Tile mappings put on the direct queue so far ([`Ask::tiles`]).
static TILES: AtomicU64 = AtomicU64::new(0);

/// Tiles were mapped on the direct queue.
pub(crate) fn tiles_mapped() {
    TILES.fetch_add(1, Relaxed);
}

/// What [`Host::submit`](super::Host) finds out about a submission before
/// its lists' preludes move the textures' states.
pub(crate) struct Probe {
    title: Option<u32>,
    after: Vec<u64>,
    holds: u8,
    textures: Vec<usize>,
    tiles: u64,
}

/// Looks at the lists of a submission about to be prepared.
pub(crate) fn probe(runs: &[&super::HostList]) -> Probe {
    let mut holds = 0;
    let mut textures = Vec::new();
    let is_active = active();
    for list in runs {
        let states = list.states.lock().unwrap_or_else(|e| e.into_inner());
        for (key, (first, last, copy)) in states.iter() {
            textures.push(*key);
            holds |= holds_of(*first, *last);
            if copy.state.load(Relaxed) & !COMPUTE_STATES != 0 {
                holds |= NOW;
            }
        }
        drop(states);
        {
            let deferred = list.deferred();
            textures.extend_from_slice(&deferred.cross_queue_keys);
        }
        let twins = list.twins.lock().unwrap_or_else(|e| e.into_inner());
        if !twins.is_empty() {
            holds |= TWINS;
            if is_active {
                for u in twins.values() {
                    textures.push(Arc::as_ptr(&u.depth) as usize);
                    textures.push(Arc::as_ptr(&u.twin.colour) as usize);
                    if let Some(plane) = &u.twin.plane {
                        textures.push(Arc::as_ptr(plane) as usize);
                    }
                }
            }
        }
    }
    textures.sort_unstable();
    textures.dedup();
    let (title, after) = TITLE.with(|t| match t.borrow().as_ref() {
        Some((k, af)) => (Some(*k), af.clone()),
        None => (None, Vec::new()),
    });
    Probe {
        title,
        after,
        holds,
        textures,
        tiles: TILES.load(Relaxed),
    }
}

/// Adds textures uploaded by `prelude_uploads` into `probe.textures` when
/// [`active`] is on so [`Why::Texture`] orders cross-queue uploads too.
pub(crate) fn extend_probe_uploads(
    probe: &mut Option<Probe>,
    uploads: &[(crate::texture::PreludeUpload, bool)],
) {
    if !active() || uploads.is_empty() {
        return;
    }
    let Some(p) = probe.as_mut() else {
        return;
    };
    for (upload, _) in uploads {
        p.textures.push(Arc::as_ptr(&upload.copy) as usize);
    }
    p.textures.sort_unstable();
    p.textures.dedup();
}

/// Before `HostList::prelude` runs for a compute-queue submission: records a
/// `DIRECT` handoff command list moving any texture currently in a drawing
/// state (`!COMPUTE_STATES`) into a compute-legal state (`first`, `COPY_DEST`,
/// or `COMMON`), updating `copy.state` so the compute prelude only emits
/// compute-legal transitions.
pub(crate) fn prepare_handoff(
    host: &super::Host,
    runs: &[&super::HostList],
    uploads: &[Vec<(crate::texture::PreludeUpload, bool)>],
    probe: &mut Option<Probe>,
) -> Option<PreparedHelper> {
    const COPY_DEST: u32 = 0x400;
    let compute = host.compute.as_ref()?;
    let mut seen = std::collections::HashSet::new();
    let mut targets: Vec<(Arc<crate::resource::HostTexture>, u32)> = Vec::new();
    for (n, list) in runs.iter().enumerate() {
        {
            let twins = list.twins.lock().unwrap_or_else(|e| e.into_inner());
            for u in twins.values() {
                for tex in [Some(&u.depth), Some(&u.twin.colour), u.twin.plane.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    let key = Arc::as_ptr(tex) as usize;
                    if let Some(p) = probe.as_mut() {
                        p.textures.push(key);
                    }
                    if seen.insert(key) {
                        targets.push((tex.clone(), 0));
                    }
                }
            }
        }
        if let Some(list_uploads) = uploads.get(n) {
            for (upload, _) in list_uploads {
                let key = Arc::as_ptr(&upload.copy) as usize;
                if let Some(p) = probe.as_mut() {
                    p.textures.push(key);
                }
                if seen.insert(key) {
                    targets.push((upload.copy.clone(), COPY_DEST));
                }
            }
        }
        {
            let states = list.states.lock().unwrap_or_else(|e| e.into_inner());
            for (&key, &(first, _, ref copy)) in states.iter() {
                if let Some(p) = probe.as_mut() {
                    p.textures.push(key);
                }
                if seen.insert(key) {
                    targets.push((copy.clone(), compute_state(first)));
                }
            }
        }
    }
    if let Some(p) = probe.as_mut() {
        p.textures.sort_unstable();
        p.textures.dedup();
    }
    let mut barriers = Vec::new();
    let mut held = Vec::new();
    for (copy, target) in targets {
        let real = copy.state.load(Relaxed);
        if real & !COMPUTE_STATES != 0 {
            let to = super::legal_for(copy.flags(), compute_state(target));
            barriers.push(super::transition(
                &copy.texture,
                D3D12_RESOURCE_STATES(real as i32),
                D3D12_RESOURCE_STATES(to as i32),
            ));
            copy.state.store(to, Relaxed);
            held.push(copy);
        }
    }
    if barriers.is_empty() {
        return None;
    }
    if let Some(p) = probe.as_mut() {
        p.holds |= NOW;
    }
    let Some((allocator, list)) = compute.take_helper(host) else {
        super::fail(format_args!(
            "no direct host list to hand textures over to the compute queue"
        ));
    };
    // SAFETY: `take_helper` only returns allocators whose prior direct fence
    // completed; `held` keeps every referenced texture alive past execution.
    let recorded: windows::core::Result<ID3D12CommandList> = unsafe {
        (|| {
            allocator.Reset()?;
            list.Reset(&allocator, None)?;
            crate::barstat::rb(&list, &barriers);
            list.Close()?;
            list.cast()
        })()
    };
    match recorded {
        Ok(cmd) => Some(PreparedHelper {
            cmd,
            prelude: (allocator, list),
            held,
        }),
        Err(e) => super::fail(format_args!(
            "direct handoff list for compute queue failed to record ({e})"
        )),
    }
}

/// Records a trailing `DIRECT` helper command list for any planar depth-twin
/// (`twin.plane.is_some()`) written on a `COMPUTE` command list, leaving both
/// `depth` (`0x40`) and `plane` (`0x8`) in compute-legal states afterwards.
pub(crate) fn prepare_plane_fixes(
    host: &super::Host,
    fixes: Vec<(Arc<crate::resource::HostTexture>, Arc<crate::resource::Twin>)>,
    probe: &mut Option<Probe>,
) -> (Option<PreparedHelper>, Vec<usize>) {
    if fixes.is_empty() {
        return (None, Vec::new());
    }
    let Some(compute) = host.compute.as_ref() else {
        return (None, Vec::new());
    };
    let mut deduped: Vec<(Arc<crate::resource::HostTexture>, Arc<crate::resource::Twin>)> =
        Vec::new();
    for (depth, twin) in fixes {
        if twin.plane.is_none() {
            continue;
        }
        deduped.retain(|(d, t)| !(Arc::ptr_eq(d, &depth) && Arc::ptr_eq(t, &twin)));
        deduped.push((depth, twin));
    }
    if deduped.is_empty() {
        return (None, Vec::new());
    }
    let Some((allocator, list)) = compute.take_helper(host) else {
        super::fail(format_args!(
            "no direct host list for a compute depth-plane twin pass"
        ));
    };
    let mut held = Vec::new();
    let mut post_textures = Vec::new();
    const DEPTH_WRITE: u32 = 0x10;
    const PIXEL_READ_STATE: u32 = 0x80;
    const UNORDERED_ACCESS: u32 = 0x8;
    // SAFETY: `take_helper` returns an idle direct allocator/list; resources are
    // held in `held` until the trailing direct fence completes.
    let recorded: windows::core::Result<ID3D12CommandList> = unsafe {
        (|| {
            allocator.Reset()?;
            list.Reset(&allocator, None)?;
            for (depth, twin) in &deduped {
                let Some(plane) = &twin.plane else {
                    continue;
                };
                let d_real = depth.state.load(Relaxed);
                let p_real = plane.state.load(Relaxed);
                let mut pre = Vec::with_capacity(2);
                if d_real != DEPTH_WRITE {
                    pre.push(super::transition(
                        &depth.texture,
                        D3D12_RESOURCE_STATES(d_real as i32),
                        D3D12_RESOURCE_STATES(DEPTH_WRITE as i32),
                    ));
                }
                if p_real != PIXEL_READ_STATE {
                    pre.push(super::transition(
                        &plane.texture,
                        D3D12_RESOURCE_STATES(p_real as i32),
                        D3D12_RESOURCE_STATES(PIXEL_READ_STATE as i32),
                    ));
                }
                if !pre.is_empty() {
                    crate::barstat::rb(&list, &pre);
                }
                super::record_plane_pass(&list, &depth.texture, &plane.texture, &twin.plane_views);
                let d_after = super::legal_for(depth.flags(), NON_PIXEL_READ);
                let post = [
                    super::transition(
                        &plane.texture,
                        D3D12_RESOURCE_STATES(PIXEL_READ_STATE as i32),
                        D3D12_RESOURCE_STATES(UNORDERED_ACCESS as i32),
                    ),
                    super::transition(
                        &depth.texture,
                        D3D12_RESOURCE_STATES(DEPTH_WRITE as i32),
                        D3D12_RESOURCE_STATES(d_after as i32),
                    ),
                ];
                crate::barstat::rb(&list, &post);
                plane.state.store(UNORDERED_ACCESS, Relaxed);
                depth.state.store(d_after, Relaxed);
                let d_key = Arc::as_ptr(depth) as usize;
                let p_key = Arc::as_ptr(plane) as usize;
                post_textures.push(d_key);
                post_textures.push(p_key);
                held.push(depth.clone());
                held.push(plane.clone());
            }
            list.Close()?;
            list.cast()
        })()
    };
    post_textures.sort_unstable();
    post_textures.dedup();
    if let Some(p) = probe.as_mut() {
        p.textures.extend_from_slice(&post_textures);
        p.textures.sort_unstable();
        p.textures.dedup();
    }
    match recorded {
        Ok(cmd) => (
            Some(PreparedHelper {
                cmd,
                prelude: (allocator, list),
                held,
            }),
            post_textures,
        ),
        Err(e) => super::fail(format_args!(
            "direct depth-plane twin pass behind compute failed to record ({e})"
        )),
    }
}

/// Emits any `Direct -> Compute` handoff list + signal on `host.queue` and any
/// cross-queue `Wait(other_fence, val)` on the target queue BEFORE
/// `card_record` submits `sync`.
pub(crate) fn emit_before_card(
    host: &super::Host,
    placed: &ActivePlaced,
    handoff: Option<PreparedHelper>,
) {
    if let (Some(hf), Some(helper)) = (placed.handoff_fence, handoff)
        && let Some(compute) = host.compute.as_ref()
    {
        // SAFETY: closed direct helper list; `hf` was allocated monotonically
        // under `Host::submitted` in submission/publishing order.
        let signalled = unsafe {
            super::before_send(&host.queue);
            host.queue.ExecuteCommandLists(&[Some(helper.cmd)]);
            host.card_sent();
            host.queue.Signal(&host.fence, hf)
        };
        if let Err(e) = signalled {
            super::fail(format_args!(
                "direct handoff signal ({hf}) for compute queue failed ({e})"
            ));
        }
        compute.keep_helper(hf, helper.prelude, helper.held);
    }
    if let Some((wval, _)) = placed.wait {
        let target_queue = host.queue_for(placed.engine);
        let other_fence = host.fence_for(placed.engine.other());
        // SAFETY: `other_fence` has already been signalled with `>= wval` on
        // the other queue by an earlier submission or the handoff just above.
        if let Err(e) = unsafe { target_queue.Wait(other_fence, wval) } {
            super::fail(format_args!(
                "cross-queue fence Wait({wval}) on {:?} failed ({e})",
                placed.engine
            ));
        }
    }
}

/// Emits any trailing `Direct` planar depth-twin pass behind a `Compute`
/// submission (`Wait(compute_fence, placed.value)` -> `ExecuteCommandLists` ->
/// `Signal(direct_fence, pf)`).
pub(crate) fn emit_after_lists(
    host: &super::Host,
    placed: &ActivePlaced,
    post_plane: Option<PreparedHelper>,
) {
    let (Some(pf), Some(helper), Some(compute)) =
        (placed.post_direct_fence, post_plane, host.compute.as_ref())
    else {
        return;
    };
    // SAFETY: `compute.fence` was just signalled with `placed.value` on
    // `compute.queue`; `pf` was allocated monotonically on `host.fence`.
    let ran = unsafe {
        host.queue
            .Wait(&compute.fence, placed.value)
            .and_then(|()| {
                super::before_send(&host.queue);
                host.queue.ExecuteCommandLists(&[Some(helper.cmd)]);
                host.card_sent();
                host.queue.Signal(&host.fence, pf)
            })
    };
    if let Err(e) = ran {
        super::fail(format_args!(
            "direct depth-plane twin pass behind compute ({pf}) failed ({e})"
        ));
    }
    compute.keep_helper(pf, helper.prelude, helper.held);
}

static PLAN: Mutex<Option<Plan>> = Mutex::new(None);

/// Since the last frame line: submissions by the title queue's type (direct,
/// compute, copy, ours or not known); lists of the compute queues'; of
/// those submissions, the ones with [`READ`], [`STATE`], [`TWINS`], [`NOW`],
/// the ones placed on the compute queue, and those of them without a wait;
/// waits by [`Why`]; waits of the compute queue for the direct one.
static STATS: [AtomicU64; 12 + WHYS] = [const { AtomicU64::new(0) }; 12 + WHYS];
const LISTS: usize = 4;
const HELD: usize = 5;
const PLACED: usize = 9;
const FREE: usize = 10;
const COMPUTE_WAITS: usize = 11;
const WAITS: usize = 12;

fn record_stats(title: Option<u32>, holds: u8, lists: usize, engine: Engine, wait: Option<(u64, Why)>) {
    let by = match title {
        Some(0) => 0,
        Some(COMPUTE) => 1,
        Some(3) => 2,
        _ => 3,
    };
    STATS[by].fetch_add(1, Relaxed);
    if title == Some(COMPUTE) {
        STATS[LISTS].fetch_add(lists as u64, Relaxed);
        for (i, bit) in [READ, STATE, TWINS, NOW].into_iter().enumerate() {
            if holds & bit != 0 {
                STATS[HELD + i].fetch_add(1, Relaxed);
            }
        }
    }
    if engine == Engine::Compute {
        STATS[PLACED].fetch_add(1, Relaxed);
        if wait.is_none() {
            STATS[FREE].fetch_add(1, Relaxed);
        }
    }
    if let Some((_, why)) = wait {
        STATS[WAITS + why as usize].fetch_add(1, Relaxed);
        if engine == Engine::Compute {
            STATS[COMPUTE_WAITS].fetch_add(1, Relaxed);
        }
    }
}

/// Places a submission ([`Plan::place`]): `number` as in [`Ask::number`],
/// `card` and `steps` as there, `lists` its host lists, `finished` as there.
pub(crate) fn place(probe: Probe, number: u64, card: bool, steps: bool, lists: usize, finished: u64) {
    let title = probe.title;
    let ask = Ask {
        number,
        title,
        holds: probe.holds,
        card,
        steps,
        tiles: TILES.load(Relaxed) != probe.tiles,
        textures: &probe.textures,
        after: &probe.after,
    };
    let placed = {
        let mut plan = PLAN.lock().unwrap_or_else(|e| e.into_inner());
        plan.get_or_insert_with(Plan::default).place(&ask, finished)
    };
    record_stats(title, ask.holds, lists, placed.engine, placed.wait);
}

/// Places an active two-queue submission under `Host::submitted`, aligning
/// `Plan` with `[direct_submitted, compute_submitted]` and updating both.
#[allow(clippy::too_many_arguments)]
pub(crate) fn place_active_submission(
    host: &super::Host,
    direct_submitted: &mut u64,
    probe: Probe,
    runs_compute: bool,
    need_handoff: bool,
    post_direct_textures: &[usize],
    number: u64,
    card: bool,
    steps: bool,
    lists: usize,
    finished: u64,
) -> ActivePlaced {
    let title = probe.title;
    let stat_title = if runs_compute && title.is_none() {
        Some(COMPUTE)
    } else {
        title
    };
    let ask = Ask {
        number,
        title,
        holds: probe.holds,
        card,
        steps,
        tiles: TILES.load(Relaxed) != probe.tiles,
        textures: &probe.textures,
        after: &probe.after,
    };
    let compute_cur = host.compute.as_ref().map_or(0, ComputeSide::submitted);
    let mut fences = [*direct_submitted, compute_cur];
    let placed = {
        let mut plan = PLAN.lock().unwrap_or_else(|e| e.into_inner());
        plan.get_or_insert_with(Plan::default).place_active(
            &ask,
            finished,
            runs_compute,
            need_handoff,
            post_direct_textures,
            &mut fences,
        )
    };
    *direct_submitted = fences[0];
    if let Some(compute) = host.compute.as_ref() {
        compute.set_submitted(fences[1]);
    }
    record_stats(stat_title, ask.holds, lists, placed.engine, placed.wait);
    placed
}

/// Keeps `PLAN`'s fence watermark aligned when a synchronous multi-group
/// submission signals additional groups on `engine`.
pub(crate) fn note_extra_fence(engine: Engine, value: u64) {
    let mut plan = PLAN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(plan) = plan.as_mut() {
        let q = engine as usize;
        plan.sent[q] = plan.sent[q].max(value);
    }
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let waits: f64 = s[WAITS..].iter().sum();
    if active() {
        tracing::info!(
            "two host queues, active per frame (VICTORY_ASYNC_QUEUE=1): submissions of the \
             title's direct queue {:.1}, of its compute queues {:.1} ({:.1} lists), of its copy queues {:.1}, ours or not known {:.1}; \
             of the compute queues' submissions, {:.1} read a texture in non-pixel read state alone, {:.1} had drawing state, \
             {:.1} touched depth twins, {:.1} moved a texture out of a drawing state on the direct queue first; {:.1} ran on the \
             host compute queue, {:.1} of them without a wait; waits between the queues {waits:.1}, {:.1} of them by the compute \
             queue: for copies in the card's memory {:.1}, steps on the card {:.1}, textures {:.1}, memory values a flight of the \
             other queue writes {:.1}, tile mappings {:.1}, a texture's state moved first {:.1}, ours {:.1}",
            s[0],
            s[1],
            s[LISTS],
            s[2],
            s[3],
            s[HELD],
            s[HELD + 1],
            s[HELD + 2],
            s[HELD + 3],
            s[PLACED],
            s[FREE],
            s[COMPUTE_WAITS],
            s[WAITS + Why::Card as usize],
            s[WAITS + Why::Steps as usize],
            s[WAITS + Why::Texture as usize],
            s[WAITS + Why::Value as usize],
            s[WAITS + Why::Tiles as usize],
            s[WAITS + Why::Handoff as usize],
            s[WAITS + Why::Ours as usize],
        );
        return;
    }
    tracing::info!(
        "two host queues, planned per frame (VICTORY_ASYNC_QUEUE; everything runs on the direct queue): submissions of the \
         title's direct queue {:.1}, of its compute queues {:.1} ({:.1} lists), of its copy queues {:.1}, ours or not known {:.1}; \
         of the compute queues' submissions, {:.1} read a texture in both read states (a compute list would name the first \
         alone), {:.1} begin or end a texture in a drawing state and {:.1} copy depth twins (both stay on the direct queue), \
         {:.1} name a texture in a drawing state now (moved on the direct queue first); {:.1} would go to a compute queue, \
         {:.1} of them without a wait; waits between the queues {waits:.1}, {:.1} of them by the compute queue: for copies in \
         the card's memory {:.1}, steps on the card {:.1}, textures {:.1}, memory values a flight of the other queue writes \
         {:.1}, tile mappings {:.1}, a texture's state moved first {:.1}, ours {:.1}",
        s[0],
        s[1],
        s[LISTS],
        s[2],
        s[3],
        s[HELD],
        s[HELD + 1],
        s[HELD + 2],
        s[HELD + 3],
        s[PLACED],
        s[FREE],
        s[COMPUTE_WAITS],
        s[WAITS + Why::Card as usize],
        s[WAITS + Why::Steps as usize],
        s[WAITS + Why::Texture as usize],
        s[WAITS + Why::Value as usize],
        s[WAITS + Why::Tiles as usize],
        s[WAITS + Why::Handoff as usize],
        s[WAITS + Why::Ours as usize],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(number: u64, title: Option<u32>) -> Ask<'static> {
        Ask {
            number,
            title,
            holds: 0,
            card: false,
            steps: false,
            tiles: false,
            textures: &[],
            after: &[],
        }
    }

    const DIRECT: Option<u32> = Some(0);
    const COMPUTE_QUEUE: Option<u32> = Some(COMPUTE);

    /// The title's direct and copy queues stay on the direct queue, its
    /// compute queues go to the compute queue; each queue counts its own
    /// values, and nothing waits where nothing is shared.
    #[test]
    fn queues_are_kept_apart_and_count_their_own_values() {
        let mut plan = Plan::default();
        let a = plan.place(&ask(1, DIRECT), 0);
        let b = plan.place(&ask(2, COMPUTE_QUEUE), 0);
        let c = plan.place(&ask(3, Some(3)), 0);
        let d = plan.place(&ask(4, COMPUTE_QUEUE), 0);
        assert_eq!((a.engine, a.value, a.wait), (Engine::Direct, 1, None));
        assert_eq!((b.engine, b.value, b.wait), (Engine::Compute, 1, None));
        assert_eq!((c.engine, c.value), (Engine::Direct, 2));
        assert_eq!((d.engine, d.value, d.wait), (Engine::Compute, 2, None));
    }

    /// A texture named on both queues: the second comes behind the first,
    /// on the other queue; on the same queue the order is the queue's.
    #[test]
    fn a_texture_shared_between_the_queues_is_waited_for() {
        let mut plan = Plan::default();
        let t = [0x1000usize];
        plan.place(&Ask { textures: &t, ..ask(1, DIRECT) }, 0);
        plan.place(&Ask { textures: &t, ..ask(2, DIRECT) }, 0);
        let c = plan.place(&Ask { textures: &t, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((2, Why::Texture)));
        let d = plan.place(&Ask { textures: &t, ..ask(4, DIRECT) }, 0);
        assert_eq!((d.engine, d.wait), (Engine::Direct, Some((1, Why::Texture))));
        let e = plan.place(&Ask { textures: &t, ..ask(5, DIRECT) }, 0);
        assert_eq!(e.wait, None, "named last on the same queue");
    }

    /// A wait for a value the queue waits behind already is left out, and so
    /// is one for a submission that has finished.
    #[test]
    fn waits_are_only_put_where_they_are_new() {
        let mut plan = Plan::default();
        let (t, u) = ([1usize], [2usize]);
        plan.place(&Ask { textures: &t, ..ask(1, DIRECT) }, 0);
        plan.place(&Ask { textures: &u, ..ask(2, DIRECT) }, 0);
        let c = plan.place(&Ask { textures: &u, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((2, Why::Texture)));
        // Texture 1 was last named by the direct queue's 1: behind it already.
        let d = plan.place(&Ask { textures: &t, ..ask(4, COMPUTE_QUEUE) }, 0);
        assert_eq!(d.wait, None);
        plan.place(&Ask { textures: &t, ..ask(5, DIRECT) }, 0);
        // Submission 5 has finished: nothing to wait for.
        let f = plan.place(&Ask { textures: &t, ..ask(6, COMPUTE_QUEUE) }, 5);
        assert_eq!(f.wait, None);
    }

    /// Copies in the card's memory chain the queues: a submission with them
    /// comes behind the other queue's last one with them, not behind the rest.
    #[test]
    fn copies_in_the_cards_memory_are_sent_in_one_order() {
        let mut plan = Plan::default();
        plan.place(&Ask { card: true, ..ask(1, DIRECT) }, 0);
        plan.place(&ask(2, DIRECT), 0);
        let c = plan.place(&Ask { card: true, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((1, Why::Card)));
        let d = plan.place(&ask(4, COMPUTE_QUEUE), 0);
        assert_eq!(d.wait, None);
        let e = plan.place(&Ask { card: true, ..ask(5, DIRECT) }, 0);
        assert_eq!(e.wait, Some((1, Why::Card)), "behind the compute queue's first, its only one with copies");
    }

    /// Steps on the card, tile mappings and submissions of ours come behind
    /// everything the other queue was given.
    #[test]
    fn steps_tiles_and_ours_wait_for_everything_before() {
        let mut plan = Plan::default();
        plan.place(&ask(1, COMPUTE_QUEUE), 0);
        plan.place(&ask(2, COMPUTE_QUEUE), 0);
        let s = plan.place(&Ask { steps: true, ..ask(3, DIRECT) }, 0);
        assert_eq!(s.wait, Some((2, Why::Steps)));
        plan.place(&ask(4, COMPUTE_QUEUE), 0);
        let o = plan.place(&ask(5, None), 0);
        assert_eq!((o.engine, o.wait), (Engine::Direct, Some((3, Why::Ours))));
        plan.place(&ask(6, DIRECT), 0);
        let t = plan.place(&Ask { tiles: true, ..ask(7, COMPUTE_QUEUE) }, 0);
        assert_eq!(t.wait, Some((3, Why::Tiles)));
    }

    /// A wait for a memory value passed because a flight will write it: behind
    /// that flight if it is on the other queue, nothing if it is on the same
    /// one or has finished.
    #[test]
    fn a_value_a_flight_writes_is_waited_for_on_the_other_queue() {
        let mut plan = Plan::default();
        plan.place(&ask(1, DIRECT), 0);
        plan.place(&ask(2, COMPUTE_QUEUE), 0);
        plan.place(&ask(3, DIRECT), 0);
        let a = plan.place(&Ask { after: &[1], ..ask(4, COMPUTE_QUEUE) }, 0);
        assert_eq!(a.wait, Some((1, Why::Value)));
        let b = plan.place(&Ask { after: &[2], ..ask(5, COMPUTE_QUEUE) }, 0);
        assert_eq!(b.wait, None, "the same queue");
        let c = plan.place(&Ask { after: &[4], ..ask(6, DIRECT) }, 4);
        assert_eq!(c.wait, None, "finished");
        let d = plan.place(&Ask { after: &[5], ..ask(7, DIRECT) }, 4);
        assert_eq!(d.wait, Some((3, Why::Value)));
    }

    /// Regression test for Blocker #3: if Flight #10 ran on `Compute` (`ValueWait` A)
    /// and Flight #11 ran on `Direct` (`ValueWait` B), and `Direct` passes both A
    /// and B, `AFTER` keeps `[10, 11]` instead of collapsing via `.max(by)` to `11`,
    /// so `Direct` still emits `Wait(compute.fence)` for Flight #10!
    #[test]
    fn multiple_passed_value_waits_across_engines_keep_all_flight_dependencies() {
        // 1. Verify `AFTER` + `mint_after_token` preserves `[10, 11]` (deduped)
        //    even across joined parts (`max` over consecutive `take_after` tokens).
        let mut after_map = Vec::new();
        let mut taken_ring = (0u64, VecDeque::new());
        let q = 0xDEAD_BEEFusize;
        push_after_flight(&mut after_map, q, 10);
        push_after_flight(&mut after_map, q, 10); // duplicate deduped
        let tok1 = mint_after_token(&mut after_map, &mut taken_ring, q);
        push_after_flight(&mut after_map, q, 11);
        let tok2 = mint_after_token(&mut after_map, &mut taken_ring, q);
        let chosen = tok1.max(tok2);
        let pos = taken_ring.1.iter().position(|(t, _, _)| *t == chosen).unwrap();
        let resolved = taken_ring.1.remove(pos).unwrap().2;
        assert_eq!(resolved, vec![10, 11]);

        // 2. Verify both `Plan::place` and `Plan::place_active` emit `Direct` wait
        //    on `Compute` Flight #10 when `after` holds `&[10, 11]`.
        let mut plan = Plan::default();
        let mut fences = [20u64, 5u64];
        let f10 = plan.place_active(&ask(10, COMPUTE_QUEUE), 0, true, false, &[], &mut fences);
        assert_eq!((f10.engine, f10.value), (Engine::Compute, 6));
        let f11 = plan.place_active(&ask(11, DIRECT), 0, false, false, &[], &mut fences);
        assert_eq!((f11.engine, f11.value), (Engine::Direct, 21));

        let d12 = plan.place_active(
            &Ask { after: &resolved, ..ask(12, DIRECT) },
            0,
            false,
            false,
            &[],
            &mut fences,
        );
        assert_eq!(d12.engine, Engine::Direct);
        assert_eq!(d12.wait, Some((6, Why::Value)), "Direct must still wait on Compute Flight #10");

        let mut plan_mode = Plan::default();
        let p10 = plan_mode.place(&ask(10, COMPUTE_QUEUE), 0);
        assert_eq!((p10.engine, p10.value), (Engine::Compute, 1));
        let p11 = plan_mode.place(&ask(11, DIRECT), 0);
        assert_eq!((p11.engine, p11.value), (Engine::Direct, 1));
        let p12 = plan_mode.place(&Ask { after: &[10, 11], ..ask(12, DIRECT) }, 0);
        assert_eq!(p12.wait, Some((1, Why::Value)));
    }

    /// A compute submission whose lists hold what a compute list cannot stays
    /// on the direct queue; one that names a texture in a drawing state has
    /// that state moved on the direct queue first, behind everything there.
    #[test]
    fn what_a_compute_list_cannot_hold_keeps_it_on_the_direct_queue() {
        let mut plan = Plan::default();
        plan.place(&ask(1, DIRECT), 0);
        for holds in [STATE, TWINS, STATE | READ] {
            let p = plan.place(&Ask { holds, ..ask(2, COMPUTE_QUEUE) }, 0);
            assert_eq!(p.engine, Engine::Direct);
        }
        let r = plan.place(&Ask { holds: READ, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!((r.engine, r.wait), (Engine::Compute, None));
        let n = plan.place(&Ask { holds: NOW, ..ask(4, COMPUTE_QUEUE) }, 0);
        // Direct: 1, then the three kept, then the handoff's own signal.
        assert_eq!((n.engine, n.wait), (Engine::Compute, Some((5, Why::Handoff))));
        let after = plan.place(&ask(5, DIRECT), 0);
        assert_eq!(after.value, 6);
    }

    /// The states a list begins and ends a texture with: the compute ones
    /// pass, the pixel shader's read alone is a read, anything else drawing.
    #[test]
    fn states_are_sorted_into_what_a_compute_list_may_name() {
        assert_eq!(holds_of(0x8, 0x40), 0);
        assert_eq!(holds_of(0x40 | 0x80, 0x8), READ);
        assert_eq!(holds_of(0x4, 0x40), STATE);
        assert_eq!(holds_of(0x20 | 0x40 | 0x80, 0x40), STATE);
        assert_eq!(holds_of(0x0, 0x800), 0);
    }

    /// `VICTORY_ASYNC_QUEUE` defaults to `Mode::Off`, preserves `plan`, and
    /// activates on `1`, `on`, `true`, and `compute`.
    #[test]
    fn mode_parsing_defaults_off_and_preserves_plan_and_active() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("OFF"), Some("false"), Some("2")] {
            assert_eq!(parse_mode(off), Mode::Off, "{off:?}");
        }
        for plan in [Some("plan"), Some(" PLAN ")] {
            assert_eq!(parse_mode(plan), Mode::Plan, "{plan:?}");
        }
        for active in [Some("1"), Some("on"), Some("ON"), Some("true"), Some("compute"), Some(" Compute ")] {
            assert_eq!(parse_mode(active), Mode::Active, "{active:?}");
        }
    }

    /// Resource states and enhanced-barrier sync masks recorded into a
    /// `COMPUTE` command list are sanitized to strictly compute-legal bits.
    #[test]
    fn compute_state_and_sync_sanitization_never_emit_graphics_bits() {
        assert_eq!(compute_state(0), 0);
        assert_eq!(compute_state(0x40 | 0x80), 0x40);
        assert_eq!(compute_state(0x20 | 0x40 | 0x80), 0x40);
        assert_eq!(compute_state(0x80), 0x40);
        assert_eq!(compute_state(0x20), 0x40);
        assert_eq!(compute_state(0x4), 0);
        assert_eq!(compute_state(0x10), 0);
        assert_eq!(compute_state(0x1000), 0);
        for raw in [0u32, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80, 0xC0, 0xE0, 0x400, 0x800, 0xAC3, 0x3FFF] {
            assert_eq!(compute_state(raw) & !COMPUTE_STATES, 0, "raw={raw:#x}");
        }
        assert_eq!(compute_sync(0), 0);
        assert_eq!(compute_sync(0x80), 0x80);
        assert_eq!(compute_sync(0x1000), 0x80);
        assert_eq!(compute_sync(0x10 | 0x40), 0x1);
        assert_eq!(compute_sync(0x10 | 0x80 | 0x200), 0x80 | 0x200);
    }

    /// Active placement keeps `Direct` and `Compute` fence counters strictly
    /// aligned with external `Direct` signals (`card_back`, multi-group sync),
    /// `Why::Handoff` pre-lists, and trailing planar depth-twin passes.
    #[test]
    fn active_fence_alignment_and_bidirectional_waits_stay_monotonic() {
        let mut plan = Plan::default();
        let mut fences = [0u64, 0u64];
        let tex = [0xAA00usize];
        let plane = [0xAA00usize, 0xBB00usize];

        // Direct submission #1 after an external `card_back` bumped direct fence to 4.
        fences[0] = 4;
        let d1 = plan.place_active(&Ask { textures: &tex, ..ask(1, DIRECT) }, 0, false, false, &[], &mut fences);
        assert_eq!((d1.engine, d1.value, d1.wait, fences), (Engine::Direct, 5, None, [5, 0]));

        // Compute submission #2 needing a drawing-state handoff (`NOW`) and a
        // trailing planar depth-twin pass on Direct:
        // - Direct signals handoff = 6
        // - Compute waits for Direct 6 (`Why::Handoff`), signals Compute = 1
        // - Direct waits for Compute 1, runs plane pass, signals Direct = 7
        let c2 = plan.place_active(
            &Ask { holds: NOW | TWINS, textures: &tex, ..ask(2, COMPUTE_QUEUE) },
            0,
            true,
            true,
            &plane,
            &mut fences,
        );
        assert_eq!(c2.engine, Engine::Compute);
        assert_eq!(c2.handoff_fence, Some(6));
        assert_eq!(c2.wait, Some((6, Why::Handoff)));
        assert_eq!(c2.value, 1);
        assert_eq!(c2.post_direct_fence, Some(7));
        assert_eq!(c2.flight_target(), (Engine::Direct, 7));
        assert_eq!(fences, [7, 1]);

        // Compute submission #3 touching the plane texture waits on Direct 7 (`Why::Texture`).
        let c3 = plan.place_active(
            &Ask { textures: &plane[1..], ..ask(3, COMPUTE_QUEUE) },
            0,
            true,
            false,
            &[],
            &mut fences,
        );
        assert_eq!((c3.engine, c3.value, c3.wait, fences), (Engine::Compute, 2, Some((7, Why::Texture)), [7, 2]));

        // Direct submission #4 touching `plane[1]` waits on Compute 2 (`Why::Texture`).
        let d4 = plan.place_active(
            &Ask { textures: &plane[1..], ..ask(4, DIRECT) },
            0,
            false,
            false,
            &[],
            &mut fences,
        );
        assert_eq!((d4.engine, d4.value, d4.wait, fences), (Engine::Direct, 8, Some((2, Why::Texture)), [8, 2]));
    }

    /// Flights and their command allocators retire strictly in submission order
    /// across `[Direct, Compute]` fences, and never retire on a lost device
    /// (`GetCompletedValue() == u64::MAX`).
    #[test]
    fn multi_engine_settle_and_allocator_retirement_invariants() {
        let line = [
            Some((Engine::Direct, 10)),
            None,
            Some((Engine::Compute, 3)),
            None,
            Some((Engine::Direct, 11)),
            None,
        ];
        // Direct reached 11, but Compute is still at 2: Flight #2 (Compute 3)
        // blocks Flight #3 (Direct 11) from retiring out of submission order.
        assert_eq!(landable_engines(&line, [11, 2]), 2);
        // Once Compute reaches 3, the whole prefix through Direct 11 retires.
        assert_eq!(landable_engines(&line, [11, 3]), 6);
        // Device removal (`u64::MAX` on either fence) never falsely retires an
        // in-flight allocator on that engine.
        assert_eq!(landable_engines(&line, [u64::MAX, 10]), 0);
        assert_eq!(landable_engines(&line, [15, u64::MAX]), 2);
    }
}
