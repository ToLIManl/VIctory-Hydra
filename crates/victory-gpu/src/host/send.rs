//! What goes up to copies in the card's memory goes up as it was when its
//! submission was prepared (`VICTORY_SEND_OWN`, on by default; `0`: as
//! before).
//!
//! The sends were copies out of the copies' CPU sides, which the card makes
//! when it comes to the submission. By then later submissions are prepared
//! (two frames of them with `VICTORY_RELAY`), and their refreshes have
//! written the same CPU sides: the earlier submission's shaders then read a
//! later one's bytes. For what the title's CPU writes that is as on the
//! console (it does not write what the card still reads). But the title's
//! own buffer copies are commands in its lists, and those are done by us
//! when a submission is prepared: "a value to a buffer, a draw that reads
//! it" in one submission and the same with another value in the next is
//! ordinary, and both draws read the second value.
//!
//! So each submission's bytes are taken out of the CPU sides into memory of
//! the submission's own when they are taken from the dirty lists, and the
//! card copies them from there. Runs of a few words, which a refresh that
//! sends only what changed makes many of, go as pairs of offset and value,
//! stored by one dispatch per copy; the others as a copy each.

use super::*;
use crate::shadow::Shadow;

pub(crate) fn own() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_OWN").is_none_or(|v| v != "0"))
}

/// Runs up to this many bytes go as pairs.
const SHORT: usize = 256;

/// Whether a run of `len` bytes at offset `at` of a copy goes as pairs.
fn short(at: usize, len: usize) -> bool {
    len <= SHORT && at.is_multiple_of(4) && len.is_multiple_of(4)
}

/// Whether a run of `len` bytes at offset `at` of a copy in the card's memory
/// is no copy command of its own, but pairs of one dispatch.
pub(crate) fn goes_as_words(at: usize, len: usize) -> bool {
    own() && short(at, len)
}

/// Whether the title's bytes that go in under flights' writes
/// (`Shadow::merge_under_writes`) go in by whole words
/// (`VICTORY_UNDER_WORDS=0`: by the bytes that changed, as before).
///
/// By bytes nearly every run (a float's three low bytes) was a copy command
/// of its own, and a submission with more than 4,096 of them stood until the
/// flights had landed: 4 to 14 ms of a steady frame (session play-1125-0203:
/// "more changed runs than a submission sends up"), for some 20 KB. Whole
/// words are pairs of one dispatch, and are not counted.
///
/// A word is taken to be the title's or the shaders', not shared: where the
/// title changed a byte of a word of which a flight's shader writes another
/// byte, that byte is as it was before the flight. The landing rests on the
/// same ([`crate::shadow::exact_back`]).
pub(crate) fn words_under() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| own() && std::env::var_os("VICTORY_UNDER_WORDS").is_none_or(|v| v != "0"))
}

const SCATTER: &str = r#"
#define RS "RootConstants(num32BitConstants=2, b0), SRV(t0), UAV(u0)"
cbuffer Part : register(b0) { uint at; uint count; };
ByteAddressBuffer pairs : register(t0);
RWByteAddressBuffer card : register(u0);
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x >= count) return;
    uint2 p = pairs.Load2(at + id.x * 8u);
    card.Store(p.x, p.y);
}
"#;

struct Pass {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

/// Whether the submitting thread leaves the pass to a thread of its own
/// (`VICTORY_SEND_PASS_AWAY=1`, or `VICTORY_SEND_PASS_ASIDE=1`, which asks
/// for the same; off by default): until it is made, the changed words go up
/// as copies, as with `VICTORY_SEND_OWN=0`.
///
/// Made by the submitting thread at its first use, the create can wait in
/// the driver for its shader cache while pipeline workers compile, longer
/// than 30 s in a run with an empty cache. The title's present waits on
/// the submitting thread (`Lane::wait_presents`), so its watchdog ends the
/// run.
fn away() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        ["VICTORY_SEND_PASS_AWAY", "VICTORY_SEND_PASS_ASIDE"].iter().any(|name| std::env::var_os(name).is_some_and(|v| v == "1"))
    })
}

fn pass(host: &Host) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    if !away() {
        return PASS.get_or_init(|| make_pass(&host.device)).as_ref();
    }
    if let Some(made) = PASS.get() {
        return made.as_ref();
    }
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !ASKED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        let device = host.device.clone();
        let began = std::time::Instant::now();
        let spawned = std::thread::Builder::new()
            .name("victory-send-pass".into())
            .spawn(move || {
                PASS.get_or_init(|| make_pass(&device));
                tracing::info!(
                    ms = began.elapsed().as_millis() as u64,
                    "the pass for changed words is made (VICTORY_SEND_PASS_AWAY)"
                );
            });
        if spawned.is_err() {
            return PASS.get_or_init(|| make_pass(&host.device)).as_ref();
        }
    }
    None
}

fn make_pass(device: &ID3D12Device) -> Option<Pass> {
    let code = compile(
        SCATTER,
        windows::core::s!("main"),
        windows::core::s!("cs_5_1"),
    )
    .ok()?;
    // SAFETY: the code lives through the calls; the root signature is
    // inside it.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).ok()?;
        let pso: ID3D12PipelineState = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
            .ok()?;
        name(&pso, || "victory: changed words sent to the card".into());
        Some(Pass { root, pso })
    }
}

/// Memory a submission's sends come from, mapped.
pub(super) struct Memory {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
}

// SAFETY: a D3D12 object (free-threaded) and its mapping, with one owner.
unsafe impl Send for Memory {}

/// What submissions that have run gave back.
static SPARE: Mutex<Vec<Memory>> = Mutex::new(Vec::new());

/// At most this much is kept (of the card's memory, with [`on_card`]); a
/// fraction of it on a small host: these sit in L0, and with under 24 GiB of
/// RAM the L0 caches of ours add up past the 8 GiB Windows gives the card
/// (issue #1520).
fn kept() -> u64 {
    match (on_card(), crate::residency::small_host_ram()) {
        (true, true) => 64 << 20,
        (true, false) => 128 << 20,
        (false, true) => 64 << 20,
        (false, false) => 192 << 20,
    }
}

/// Under host memory pressure the spares go down to a hot floor, all gone
/// when commit is critical (as the copy sources' spares are, `spare_trim_to`
/// in `host.rs`). The sweep calls this with the others.
pub(super) fn trim() {
    let floor = if crate::residency::critical_commit() { 0 } else { 16 << 20 };
    if crate::host::sweeper::b2_stall_fix() {
        let mut freed = Vec::new();
        {
            let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
            while spare.iter().map(|m| m.size).sum::<u64>() > floor && !spare.is_empty() {
                freed.push(spare.remove(0));
            }
        }
        if !freed.is_empty() {
            crate::host::release::dispatch_one(freed);
        }
        return;
    }
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    while spare.iter().map(|m| m.size).sum::<u64>() > floor && !spare.is_empty() {
        spare.remove(0);
    }
}

/// Whether the memory lies in the card's memory, written by the CPU through
/// the bus (`VICTORY_SEND_BAR=1`): the copies on the card's drawing queue, which
/// nothing overlaps, then cross no bus. In a captured frame they took 5.4 ms of
/// the card's 30 (342 copies), and take 0.4 this way; but filling it takes the
/// submitting thread 8-9 ms a frame instead of 3 (73-93 MB, run card-3 against
/// card-1), so it is a loss while the card waits for that thread: off by
/// default.
fn on_card() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // Unset: on when the shared budget is small.
    *ON.get_or_init(|| match std::env::var_os("VICTORY_SEND_BAR") {
        Some(v) => v == "1",
        None => crate::residency::shared_is_small(),
    })
}

/// Whether submission send buffers use CPU write-back (`L0`) memory instead of
/// write-combined upload memory (`VICTORY_SEND_WB=1`; off by default). Large
/// send buffers (16–64 MiB) can evict hotter CPU working sets from L3 when
/// write-back cached, so write-combined upload memory remains the default.
fn writeback() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SEND_WB").is_some_and(|v| v == "1"))
}

const LEAST: u64 = 8 << 20;
const DOUBLE_UP_TO: u64 = 128 << 20;
const STEP: u64 = 32 << 20;
const BIG: u64 = 256 << 20;

/// By doubles up to 128 MiB so steady submissions reuse spares; in 32 MiB steps
/// up to 256 MiB; and in 64 KiB steps above 256 MiB (not kept in [`SPARE`]).
fn made_for(size: u64) -> u64 {
    let size = size.max(LEAST);
    if size <= DOUBLE_UP_TO {
        size.next_power_of_two()
    } else if size <= BIG {
        size.next_multiple_of(STEP)
    } else {
        size.next_multiple_of(64 << 10)
    }
}

/// The most send memory one buffer of a submission's sends is made at
/// (`VICTORY_SEND_MOST_MB`, in MiB, at least 8; unset or `0`: disabled /
/// unchanged), as the bytes a piece may plan ([`budget`]).
fn most() -> Option<u64> {
    static MOST: OnceLock<Option<u64>> = OnceLock::new();
    *MOST.get_or_init(|| {
        let most = most_from(std::env::var("VICTORY_SEND_MOST_MB").ok().as_deref());
        if let Some(budget) = most {
            tracing::info!(
                budget_mib = budget >> 20,
                made_mib = made_for(budget) >> 20,
                "a submission's sends go in pieces through one buffer of at most this (VICTORY_SEND_MOST_MB)"
            );
        }
        most
    })
}

/// [`most`] from the switch's value: the MiB count (at least [`LEAST`]'s),
/// as a [`budget`]; `None` when unset, `0`, or unreadable.
fn most_from(value: Option<&str>) -> Option<u64> {
    let mib: u64 = value?.trim().parse().ok()?;
    if mib == 0 {
        return None;
    }
    Some(budget(mib.saturating_mul(1 << 20).max(LEAST)))
}

/// The bytes a piece may plan so that [`made_for`] allocates at most `most`
/// bytes: a power of two below [`DOUBLE_UP_TO`], whole [`STEP`]s up to [`BIG`],
/// and whole 64 KiB multiples past [`BIG`]. `most` is clamped to at least [`LEAST`].
fn budget(most: u64) -> u64 {
    let most = most.max(LEAST);
    if most < DOUBLE_UP_TO {
        1 << most.ilog2()
    } else if most <= BIG {
        most / STEP * STEP
    } else {
        most / (64 << 10) * (64 << 10)
    }
}

/// Whether a submission's sends may go in pieces ([`most`]), ensuring [`Ahead`]
/// is initialized first.
fn may_cut(host: &Host) -> bool {
    !upcheck::on()
        && !split2::check()
        && !(relay() && relay_copy() && host.relay_copying().is_none())
        && ahead_ready(host)
}

/// A long run is split at a piece boundary only if both halves remain at least
/// [`CUT_LEAST`] bytes so neither half turns into scatter crumbs; otherwise the
/// run starts the next piece.
const CUT_LEAST: usize = 64 << 10;

/// One piece of a submission's sends ([`cut`]): for each copy in dirty-list
/// order, the slice of ranges sent in this piece.
#[derive(Debug, Default, PartialEq)]
struct Piece {
    ranges: Vec<(usize, usize)>,
    /// Copy `i`'s ranges end at `ends[i]` in `ranges` (and start at `ends[i - 1]`).
    ends: Vec<usize>,
    /// Send memory planned by [`plan_dirty_ranges`] for this piece.
    used: u64,
}

impl Piece {
    fn of(&self, i: usize) -> &[(usize, usize)] {
        let start = if i == 0 { 0 } else { self.ends[i - 1] };
        &self.ranges[start..self.ends[i]]
    }

    fn copies(&self) -> impl ExactSizeIterator<Item = &[(usize, usize)]> {
        (0..self.ends.len()).map(|i| self.of(i))
    }

    fn reach(&mut self, i: usize) {
        if self.ends.len() < i {
            self.ends.resize(i, self.ranges.len());
        }
    }

    fn close(mut self, copies: usize, used: u64) -> Self {
        self.reach(copies);
        self.used = used;
        self
    }
}

/// Cuts each copy's ordered dirty ranges into pieces whose plans use at most
/// `budget` bytes of send memory each. Short word runs (scatter pairs) stay
/// whole; every dirty byte appears in exactly one piece in order.
fn cut<'a>(dirty: impl ExactSizeIterator<Item = &'a [(usize, usize)]>, budget: u64) -> Vec<Piece> {
    let copies = dirty.len();
    let mut pieces = Vec::new();
    let mut piece = Piece::default();
    let (mut done, mut runs, mut words) = (0u64, 0u64, 0u64);
    let pairs = |words: u64| (words * 8).next_multiple_of(16);
    for (i, ranges) in dirty.enumerate() {
        for &(a, b) in ranges {
            let mut a = a;
            while a < b {
                let len = b - a;
                let used = done + runs + pairs(words);
                let empty = piece.ranges.is_empty();
                let take = if short(a, len) {
                    let w = (len / 4) as u64;
                    (done + runs + pairs(words + w) <= budget || empty).then(|| {
                        words += w;
                        len
                    })
                } else {
                    let need = (len as u64).next_multiple_of(16);
                    let room = budget.saturating_sub(used);
                    if need <= room {
                        runs += need;
                        Some(len)
                    } else if (room as usize >= CUT_LEAST && len - room as usize >= CUT_LEAST) || empty {
                        let part = (room as usize).min(len);
                        runs += (part as u64).next_multiple_of(16);
                        Some(part)
                    } else {
                        None
                    }
                };
                match take {
                    Some(n) => {
                        piece.reach(i);
                        piece.ranges.push((a, a + n));
                        a += n;
                    }
                    None => {
                        pieces.push(std::mem::take(&mut piece).close(copies, used));
                        (done, runs, words) = (0, 0, 0);
                    }
                }
            }
        }
        done += runs + pairs(words);
        (runs, words) = (0, 0);
    }
    if !piece.ranges.is_empty() || pieces.is_empty() {
        pieces.push(piece.close(copies, done));
    }
    pieces
}

/// Telemetry since the last frame-rate line for submissions cut into pieces
/// (`[submissions, pieces, bytes_planned, waited_us, largest_buffer_bytes]`).
pub(super) static PIECES: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Command list and fence used to send non-final pieces ahead on the direct queue.
struct Ahead {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence: ID3D12Fence,
    value: u64,
}

// SAFETY: free-threaded D3D12 objects accessed exclusively under [`AHEAD`]'s mutex.
unsafe impl Send for Ahead {}

static AHEAD: Mutex<Option<Option<Ahead>>> = Mutex::new(None);

fn ahead_ready(host: &Host) -> bool {
    let mut ahead = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
    ahead
        .get_or_insert_with(|| {
            // SAFETY: plain D3D12 object creation on our live device.
            let made = unsafe {
                (|| -> windows::core::Result<Ahead> {
                    let allocator: ID3D12CommandAllocator =
                        host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                    let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(
                        0,
                        D3D12_COMMAND_LIST_TYPE_DIRECT,
                        &allocator,
                        None,
                    )?;
                    list.Close()?;
                    let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
                    Ok(Ahead {
                        allocator,
                        list,
                        fence,
                        value: 0,
                    })
                })()
            };
            match made {
                Ok(ahead) => {
                    name(&ahead.list, || {
                        "victory: pieces of a submission's sends (VICTORY_SEND_MOST_MB)".into()
                    });
                    Some(ahead)
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "no list for pieces of a submission's sends: they stay whole (VICTORY_SEND_MOST_MB)"
                    );
                    None
                }
            }
        })
        .is_some()
}

fn memory(host: &Host, size: u64) -> Option<Memory> {
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let fit = spare.iter().enumerate().filter(|(_, m)| m.size >= size).min_by_key(|(_, m)| m.size).map(|(i, _)| i);
        if let Some(i) = fit {
            return Some(spare.swap_remove(i));
        }
    }
    let size = made_for(size);
    let mapped = if on_card() { host.mapped_card_buffer(size, false) } else { None };
    let (buffer, data) = match mapped {
        Some(made) => made,
        None => {
            let (b, d, _) = host.upload_buffer_maybe_wb(size, writeback())?;
            (b, d)
        }
    };
    name(&buffer, || "bytes a submission sends up".into());
    Some(Memory {
        buffer,
        data: data as usize,
        size,
    })
}

/// The submission has run.
pub(super) fn give_back(memory: Memory) {
    let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
    spare.push(memory);
    spare.sort_by_key(|m| std::cmp::Reverse(m.size));
    while spare.iter().map(|m| m.size).sum::<u64>() > kept() {
        spare.remove(0);
    }
}

/// Since the last frame-rate line: bytes copied, runs copied, words stored,
/// microseconds of taking them out of the CPU sides.
pub(super) static STATS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// One copy's sends: ranges copied (offset in the copy, in the memory,
/// bytes), and its pairs (where in the memory, how many).
struct Copy {
    runs: Vec<(usize, u64, usize)>,
    pairs: (u64, u32),
}

/// Where a submission's bytes are taken to.
pub(super) struct Own {
    memory: Memory,
    copies: Vec<Copy>,
    used: u64,
    /// The long runs, still being copied on the kept threads
    /// ([`beside`]); [`Own::copied`] waits for them.
    copying: std::sync::Mutex<Option<crate::shadow::Beside>>,
}

/// Whether a submission's long runs are copied into its memory on the kept
/// threads while the submitting thread records the list that sends them,
/// and waited for before that list is handed to the card or the memory is
/// read (`VICTORY_SEND_BESIDE=1`; off by default: copied before the list is
/// recorded).
fn beside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SEND_BESIDE") && !super::split2::check())
}

pub(super) fn beside_on() -> bool {
    beside()
}

/// Runs whose pairs are one piece of work.
const RUNS_AT_A_TIME: usize = 4096;

/// Target byte size per parallel copy task into upload memory.
const COPY_TASK_BYTES: usize = 128 << 10;
/// Minimum total long-run copy bytes to parallelize when there is no scatter work.
const PARALLEL_COPY_MIN_BYTES: u64 = 256 << 10;
/// Minimum number of long runs to parallelize even when each is small.
const PARALLEL_COPY_MIN_RUNS: usize = 64;
/// Minimum bytes for the many-small-runs path to create at least two tasks.
const PARALLEL_COPY_SMALL_BYTES: u64 = COPY_TASK_BYTES as u64 + 1;

fn parallel_copy_work(beside: bool, moves: usize, total_run_bytes: u64, scatter: bool) -> bool {
    !beside
        && moves > 0
        && (scatter
            || total_run_bytes >= PARALLEL_COPY_MIN_BYTES
            || (moves >= PARALLEL_COPY_MIN_RUNS && total_run_bytes >= PARALLEL_COPY_SMALL_BYTES))
}

/// Slices large copy runs into [`COPY_TASK_BYTES`] pieces and packs smaller runs
/// into contiguous task ranges `(piece_start, piece_end)` of ~[`COPY_TASK_BYTES`]
/// so parallel workers fill upload memory concurrently without fine-grained
/// claiming overhead.
fn pack_copy_tasks(moves: &[(usize, usize, usize)]) -> (Vec<(usize, usize, usize)>, Vec<(usize, usize)>) {
    let mut pieces = Vec::with_capacity(moves.len());
    let mut tasks = Vec::new();
    let mut task_start = 0usize;
    let mut task_bytes = 0usize;
    for &(mut from, mut to, mut len) in moves {
        while len > COPY_TASK_BYTES {
            if task_bytes > 0 {
                tasks.push((task_start, pieces.len()));
                task_start = pieces.len();
                task_bytes = 0;
            }
            pieces.push((from, to, COPY_TASK_BYTES));
            tasks.push((task_start, pieces.len()));
            task_start = pieces.len();
            from += COPY_TASK_BYTES;
            to += COPY_TASK_BYTES;
            len -= COPY_TASK_BYTES;
        }
        if len > 0 {
            if task_bytes > 0 && task_bytes + len > COPY_TASK_BYTES {
                tasks.push((task_start, pieces.len()));
                task_start = pieces.len();
                task_bytes = 0;
            }
            pieces.push((from, to, len));
            task_bytes += len;
        }
    }
    if task_start < pieces.len() {
        tasks.push((task_start, pieces.len()));
    }
    (pieces, tasks)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlanSummary {
    used: u64,
    total_run_bytes: u64,
    total_moves: usize,
    total_pair_words: u64,
}

fn plan_dirty_ranges<'a>(
    dirty_ranges: impl ExactSizeIterator<Item = &'a [(usize, usize)]>,
    copies: &mut Vec<Copy>,
    chunk_plans: &mut Vec<(usize, usize, usize, u64)>,
) -> PlanSummary {
    copies.clear();
    chunk_plans.clear();
    copies.reserve(dirty_ranges.len());
    let mut at = 0u64;
    let mut total_run_bytes = 0u64;
    let mut total_moves = 0usize;
    let mut total_pair_words = 0u64;
    for (dirty_idx, ranges) in dirty_ranges.enumerate() {
        let mut runs = Vec::new();
        let mut words = 0usize;
        let mut chunk_start = 0usize;
        let mut chunk_words = 0usize;
        let mut chunk_rel_words = 0usize;
        for (idx, &(a, b)) in ranges.iter().enumerate() {
            let len = b - a;
            if short(a, len) {
                let w = len / 4;
                words += w;
                chunk_words += w;
            } else {
                runs.push((a, at, len));
                at += (len as u64).next_multiple_of(16);
                total_run_bytes += len as u64;
            }
            if idx + 1 - chunk_start == RUNS_AT_A_TIME || idx + 1 == ranges.len() {
                if chunk_words > 0 {
                    chunk_plans.push((dirty_idx, chunk_start, idx + 1, (chunk_rel_words * 8) as u64));
                    chunk_rel_words += chunk_words;
                    chunk_words = 0;
                }
                chunk_start = idx + 1;
            }
        }
        total_moves += runs.len();
        total_pair_words += words as u64;
        copies.push(Copy { runs, pairs: (at, words as u32) });
        at += (words as u64 * 8).next_multiple_of(16);
    }
    PlanSummary {
        used: at,
        total_run_bytes,
        total_moves,
        total_pair_words,
    }
}

/// Fills upload memory at `into` according to `copies` and `chunk_plans`.
///
/// # Safety
/// `into` has at least `summary.used` writable bytes, and `src_ptr(i)` points to
/// the mapped CPU side covering every range returned by `ranges_of(i)`.
unsafe fn fill<'r>(
    copies: &[Copy],
    summary: PlanSummary,
    chunk_plans: &[(usize, usize, usize, u64)],
    ranges_of: &(dyn Fn(usize) -> &'r [(usize, usize)] + Sync),
    src_ptr: &(dyn Fn(usize) -> usize + Sync),
    into: usize,
    beside: bool,
) -> Option<crate::shadow::Beside> {
    let mut moves: Vec<(usize, usize, usize)> = Vec::with_capacity(summary.total_moves);
    for (i, copy) in copies.iter().enumerate() {
        if !copy.runs.is_empty() {
            let from = src_ptr(i);
            moves.extend(copy.runs.iter().map(|&(a, to, n)| (from + a, into + to as usize, n)));
        }
    }
    let work: Vec<(usize, &'r [(usize, usize)], usize)> = chunk_plans
        .iter()
        .map(|&(dirty_idx, start, end, rel_bytes)| {
            let from = src_ptr(dirty_idx);
            let ranges = ranges_of(dirty_idx);
            let to = into + copies[dirty_idx].pairs.0 as usize + rel_bytes as usize;
            (from, &ranges[start..end], to)
        })
        .collect();
    let run_scatter = |i: usize| {
        let (from, ranges, to) = work[i];
        let mut to = to as *mut [u32; 2];
        for &(a, b) in ranges.iter().filter(|&&(a, b)| short(a, b - a)) {
            for offset in (a..b).step_by(4) {
                // SAFETY: inside the copy's CPU-side mapping and inside `into`'s pair slot.
                unsafe {
                    let word = ((from + offset) as *const u32).read_unaligned();
                    to.write([offset as u32, word]);
                    to = to.add(1);
                }
            }
        }
    };
    STATS[0].fetch_add(summary.total_run_bytes, Ordering::Relaxed);
    STATS[1].fetch_add(moves.len() as u64, Ordering::Relaxed);
    let parallelize_copies = parallel_copy_work(beside, moves.len(), summary.total_run_bytes, !work.is_empty());
    let mut copying = None;
    if parallelize_copies {
        let (copy_pieces, copy_tasks) = pack_copy_tasks(&moves);
        let n_scatter = work.len();
        let total_tasks = n_scatter + copy_tasks.len();
        let one = |i: usize| {
            if i < n_scatter {
                run_scatter(i);
            } else {
                let (lo, hi) = copy_tasks[i - n_scatter];
                for &(from, to, len) in &copy_pieces[lo..hi] {
                    // SAFETY: disjoint non-overlapping destination slices in `into` and mapped CPU-side sources.
                    unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, len) };
                }
            }
        };
        if total_tasks > 1 {
            crate::land::each_under(total_tasks, &one);
        } else if total_tasks == 1 {
            one(0);
        }
    } else {
        if !work.is_empty() {
            if work.len() > 1 {
                crate::land::each_under(work.len(), &run_scatter);
            } else {
                run_scatter(0);
            }
        }
        if beside {
            copying = Some(crate::shadow::copy_beside(moves));
        } else {
            for &(from, to, len) in &moves {
                // SAFETY: inside the CPU-side mapping and `into`.
                unsafe { std::ptr::copy_nonoverlapping(from as *const u8, to as *mut u8, len) };
            }
        }
    }
    STATS[2].fetch_add(summary.total_pair_words, Ordering::Relaxed);
    copying
}

/// Takes what `dirty` sends up out of the CPU sides.
pub(super) fn take(host: &Host, dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)]) -> Option<Own> {
    let began = std::time::Instant::now();
    pass(host)?;
    let mut copies = Vec::with_capacity(dirty.len());
    let mut chunk_plans: Vec<(usize, usize, usize, u64)> = Vec::new();
    let summary = plan_dirty_ranges(
        dirty.iter().map(|(_, ranges)| ranges.as_slice()),
        &mut copies,
        &mut chunk_plans,
    );
    if summary.used == 0 {
        return None;
    }
    let pieces = match most() {
        Some(budget) if summary.used > budget && may_cut(host) => {
            cut(dirty.iter().map(|(_, ranges)| ranges.as_slice()), budget)
        }
        _ => Vec::new(),
    };
    if pieces.len() > 1 {
        let size = pieces.iter().map(|p| p.used).max().unwrap_or(summary.used);
        let memory = memory(host, size)?;
        let mut own = Own {
            memory,
            copies,
            used: 0,
            copying: std::sync::Mutex::new(None),
        };
        let waited = own.in_pieces(host, dirty, &pieces, &mut chunk_plans);
        STATS[3].fetch_add(
            began.elapsed().saturating_sub(waited).as_micros() as u64,
            Ordering::Relaxed,
        );
        return Some(own);
    }
    let memory = memory(host, summary.used)?;
    // SAFETY: `memory.data` has room for `summary.used` bytes; `dirty` ranges lie inside `card_data()`.
    let copying = unsafe {
        fill(
            &copies,
            summary,
            &chunk_plans,
            &|i| dirty[i].1.as_slice(),
            &|i| dirty[i].0.card_data() as usize,
            memory.data,
            beside(),
        )
    };
    STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    Some(Own {
        memory,
        copies,
        used: summary.used,
        copying: std::sync::Mutex::new(copying),
    })
}

impl Own {
    /// Sends `pieces[..len - 1]` sequentially through `self.memory` on [`Ahead`]'s
    /// command list, waiting on `ahead.fence` after each, and leaves the final
    /// piece in `self` for `Host::card_record`.
    fn in_pieces(
        &mut self,
        host: &Host,
        dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)],
        pieces: &[Piece],
        chunk_plans: &mut Vec<(usize, usize, usize, u64)>,
    ) -> std::time::Duration {
        wait_sent();
        let mut guard = AHEAD.lock().unwrap_or_else(|e| e.into_inner());
        let Some(Some(ahead)) = guard.as_mut() else {
            fail(format_args!(
                "a submission's sends in pieces with no list to send them (VICTORY_SEND_MOST_MB)"
            ));
        };
        let mut waited = std::time::Duration::ZERO;
        for (n, piece) in pieces.iter().enumerate() {
            let summary = plan_dirty_ranges(piece.copies(), &mut self.copies, chunk_plans);
            // SAFETY: `self.memory` was allocated for the largest piece (`>= summary.used`),
            // and `piece`'s ranges are sub-ranges of `dirty` inside each shadow's `card_data()`.
            let left = unsafe {
                fill(
                    &self.copies,
                    summary,
                    chunk_plans,
                    &|i| piece.of(i),
                    &|i| dirty[i].0.card_data() as usize,
                    self.memory.data,
                    false,
                )
            };
            if let Some(left) = left {
                left.join();
            }
            self.used = summary.used;
            if n + 1 == pieces.len() {
                break;
            }
            // SAFETY: `ahead.list`'s prior run completed via `ahead.fence`; `self.memory`
            // holds this piece's data until the fence wait completes below.
            let sent = unsafe {
                (|| -> windows::core::Result<()> {
                    ahead.allocator.Reset()?;
                    ahead.list.Reset(&ahead.allocator, None)?;
                    self.record(host, &ahead.list, dirty, |_| false, None, |_| false);
                    ahead.list.Close()?;
                    before_send(&host.queue);
                    host.queue.ExecuteCommandLists(&[Some(ahead.list.cast()?)]);
                    ahead.value += 1;
                    host.queue.Signal(&ahead.fence, ahead.value)?;
                    let waiting = std::time::Instant::now();
                    ahead.fence.SetEventOnCompletion(ahead.value, HANDLE::default())?;
                    waited += waiting.elapsed();
                    Ok(())
                })()
            };
            if let Err(e) = sent {
                fail(format_args!(
                    "a piece of a submission's sends could not go to the card ({e}) (VICTORY_SEND_MOST_MB)"
                ));
            }
        }
        PIECES[0].fetch_add(1, Ordering::Relaxed);
        PIECES[1].fetch_add(pieces.len() as u64, Ordering::Relaxed);
        PIECES[2].fetch_add(pieces.iter().map(|p| p.used).sum(), Ordering::Relaxed);
        PIECES[3].fetch_add(waited.as_micros() as u64, Ordering::Relaxed);
        PIECES[4].fetch_max(self.memory.size, Ordering::Relaxed);
        waited
    }

    /// Used extent, including the packed scatter pairs, for the copy queue
    /// (the long runs copied first, [`Own::copied`]).
    pub(super) fn source(&self) -> (&ID3D12Resource, u64) {
        self.copied();
        (&self.memory.buffer, self.used)
    }

    /// Waits for the long runs still being copied into the memory; its time
    /// is counted with taking them.
    pub(super) fn copied(&self) {
        let copying = self.copying.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(copying) = copying {
            let began = std::time::Instant::now();
            copying.join();
            STATS[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
    }

    /// Records the sends into `list`; the copies that `looked` says are in
    /// `COPY_DEST`, the others in the common state. Those with a "before" are
    /// left readable by compute shaders.
    ///
    /// # Safety
    /// An open list of ours, whose compute state is set anew behind this.
    pub(super) unsafe fn record(
        &self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)],
        looked: impl Fn(&Shadow) -> bool,
        from: Option<&ID3D12Resource>,
        hashed: impl Fn(&Shadow) -> bool,
    ) {
        let source = from.unwrap_or(&self.memory.buffer);
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let (mut first, mut last) = (Vec::new(), Vec::new());
        for ((shadow, _), copy) in dirty.iter().zip(&self.copies) {
            for &(a, from, n) in &copy.runs {
                // SAFETY: the caller's; live buffers, ranges inside them.
                unsafe { list.CopyBufferRegion(&shadow.buffer, a as u64, source, from, n as u64) };
            }
            let mut state = (looked(shadow) || !copy.runs.is_empty()).then_some(dest);
            if copy.pairs.1 > 0 {
                if let Some(was) = state {
                    first.push(transition(&shadow.buffer, was, write));
                }
                state = Some(write);
            }
            let hashed = hashed(shadow);
            if let Some(was) = state
                && hashed
                && (!copy.runs.is_empty() || copy.pairs.1 > 0)
            {
                last.push(transition(&shadow.buffer, was, read));
            }
        }
        // SAFETY: the caller's; live objects.
        unsafe {
            if !first.is_empty() {
                crate::barstat::rb(list, &first);
            }
            if let Some(pass) = pass(host)
                && self.copies.iter().any(|c| c.pairs.1 > 0)
            {
                list.SetComputeRootSignature(&pass.root);
                list.SetPipelineState(&pass.pso);
                list.SetComputeRootShaderResourceView(1, source.GetGPUVirtualAddress());
                for ((shadow, _), copy) in dirty.iter().zip(&self.copies).filter(|(_, c)| c.pairs.1 > 0) {
                    list.SetComputeRootUnorderedAccessView(2, shadow.buffer_gpu());
                    const MOST: u32 = 64 * D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
                    let (at, words) = copy.pairs;
                    let mut done = 0;
                    while done < words {
                        let n = (words - done).min(MOST);
                        let constants = [at as u32 + done * 8, n];
                        list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
                        list.Dispatch(n.div_ceil(64), 1, 1);
                        done += n;
                    }
                }
            }
            if !last.is_empty() {
                crate::barstat::rb(list, &last);
            }
        }
    }

    /// The memory, to be kept until the submission has run.
    pub(super) fn memory(self) -> Memory {
        self.copied();
        self.memory
    }

    /// `VICTORY_SPLIT_CHECK=1` ([`super::split2::check`]): the bytes this
    /// submission sends, as they are now (when it is prepared), to be
    /// compared with what the card is given ([`Own::changed_since`]). Up to
    /// 64 MiB; a bigger send is not checked.
    pub(super) fn seal(&self) -> Option<Vec<u8>> {
        self.copied();
        let used = usize::try_from(self.used).ok().filter(|&n| n <= 64 << 20)?;
        // SAFETY: the memory's mapping, `used` bytes of it written by the take.
        Some(unsafe { std::slice::from_raw_parts(self.memory.data as *const u8, used) }.to_vec())
    }

    /// Of [`Own::seal`]'s bytes: the first that is no longer as it was, as
    /// the copy of `dirty` it goes to (its index) and the offset in that copy
    /// (for a pair: the word it stores); and how many bytes differ.
    pub(super) fn changed_since(
        &self,
        sealed: &[u8],
        dirty: &[(std::sync::Arc<Shadow>, crate::shadow::DirtyRanges)],
    ) -> Option<(Option<(usize, usize)>, usize)> {
        // SAFETY: as in `seal`; the memory is the submission's until it has run.
        let now = unsafe { std::slice::from_raw_parts(self.memory.data as *const u8, sealed.len()) };
        let differ = super::split2::differing(sealed, now)?;
        let first = differ.0 as u64;
        let mut at = None;
        for (i, copy) in self.copies.iter().enumerate().take(dirty.len()) {
            if let Some(&(a, from, _)) = copy.runs.iter().find(|&&(_, from, n)| (from..from + n as u64).contains(&first)) {
                at = Some((i, a + (first - from) as usize));
                break;
            }
            let (p, words) = copy.pairs;
            if (p..p + u64::from(words) * 8).contains(&first) {
                let pair = ((first - p) / 8 * 8 + p) as usize;
                let word = sealed.get(pair..pair + 4).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                at = Some((i, word as usize));
                break;
            }
        }
        Some((at, differ.1))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        COPY_TASK_BYTES, PARALLEL_COPY_MIN_BYTES, PARALLEL_COPY_MIN_RUNS, PARALLEL_COPY_SMALL_BYTES,
        pack_copy_tasks, parallel_copy_work,
    };

    #[test]
    fn parallel_copy_threshold_requires_multiple_tasks() {
        assert!(!parallel_copy_work(
            false,
            PARALLEL_COPY_MIN_RUNS,
            COPY_TASK_BYTES as u64,
            false
        ));
        assert!(parallel_copy_work(
            false,
            PARALLEL_COPY_MIN_RUNS,
            PARALLEL_COPY_SMALL_BYTES,
            false
        ));
        assert!(!parallel_copy_work(
            false,
            PARALLEL_COPY_MIN_RUNS - 1,
            PARALLEL_COPY_SMALL_BYTES,
            false
        ));
        assert!(parallel_copy_work(false, 1, PARALLEL_COPY_MIN_BYTES, false));
        assert!(parallel_copy_work(false, 1, 0, true));
        assert!(!parallel_copy_work(true, PARALLEL_COPY_MIN_RUNS, u64::MAX, true));
    }

    #[test]
    fn pack_copy_tasks_splits_large_and_groups_small() {
        let moves = vec![
            (0x1000, 0x2000, 4096),
            (0x3000, 0x4000, 8192),
            (0x10_0000, 0x20_0000, COPY_TASK_BYTES * 2 + 5000),
            (0x90_0000, 0xa0_0000, 1024),
        ];
        let (pieces, tasks) = pack_copy_tasks(&moves);
        assert!(tasks.len() >= 3);
        let mut covered = 0usize;
        let mut reconstructed = Vec::new();
        for &(lo, hi) in &tasks {
            assert!(lo < hi);
            assert_eq!(lo, covered);
            covered = hi;
            for &p in &pieces[lo..hi] {
                reconstructed.push(p);
            }
        }
        assert_eq!(covered, pieces.len());
        let expected_bytes: usize = moves.iter().map(|m| m.2).sum();
        let actual_bytes: usize = reconstructed.iter().map(|m| m.2).sum();
        assert_eq!(actual_bytes, expected_bytes);
        // Verify contiguous reconstruction of the large split move
        assert_eq!(reconstructed[2], (0x10_0000, 0x20_0000, COPY_TASK_BYTES));
        assert_eq!(reconstructed[3], (0x10_0000 + COPY_TASK_BYTES, 0x20_0000 + COPY_TASK_BYTES, COPY_TASK_BYTES));
        assert_eq!(reconstructed[4], (0x10_0000 + COPY_TASK_BYTES * 2, 0x20_0000 + COPY_TASK_BYTES * 2, 5000));
    }

    #[test]
    fn pack_copy_tasks_handles_empty_exact_and_zero_length() {
        let (pieces, tasks) = pack_copy_tasks(&[]);
        assert!(pieces.is_empty());
        assert!(tasks.is_empty());

        let (pieces, tasks) = pack_copy_tasks(&[(0x1000, 0x2000, 0), (0x3000, 0x4000, 0)]);
        assert!(pieces.is_empty());
        assert!(tasks.is_empty());

        let (pieces, tasks) = pack_copy_tasks(&[
            (0x1000, 0x2000, 0),
            (0x10_0000, 0x20_0000, COPY_TASK_BYTES),
            (0x30_0000, 0x40_0000, 0),
        ]);
        assert_eq!(pieces, vec![(0x10_0000, 0x20_0000, COPY_TASK_BYTES)]);
        assert_eq!(tasks, vec![(0, 1)]);
    }

    use super::*;

    #[test]
    fn the_most_is_read_in_mib_and_no_memory_is_made_past_it() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        assert_eq!(most_from(None), None);
        assert_eq!(most_from(Some("")), None);
        assert_eq!(most_from(Some("0")), None);
        assert_eq!(most_from(Some("lots")), None);
        assert_eq!(most_from(Some("-5")), None);
        assert_eq!(most_from(Some("1")), Some(LEAST));
        assert_eq!(most_from(Some("8")), Some(8 * MIB));
        assert_eq!(most_from(Some("48")), Some(32 * MIB));
        assert_eq!(most_from(Some("100")), Some(64 * MIB));
        assert_eq!(most_from(Some("128")), Some(128 * MIB));
        assert_eq!(most_from(Some("200")), Some(192 * MIB));
        assert_eq!(most_from(Some("256")), Some(256 * MIB));
        assert_eq!(most_from(Some(" 256 ")), Some(256 * MIB));
        assert_eq!(most_from(Some("300")), Some(300 * MIB));
        assert!(most_from(Some("18446744073709551615")).is_some());

        let mut limit = LEAST;
        while limit <= 4 * GIB {
            let b = budget(limit);
            assert!(made_for(b) <= limit, "limit {limit}: made {}", made_for(b));
            assert!(b >= LEAST && b > limit / 2, "limit {limit}: budget {b}");
            assert!(b.is_multiple_of(16));
            limit += 3 * MIB + 4097;
        }
    }

    struct Shapes(u64);

    impl Shapes {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: u64) -> usize {
            (self.next() % n.max(1)) as usize
        }

        fn dirty(&mut self, copies: usize, size: usize, long: usize) -> Vec<Vec<(usize, usize)>> {
            (0..copies)
                .map(|_| {
                    let mut ranges = Vec::new();
                    if self.below(6) == 0 {
                        return ranges;
                    }
                    let mut at = self.below(64) * 4;
                    while at < size {
                        let len = match self.below(10) {
                            0..=3 => (1 + self.below(64)) * 4,
                            4 => 1 + self.below(13),
                            5..=7 => 257 + self.below(64 << 10),
                            8 => self.below(long as u64 * 3),
                            _ => (1 + self.below(4)) * long,
                        }
                        .max(1);
                        let end = (at + len).min(size);
                        ranges.push((at, end));
                        at = end + 1 + self.below(4096);
                    }
                    ranges
                })
                .collect()
        }
    }

    fn joined_again(pieces: &[Piece], copies: usize) -> Vec<Vec<(usize, usize)>> {
        let mut all: Vec<Vec<(usize, usize)>> = vec![Vec::new(); copies];
        for piece in pieces {
            assert_eq!(piece.ends.len(), copies);
            for (i, ranges) in piece.copies().enumerate() {
                for &(a, b) in ranges {
                    assert!(a < b, "an empty range in a piece");
                    match all[i].last_mut() {
                        Some(last) if last.1 == a => last.1 = b,
                        Some(last) => {
                            assert!(last.1 < a, "copy {i}: ranges out of order across pieces");
                            all[i].push((a, b));
                        }
                        None => all[i].push((a, b)),
                    }
                }
            }
        }
        all
    }

    #[test]
    fn a_cut_sends_every_byte_once_in_order_and_no_piece_past_its_budget() {
        const MIB: u64 = 1 << 20;
        let mut shapes = Shapes(0x9e37_79b9_7f4a_7c15);
        let mut copies_buf = Vec::new();
        let mut chunk_plans = Vec::new();
        let mut cut_any = 0;
        for round in 0..40 {
            let budget = [LEAST, 16 * MIB, 64 * MIB, MIB, 256 << 10][round % 5];
            let copies = 1 + shapes.below(24);
            let size = 64 + shapes.below(16 << 20);
            let dirty = shapes.dirty(copies, size, (budget as usize) / 3);
            let whole = plan_dirty_ranges(dirty.iter().map(Vec::as_slice), &mut copies_buf, &mut chunk_plans);
            let pieces = cut(dirty.iter().map(Vec::as_slice), budget);
            assert!(!pieces.is_empty());
            if whole.used <= budget {
                assert_eq!(pieces.len(), 1);
                assert_eq!(pieces[0].used, whole.used);
            } else {
                assert!(pieces.len() > 1);
                cut_any += 1;
            }
            let mut sent_bytes = 0;
            for piece in &pieces {
                let planned = plan_dirty_ranges(piece.copies(), &mut copies_buf, &mut chunk_plans);
                assert_eq!(planned.used, piece.used);
                assert!(piece.used <= budget);
                assert!(!piece.ranges.is_empty() || dirty.iter().all(Vec::is_empty));
                sent_bytes += planned.total_run_bytes + planned.total_pair_words * 4;
            }
            assert_eq!(joined_again(&pieces, copies), dirty);
            let dirty_bytes: u64 = dirty.iter().flatten().map(|&(a, b)| (b - a) as u64).sum();
            assert_eq!(sent_bytes, dirty_bytes);
        }
        assert!(cut_any >= 8);
    }

    #[test]
    fn a_run_longer_than_a_piece_is_cut_into_full_pieces() {
        let budget = LEAST;
        let len = 3 * LEAST as usize + 12_345;
        let pieces = cut([&[(4096usize, 4096 + len)][..]].into_iter(), budget);
        assert_eq!(pieces.len(), 4);
        for piece in &pieces[..3] {
            assert_eq!(piece.used, budget);
            assert_eq!(piece.ranges.len(), 1);
        }
        assert_eq!(pieces[3].ranges, vec![(4096 + 3 * LEAST as usize, 4096 + len)]);
        assert_eq!(pieces[3].used, 12_345u64.next_multiple_of(16));
    }

    fn land(copies: &[Copy], memory: &[u8], card: &mut [Vec<u8>]) {
        for (i, copy) in copies.iter().enumerate() {
            for &(a, at, n) in &copy.runs {
                card[i][a..a + n].copy_from_slice(&memory[at as usize..at as usize + n]);
            }
            let (at, words) = copy.pairs;
            for w in 0..words as usize {
                let pair = &memory[at as usize + w * 8..at as usize + w * 8 + 8];
                let offset = u32::from_le_bytes(pair[..4].try_into().unwrap()) as usize;
                card[i][offset..offset + 4].copy_from_slice(&pair[4..]);
            }
        }
    }

    #[test]
    fn pieces_put_the_same_bytes_on_the_card_as_one_send() {
        const MIB: u64 = 1 << 20;
        let mut shapes = Shapes(0x2545_f491_4f6c_dd1d);
        let mut cut_any = 0;
        for round in 0..8 {
            let budget = [256u64 << 10, MIB, 64 << 10][round % 3];
            let copies = 1 + shapes.below(8);
            let sizes: Vec<usize> = (0..copies).map(|_| 4096 + shapes.below(2 << 19)).collect();
            let cpu: Vec<Vec<u8>> = sizes.iter().map(|&n| (0..n).map(|_| shapes.next() as u8).collect()).collect();
            let before: Vec<Vec<u8>> = sizes.iter().map(|&n| vec![0x11u8; n]).collect();
            let dirty: Vec<Vec<(usize, usize)>> = (0..copies)
                .map(|i| shapes.dirty(1, sizes[i], (budget as usize) / 2).pop().unwrap())
                .collect();

            let mut one = before.clone();
            let mut copies_buf = Vec::new();
            let mut chunk_plans = Vec::new();
            let whole = plan_dirty_ranges(dirty.iter().map(Vec::as_slice), &mut copies_buf, &mut chunk_plans);
            let mut memory = vec![0xa5u8; whole.used as usize + 64];
            let into = memory.as_mut_ptr() as usize;
            // SAFETY: `memory` has room for `whole.used` bytes; `cpu` buffers hold `dirty` ranges.
            let left = unsafe {
                fill(&copies_buf, whole, &chunk_plans, &|i| dirty[i].as_slice(), &|i| cpu[i].as_ptr() as usize, into, false)
            };
            assert!(left.is_none());
            assert!(memory[whole.used as usize..].iter().all(|&b| b == 0xa5));
            land(&copies_buf, &memory[..whole.used as usize], &mut one);

            let mut pieced = before.clone();
            let pieces = cut(dirty.iter().map(Vec::as_slice), budget);
            cut_any += usize::from(pieces.len() > 1);
            let max_size = pieces.iter().map(|p| p.used).max().unwrap() as usize;
            assert!(max_size as u64 <= budget);
            let mut memory = vec![0xa5u8; max_size + 64];
            for piece in &pieces {
                let ranges: Vec<Vec<(usize, usize)>> = piece.copies().map(<[_]>::to_vec).collect();
                let summary = plan_dirty_ranges(ranges.iter().map(Vec::as_slice), &mut copies_buf, &mut chunk_plans);
                assert_eq!(summary.used, piece.used);
                memory[..piece.used as usize + 64].fill(0xa5);
                let into = memory.as_mut_ptr() as usize;
                // SAFETY: `memory` has room for `summary.used` bytes; `cpu` buffers hold `ranges`.
                let left = unsafe {
                    fill(&copies_buf, summary, &chunk_plans, &|i| ranges[i].as_slice(), &|i| cpu[i].as_ptr() as usize, into, false)
                };
                assert!(left.is_none());
                assert!(memory[summary.used as usize..summary.used as usize + 64].iter().all(|&b| b == 0xa5));
                land(&copies_buf, &memory[..summary.used as usize], &mut pieced);
            }

            let mut expected = before;
            for (i, ranges) in dirty.iter().enumerate() {
                for &(a, b) in ranges {
                    expected[i][a..b].copy_from_slice(&cpu[i][a..b]);
                }
            }
            assert_eq!(one, expected);
            assert_eq!(pieced, expected);
        }
        assert!(cut_any >= 4);
    }

    /// A compiler that drops the embedded root signature must not silently
    /// turn submission-owned short uploads into missing writes.
    #[test]
    #[ignore = "requires a D3D12 adapter and a working helper-shader compiler"]
    fn scatter_updates_selected_words_and_keeps_the_rest() {
        let host = host().expect("a real D3D12 host is required");
        let pass = pass(host).expect("the submission-owned scatter shader must be available");
        let initial: [u32; 64] = std::array::from_fn(|i| 0x1234_0000 | i as u32);
        let updates = [(3usize, 0xdead_beefu32), (29, 0x0123_4567), (61, 0x89ab_cdef)];
        let mut expected = initial;
        for &(index, value) in &updates {
            expected[index] = value;
        }
        let (upload, data) = host.upload_buffer(296).expect("upload buffer");
        let output = host.uav_buffer(256).expect("scatter destination");
        let readback = host.read_back_buffer(256).expect("readback buffer");
        let commands = host.new_list().expect("command list");
        // SAFETY: all mappings and copies stay inside their owned buffers.
        // Every resource remains alive until the synchronous submission ends.
        let actual = unsafe {
            data.cast::<u32>().copy_from_nonoverlapping(initial.as_ptr(), initial.len());
            data.add(256).write_bytes(0, 40);
            for (i, &(index, value)) in updates.iter().enumerate() {
                let pair = data.add(272 + i * 8).cast::<u32>();
                pair.write((index * 4) as u32);
                pair.add(1).write(value);
            }
            commands.list.ResourceBarrier(&[transition(
                &output, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            commands.list.CopyBufferRegion(&output, 0, &upload, 0, 256);
            commands.list.ResourceBarrier(&[transition(
                &output, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
            commands.list.SetComputeRootSignature(&pass.root);
            commands.list.SetPipelineState(&pass.pso);
            let constants = [16u32, updates.len() as u32];
            commands.list.SetComputeRoot32BitConstants(0, 2, constants.as_ptr().cast(), 0);
            commands.list.SetComputeRootShaderResourceView(1, upload.GetGPUVirtualAddress() + 256);
            commands.list.SetComputeRootUnorderedAccessView(2, output.GetGPUVirtualAddress());
            commands.list.Dispatch(1, 1, 1);
            commands.list.ResourceBarrier(&[transition(
                &output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            commands.list.CopyBufferRegion(&readback, 0, &output, 0, 256);
            commands.list.Close().expect("close scatter list");
            host.execute_sync_internal(&commands);
            let mut mapped = std::ptr::null_mut();
            readback.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 256 }), Some(&mut mapped))
                .expect("map completed readback");
            let words = *mapped.cast::<[u32; 64]>();
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            host.device.GetDeviceRemovedReason().expect("device remains healthy");
            words
        };
        assert_eq!(actual, expected, "changed words and untouched neighbors");
    }
}
