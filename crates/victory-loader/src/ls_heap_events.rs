//! S3 (`VICTORY_LS_HEAPFEED=1`): title-side graphics-heap announcements (17
//! production detours + `without_unheld` at `0x0003_1890` + 1 diagnostics
//! `hit_record` detour at `0x04EE_0570`).
//!
//! Ported verbatim from `Larp/larp-main/apps/larp/src/heap_events.rs` (v1.2.0,
//! including `Setting`/`setters_done` material-bind race fix, `cards_own` frame
//! heap 4 protection, `enqueue_pages` retired transient pages, `KeepNote`
//! nested-enqueue cursor trim, and `without_unheld` boat-freeze fix `a128ae1`),
//! adapted onto `victory_loader::detour` with:
//! - Default-OFF gating (`VICTORY_LS_HEAPFEED=1`); strict no-op when OFF.
//! - Mutual-exclusion conflict guard against legacy `VICTORY_FED_HEAP`,
//!   `VICTORY_LARP_HEAP_EVENTS`, `VICTORY_HEAP_TWIN`, `VICTORY_W6_ENGINE_DIRTY`.
//! - Double-hook prevention against `ls_buf_hooks` (S2) and `rage_hook` registry.
//! - §10 logging: single startup `VICTORY_LS_HEAPFEED on: ...` line, per-hook
//!   `info!` (RVA + name) on success, `error!` (RVA + expected vs found hex) on
//!   failure.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering, fence};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use victory_core::larp_bus;
use victory_core::ls_heap_events::{HeapEventKind, HeapEvents, HeapRegion, HookFn, ViewItems};

/// Callback table supplied by the launcher (`apps/victory`) to bridge
/// `victory-loader` into `victory-hle::heapfeed` without introducing a
/// circular crate dependency.
#[derive(Clone, Copy)]
pub struct S3Callbacks {
    pub hooked: fn(),
    pub on: fn() -> bool,
    pub written: fn(usize, usize, HeapEventKind),
    pub cards_own: fn(&[(usize, usize)]),
    pub regions: fn(&[HeapRegion]),
    pub transient_pool: fn((usize, usize)),
    pub flipped: fn(),
}

/// Summary of what [`install`] placed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub hooks_installed: usize,
    pub hooks_failed: usize,
    pub heapfeed_hooked: bool,
    pub hit_record_installed: bool,
}

static CALLBACKS: OnceLock<S3Callbacks> = OnceLock::new();

/// The build's table and the image's base, set before the first detour is
/// placed.
static TABLE: OnceLock<(HeapEvents, usize)> = OnceLock::new();

/// The functions as they were, one per hook, by the indices below.
static ORIGINALS: [AtomicUsize; 18] = [const { AtomicUsize::new(0) }; 18];
const WRITEBACK: usize = 0;
const FLIP: usize = 1;
const ENQUEUE_LISTS: usize = 2;
const ENQUEUE_BATCH: usize = 3;
const KICK: usize = 4;
const KICK_ASYNC: usize = 5;
const END_PHASE_SUBMIT: usize = 6;
const MATERIAL_CREATE: usize = 7;
const MATERIAL_SET_PARAM: usize = 8;
const MATERIAL_SET_TEXTURE: usize = 9;
const MATERIAL_REBUILD_TEXTURES: usize = 10;
const MATERIAL_BIND: usize = 11;
const RECORD_REBUILD: usize = 12;
const DRAWPACKET_BUILD: usize = 13;
const DISCARD_BATCH: usize = 14;
const VIEW_FINISH: usize = 15;
const MATERIAL_COPY_PARAM: usize = 16;
#[cfg(feature = "diagnostics")]
const HIT_RECORD: usize = 17;

#[inline]
fn cb() -> Option<&'static S3Callbacks> {
    CALLBACKS.get()
}

#[inline]
fn feed_on() -> bool {
    cb().is_some_and(|c| (c.on)())
}

#[inline]
fn feed_written(address: usize, len: usize, event: HeapEventKind) {
    if let Some(c) = cb() {
        (c.written)(address, len, event);
    }
}

/// # Safety
/// Slot `row` of [`ORIGINALS`] holds the function as it was, of type `F`
/// (stored by the detour before the hook could be reached).
unsafe fn original<F: Copy>(row: usize) -> F {
    let at = ORIGINALS[row].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// A field of a title structure.
///
/// # Safety
/// `address` is readable for a `T`.
unsafe fn load<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_unaligned() }
}

/// A title global, which other threads may store meanwhile (a single
/// aligned load).
///
/// # Safety
/// `address` is a global of the title's image, aligned for a `T`.
unsafe fn global<T: Copy>(address: usize) -> T {
    // SAFETY: by the contract.
    unsafe { (address as *const T).read_volatile() }
}

/// What the detours saw that the reading of the title's code says does not
/// happen, since the start, by the indices below: a walk of a page chain longer
/// than the pool has pages (stopped there); a page or a kept cursor outside the
/// transient pool or its page (not marked); a page's mark below its cursor, so
/// of an earlier lifetime of the page (ignored); the bytes by which a context's
/// cursor at the nested enqueue of a kick and of an end of phase stood below
/// its cursor at the outer entry less the trim; the transient bytes allocated
/// inside an async kick. And how often a material's bind ended while a setter
/// of material instances ran on another thread, and of those how often the
/// setter was of the bound material, so that the bind waited for it
/// ([`setters_done`]).
static SEEN: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
const WALK_STOPPED: usize = 0;
const OUTSIDE: usize = 1;
const STALE_MARK: usize = 2;
const KICK_BELOW_TRIM: usize = 3;
const END_PHASE_BELOW_TRIM: usize = 4;
const ASYNC_KICK_ALLOCATED: usize = 5;
const BIND_WHILE_SETTING: usize = 6;
const BIND_WAITED: usize = 7;

fn seen(what: usize, n: u64) {
    SEEN[what].fetch_add(n, Ordering::Relaxed);
}

/// The flips between two lines of [`SEEN`].
const FLIPS_PER_LINE: u64 = 300;
static FLIPS: AtomicU64 = AtomicU64::new(0);

/// A walk's bound where the title gives none (the entries of a batch, and
/// the pages before the pool is known): a guard against a wrong offset on a
/// title thread, far above what a batch holds.
const WALK_GUARD: usize = 1 << 16;

/// The transient pool as `transient_pool_init` made it, and per page the
/// cursor its holder had at its last kick (0: none since its last release).
struct Pool {
    base: usize,
    page: usize,
    marks: Box<[AtomicUsize]>,
}

impl Pool {
    /// The mark of the page at `memory`, if it is a page of the pool.
    fn mark(&self, memory: usize) -> Option<&AtomicUsize> {
        let offset = memory.wrapping_sub(self.base);
        if offset % self.page != 0 {
            return None;
        }
        self.marks.get(offset / self.page)
    }
}

/// The detours' own state: how far each frame heap's write-back job went
/// (per heap of `FrameHeapGlobals::written_back`, the base it wrote back
/// from and the end of its range; (0, 0) none since the last flip), and the
/// transient pages' marks.
struct Marks {
    heaps: Mutex<[(usize, usize); 3]>,
    pool: OnceLock<Pool>,
}

static MARKS: Marks = Marks { heaps: Mutex::new([(0, 0); 3]), pool: OnceLock::new() };

impl Marks {
    /// The write-back job wrote heap `i` back from its base to `end`.
    fn job_wrote(&self, i: usize, base: usize, end: usize) {
        self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i] = (base, end);
    }

    /// Where the job's range of heap `i` ended, if it was of the buffer at
    /// `base`; forgotten either way (the flip moves the heap on).
    fn job_end(&self, i: usize, base: usize) -> Option<usize> {
        let (of, end) =
            std::mem::take(&mut self.heaps.lock().unwrap_or_else(PoisonError::into_inner)[i]);
        (of == base && base != 0).then_some(end)
    }

    /// The transient pool, once the title has made it.
    fn pool(&self, t: &HeapEvents, image: usize) -> Option<&Pool> {
        if let Some(pool) = self.pool.get() {
            return Some(pool);
        }
        let tp = &t.transient;
        // SAFETY: the title's globals, aligned, in its mapped image; written
        // once by `transient_pool_init` before any page is handed out.
        let (base, page, count) = unsafe {
            (
                global::<usize>(image + tp.pool_base),
                global::<u32>(image + tp.page_size) as usize,
                global::<u32>(image + tp.page_count) as usize,
            )
        };
        if base == 0 || page == 0 || count == 0 {
            return None;
        }
        let marks = (0..count).map(|_| AtomicUsize::new(0)).collect();
        let _ = self.pool.set(Pool { base, page, marks });
        self.pool.get()
    }
}

/// In place of `xmem_cache_writeback_range(address, len)`: the range is
/// final; a range from the current base of a heap the job writes back is
/// the job's (no other writer starts there), and its end is that heap's
/// mark. Then the function.
extern "system" fn written_back(address: usize, len: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(WRITEBACK) };
    if !feed_on() {
        return original(address, len);
    }
    if let Some((t, image)) = TABLE.get() {
        if len > 0 {
            feed_written(address, len, HeapEventKind::WriteBack);
        }
        let f = &t.frame_heaps;
        for (i, &heap) in f.written_back.iter().enumerate() {
            // SAFETY: the title's global, eight bytes per heap.
            let base: usize = unsafe { global(image + f.base + size_of::<u64>() * heap) };
            if base != 0 && base == address {
                MARKS.job_wrote(i, base, address + len);
            }
        }
    }
    original(address, len)
}

/// In place of `frameheap_flip()`: before the function, the bottom-up
/// ranges of heaps 1 to 3 that the job did not write back (from its mark,
/// or from the base without one, to the bottom cursor), the buffers of
/// heaps 4 and 5 as the card's own, the transient pool, and the flip.
extern "system" fn flipping() -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn() -> u64 = unsafe { original(FLIP) };
    if !feed_on() {
        return original();
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the table's globals of this image; the flip runs on the
        // update thread with the render thread idle, so each heap's base and
        // cursors are those of the ending frame.
        unsafe { flip_ranges(t, *image) };
        let flips = FLIPS.fetch_add(1, Ordering::Relaxed) + 1;
        if flips % FLIPS_PER_LINE == 0 {
            print_seen();
        }
    }
    original()
}

/// The names of the frame heaps' buffers, by heap and buffer slot, for the
/// check's report.
const FRAME_HEAP_BUFFERS: [[&str; 3]; 6] = [
    ["frame heap 0, buffer 0", "frame heap 0, buffer 1", "frame heap 0, buffer 2"],
    ["frame heap 1, buffer 0", "frame heap 1, buffer 1", "frame heap 1, buffer 2"],
    ["frame heap 2, buffer 0", "frame heap 2, buffer 1", "frame heap 2, buffer 2"],
    ["frame heap 3, buffer 0", "frame heap 3, buffer 1", "frame heap 3, buffer 2"],
    ["frame heap 4, buffer 0", "frame heap 4, buffer 1", "frame heap 4, buffer 2"],
    ["frame heap 5, buffer 0", "frame heap 5, buffer 1", "frame heap 5, buffer 2"],
];

/// # Safety
/// `t` is the table of the image at `image`, whose frame heaps and pool are
/// laid out.
unsafe fn flip_ranges(t: &HeapEvents, image: usize) {
    let Some(c) = cb() else { return };
    let f = &t.frame_heaps;
    for (i, &heap) in f.written_back.iter().enumerate() {
        // SAFETY: by the contract, eight bytes per heap each; the state's
        // low dword is the bottom cursor.
        let (base, state) = unsafe {
            (
                global::<usize>(image + f.base + size_of::<u64>() * heap),
                global::<u64>(image + f.state + size_of::<u64>() * heap),
            )
        };
        let start = MARKS.job_end(i, base).unwrap_or(base);
        let end = base + (state as u32) as usize;
        if base != 0 && end > start {
            (c.written)(start, end - start, HeapEventKind::Flip);
        }
    }
    let mut cards = Vec::with_capacity(f.cards.len() * f.buffer_slots);
    for &heap in &f.cards {
        // SAFETY: by the contract, a u32 per heap each and the heap's
        // buffer slots.
        unsafe {
            let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize)
                .min(f.buffer_slots);
            let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
            for slot in 0..count {
                let buffer: usize =
                    global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot);
                if buffer != 0 && size != 0 {
                    cards.push((buffer, buffer + size));
                }
            }
        }
    }
    (c.cards_own)(&cards);
    // The heap's parts by name, for the check's report: every buffer of
    // frame heaps 1 to 5 and the gpupool region.
    let mut parts = Vec::with_capacity(FRAME_HEAP_BUFFERS.len() * f.buffer_slots + 1);
    for (heap, names) in FRAME_HEAP_BUFFERS.iter().enumerate().skip(1) {
        // SAFETY: by the contract, as above.
        unsafe {
            let count = (global::<u32>(image + f.counts + size_of::<u32>() * heap) as usize)
                .min(f.buffer_slots);
            let size = global::<u32>(image + f.sizes + size_of::<u32>() * heap) as usize;
            for (slot, &name) in names.iter().enumerate().take(count) {
                let buffer: usize =
                    global(image + f.buffers + f.buffer_stride * heap + size_of::<u64>() * slot);
                if buffer != 0 && size != 0 {
                    parts.push(HeapRegion { name, from: buffer, to: buffer + size });
                }
            }
        }
    }
    // SAFETY: by the contract: the gpupool region's address and size.
    let (pool, bytes) = unsafe {
        (
            global::<usize>(image + f.gpupool),
            global::<u64>(image + f.gpupool_size) as usize,
        )
    };
    if pool != 0 && bytes != 0 {
        parts.push(HeapRegion { name: "the gpupool region", from: pool, to: pool + bytes });
    }
    (c.regions)(&parts);
    let tp = &t.transient;
    // SAFETY: by the contract.
    let (pool, bytes) = unsafe {
        (
            global::<usize>(image + tp.pool_base),
            global::<u64>(image + tp.pool_size) as usize,
        )
    };
    (c.transient_pool)((pool, pool + bytes));
    (c.flipped)();
}

/// The line of what the detours saw ([`SEEN`]).
fn print_seen() {
    let n = |i: usize| SEEN[i].load(Ordering::Relaxed);
    tracing::debug!(
        "heap events: since the start: page walks stopped at the pool's length {}, pages or cursors outside the \
         pool {}, marks of a page's earlier lifetime {}; bytes below the trimmed cursor at the nested enqueue: \
         kicks {}, ends of phase {}; transient bytes allocated inside an async kick {}; material binds ended while a \
         material setter ran {}, waiting for a setter of the bound material {}",
        n(WALK_STOPPED),
        n(OUTSIDE),
        n(STALE_MARK),
        n(KICK_BELOW_TRIM),
        n(END_PHASE_BELOW_TRIM),
        n(ASYNC_KICK_ALLOCATED),
        n(BIND_WHILE_SETTING),
        n(BIND_WAITED),
    );
}

/// Each page on the freed chains of a batch's entries, the pages the title
/// releases with the batch: `each(pool, memory, page size)`.
///
/// # Safety
/// `batch` is a submit batch the title passed to an enqueue or a discard,
/// alive for the call, laid out as the table says; `t` is the table of the
/// image at `image`.
unsafe fn walk_freed(
    t: &HeapEvents,
    image: usize,
    batch: usize,
    each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let tp = &t.transient;
    // SAFETY: by the contract.
    unsafe { walk_pages(t, image, batch, tp.entry_freed_at, tp.page_next_at, each) };
}

/// Each page on one chain of a batch's entries: the chain whose head is at
/// `head_at` of an entry and whose link is at `next_at` of a page record.
///
/// # Safety
/// As [`walk_freed`]; the two offsets are those of one of an entry's page
/// chains.
unsafe fn walk_pages(
    t: &HeapEvents,
    image: usize,
    batch: usize,
    head_at: usize,
    next_at: usize,
    mut each: impl FnMut(Option<&Pool>, usize, usize),
) {
    let tp = &t.transient;
    let pool = MARKS.pool(t, image);
    // SAFETY: by the contract, the title's global.
    let page = pool.map_or_else(|| unsafe { global::<u32>(image + tp.page_size) } as usize, |p| p.page);
    if batch == 0 || page == 0 {
        return;
    }
    // A page is on one chain at a time.
    let most = pool.map_or(WALK_GUARD, |p| p.marks.len());
    let (mut entries, mut pages) = (0, 0);
    // SAFETY: by the contract: the batch's entries and their freed page
    // chains, each ending at 0, every link read only when not 0.
    unsafe {
        let mut entry: usize = load(batch + tp.batch_entries_at);
        while entry != 0 {
            entries += 1;
            if entries > WALK_GUARD {
                seen(WALK_STOPPED, 1);
                return;
            }
            let mut record: usize = load(entry + head_at);
            while record != 0 {
                pages += 1;
                if pages > most {
                    seen(WALK_STOPPED, 1);
                    return;
                }
                each(pool, load(record + tp.page_memory_at), page);
                record = load(record + next_at);
            }
            entry = load(entry + tp.entry_next_at);
        }
    }
}

/// The pages on the freed chains of a batch's entries are final: each goes
/// up whole, or below its mark if it was kicked (the bytes above went up
/// at the kicks), and its mark is forgotten.
///
/// # Safety
/// As [`walk_freed`].
unsafe fn release_freed(t: &HeapEvents, image: usize, batch: usize) {
    // SAFETY: by the contract.
    unsafe { walk_freed(t, image, batch, release_page) };
}

/// What a keep-enqueue's context holds at its nested enqueue: its kept
/// page's memory (0: none), and the page it kept at its keep-enqueue
/// before with the cursor it had there, if it has left that page since.
#[derive(Clone, Copy, Default)]
struct Held {
    kept: usize,
    left: Option<(usize, usize)>,
}

/// Per context (its page state's address): the page it kept at its last
/// keep-enqueue of the graphics queue and its cursor there, which is that
/// page's mark until the page is released.
static LAST_KEPT: Mutex<BTreeMap<usize, (usize, usize)>> = Mutex::new(BTreeMap::new());

/// The pages a batch of the graphics queue names, at its enqueue. Its freed
/// pages are final ([`release_freed`]). So are the pages its context
/// retired and still holds (`entry_taken_at` + `held.left`).
///
/// # Safety
/// As [`walk_freed`].
unsafe fn enqueue_pages(t: &HeapEvents, image: usize, batch: usize, held: Held) {
    let tp = &t.transient;
    let mut freed = Vec::new();
    // SAFETY: by the contract.
    unsafe {
        walk_freed(t, image, batch, |pool, memory, page| {
            freed.push(memory);
            release_page(pool, memory, page);
        });
        walk_pages(t, image, batch, tp.entry_taken_at, tp.page_next_taken_at, |_, memory, page| {
            if memory != 0 && memory != held.kept && !freed.contains(&memory) {
                feed_written(memory, page, HeapEventKind::TransientRetired);
            }
        });
    }
    // The page kept at the keep-enqueue before, left since and not released
    // with this batch (its mark is still that cursor).
    if let Some((memory, cursor)) = held.left
        && cursor > memory
        && let Some(mark) = MARKS.pool(t, image).and_then(|p| p.mark(memory))
        && mark.load(Ordering::Acquire) == cursor
    {
        feed_written(memory, cursor - memory, HeapEventKind::TransientRetired);
    }
}

/// One released page at `memory`, `page` bytes.
fn release_page(pool: Option<&Pool>, memory: usize, page: usize) {
    if memory == 0 {
        seen(OUTSIDE, 1);
        return;
    }
    let end = memory + page;
    let mark = match pool.and_then(|p| p.mark(memory)) {
        Some(mark) => mark.swap(0, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match mark {
        0 => end,
        m if (memory..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top > memory {
        feed_written(memory, top - memory, HeapEventKind::TransientRelease);
    }
}

/// A context's page state as it stands.
#[derive(Clone, Copy)]
struct PageState {
    /// The page record (0: no page), the page's memory and the cursor.
    record: usize,
    memory: usize,
    cursor: usize,
    /// The bytes left below the cursor.
    left: usize,
}

/// # Safety
/// `cmdbuf` is a context's page state, laid out as `t` says.
unsafe fn page_state(t: &HeapEvents, cmdbuf: usize) -> PageState {
    let tp = &t.transient;
    // SAFETY: by the contract; the record's memory read only when there is
    // a record.
    unsafe {
        let record: usize = load(cmdbuf + tp.page_at);
        PageState {
            record,
            memory: if record == 0 { 0 } else { load(record + tp.page_memory_at) },
            cursor: load(cmdbuf + tp.cursor_at),
            left: load::<u32>(cmdbuf + tp.left_at) as usize,
        }
    }
}

/// Where a cursor stands after the trim before a keep-enqueue.
fn trimmed(t: &HeapEvents, state: PageState) -> usize {
    state.cursor - (state.cursor % t.transient.trim).min(state.left)
}

/// The kept page of `cmdbuf` as it stands: from its cursor up to its mark,
/// or to its end without one, is final, and the mark moves to the cursor.
/// The state read, if the context has a page in the pool.
///
/// # Safety
/// As [`page_state`]; `t` is the table of the image at `image`.
unsafe fn kept(t: &HeapEvents, image: usize, cmdbuf: usize) -> Option<PageState> {
    // SAFETY: by the contract.
    let state = unsafe { page_state(t, cmdbuf) };
    if state.record == 0 {
        return None;
    }
    let pool = MARKS.pool(t, image)?;
    let end = state.memory + pool.page;
    if state.memory == 0 || !(state.memory..=end).contains(&state.cursor) {
        seen(OUTSIDE, 1);
        return None;
    }
    // A page outside the pool has no mark: its kicks and its release each
    // tell it whole.
    let previous = match pool.mark(state.memory) {
        Some(mark) => mark.swap(state.cursor, Ordering::AcqRel),
        None => {
            seen(OUTSIDE, 1);
            0
        }
    };
    let top = match previous {
        0 => end,
        m if (state.cursor..=end).contains(&m) => m,
        _ => {
            seen(STALE_MARK, 1);
            end
        }
    };
    if top > state.cursor {
        feed_written(state.cursor, top - state.cursor, HeapEventKind::TransientKick);
    }
    Some(state)
}

/// A keep-enqueue of the graphics queue running on this thread: its
/// context's page state, that state at the outer function's entry, and the
/// count of [`SEEN`] for the cursor's fall beyond the trim.
#[derive(Clone, Copy)]
struct Keeping {
    cmdbuf: usize,
    entry: PageState,
    below_trim: usize,
}

thread_local! {
    /// The keep-enqueue this thread is in, until the nested enqueue takes
    /// it or the outer function returns.
    static KEEPING: Cell<Option<Keeping>> = const { Cell::new(None) };
}

/// The note of a keep-enqueue, cleared when the outer function returns.
struct KeepNote(Option<Keeping>);

impl KeepNote {
    fn new(keeping: Keeping) -> Self {
        KeepNote(KEEPING.replace(Some(keeping)))
    }
}

impl Drop for KeepNote {
    fn drop(&mut self) {
        KEEPING.set(self.0);
    }
}

/// The note for a keep-enqueue of `cmdbuf` at the outer function's entry.
///
/// # Safety
/// As [`page_state`].
unsafe fn keep_note(t: &HeapEvents, cmdbuf: usize, below_trim: usize) -> KeepNote {
    // SAFETY: by the contract.
    KeepNote::new(Keeping { cmdbuf, entry: unsafe { page_state(t, cmdbuf) }, below_trim })
}

/// At the nested enqueue of a keep-enqueue on this thread (after the list
/// close and the trim, before anything is posted): the kept page from the
/// cursor as it stands now, and how far the cursor fell beyond the trim
/// since the outer entry, on the same page.
///
/// # Safety
/// As [`kept`]; the note's page state is the title's, alive while the
/// outer function runs.
unsafe fn kept_at_enqueue(t: &HeapEvents, image: usize, keeping: Keeping) -> Held {
    // SAFETY: by the contract.
    let now = unsafe { kept(t, image, keeping.cmdbuf) };
    let mut last = LAST_KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(now) = now else {
        last.remove(&keeping.cmdbuf);
        return Held::default();
    };
    let before = last.insert(keeping.cmdbuf, (now.memory, now.cursor));
    drop(last);
    if now.record == keeping.entry.record {
        let expected = trimmed(t, keeping.entry);
        if now.cursor < expected {
            seen(keeping.below_trim, (expected - now.cursor) as u64);
        }
    }
    Held { kept: now.memory, left: before.filter(|b| b.0 != now.memory) }
}

/// In place of `frame_gpuqueue_enqueue_lists(batch, ...)`.
extern "system" fn enqueueing_lists(batch: usize, b: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_LISTS) };
    if !feed_on() {
        return original(batch, b, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the context of the keep-enqueue this call is nested in,
        // on this thread.
        let held = KEEPING
            .take()
            .map_or_else(Held::default, |keeping| unsafe { kept_at_enqueue(t, *image, keeping) });
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { enqueue_pages(t, *image, batch, held) };
    }
    original(batch, b, c)
}

/// In place of `frame_gpuqueue_enqueue_batch(queue, batch, ...)`.
extern "system" fn enqueueing_batch(queue: usize, batch: usize, c: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(ENQUEUE_BATCH) };
    if !feed_on() {
        return original(queue, batch, c);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe { release_freed(t, *image, batch) };
    }
    original(queue, batch, c)
}

/// In place of `frame_gpuqueue_discard_batch_items_q(queue, batch)`.
extern "system" fn discarding(queue: usize, batch: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { original(DISCARD_BATCH) };
    if !feed_on() {
        return original(queue, batch);
    }
    if let Some((t, image)) = TABLE.get() {
        // SAFETY: the batch the title passed, alive for this call.
        unsafe {
            walk_freed(t, *image, batch, |pool, memory, _| {
                if let Some(mark) = pool.and_then(|p| p.mark(memory)) {
                    mark.store(0, Ordering::Release);
                }
            })
        };
    }
    original(queue, batch)
}

/// In place of `gctx_kick_q(cmdbuf, &token, ctx)`.
extern "system" fn kicking(cmdbuf: usize, token: usize, ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK) };
    if !feed_on() {
        return original(cmdbuf, token, ctx);
    }
    // SAFETY: the context's page state the title passed, alive for this call.
    let _note = TABLE.get().map(|(t, _)| unsafe { keep_note(t, cmdbuf, KICK_BELOW_TRIM) });
    original(cmdbuf, token, ctx)
}

/// In place of `gctx_end_phase_submit(ctx)`.
extern "system" fn phase_submitting(ctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(END_PHASE_SUBMIT) };
    if !feed_on() {
        return original(ctx);
    }
    let _note = TABLE.get().and_then(|(t, _)| {
        let tp = &t.transient;
        // SAFETY: the context the title passed, alive for this call.
        unsafe {
            (load::<u8>(ctx + tp.submit_flag_at) == tp.submit_flag)
                .then(|| keep_note(t, ctx + tp.context_cmdbuf_at, END_PHASE_BELOW_TRIM))
        }
    });
    original(ctx)
}

/// In place of `cctx_kick_async_q(cmdbuf, &token, cctx)`.
extern "system" fn kicking_async(cmdbuf: usize, token: usize, cctx: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { original(KICK_ASYNC) };
    if !feed_on() {
        return original(cmdbuf, token, cctx);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(cmdbuf, token, cctx);
    };
    // SAFETY: the context's page state the title passed, alive for this call.
    let entry = unsafe { kept(t, *image, cmdbuf) };
    let result = original(cmdbuf, token, cctx);
    if let Some(entry) = entry {
        // SAFETY: as above.
        let now = unsafe { page_state(t, cmdbuf) };
        let expected = trimmed(t, entry);
        if now.record == entry.record && now.cursor < expected {
            feed_written(now.cursor, entry.cursor - now.cursor, HeapEventKind::TransientKick);
            if let Some(mark) = MARKS.pool(t, *image).and_then(|p| p.mark(entry.memory)) {
                mark.store(now.cursor, Ordering::Release);
            }
            seen(ASYNC_KICK_ALLOCATED, (expected - now.cursor) as u64);
        }
    }
    result
}

/// A material's instances as its structures hold them now.
struct Instances {
    /// S, the handles H (0: none), the blocks n and the table's slots t.
    shader: usize,
    handles: usize,
    blocks: usize,
    slots: usize,
}

/// # Safety
/// `material` is 0 or a material the title passed, alive for the call, laid
/// out as `t` says.
unsafe fn instances(t: &HeapEvents, material: usize) -> Option<Instances> {
    let m = &t.materials;
    if material == 0 {
        return None;
    }
    // SAFETY: by the contract: P at +0, S at P+0, each read only when not 0.
    unsafe {
        let p: usize = load(material);
        if p == 0 {
            return None;
        }
        let shader: usize = load(p);
        if shader == 0 {
            return None;
        }
        Some(Instances {
            shader,
            handles: load(material + m.handles_at),
            blocks: usize::from(load::<u8>(shader + m.block_count_at)),
            slots: usize::from(load::<u8>(p + m.table_slots_at)),
        })
    }
}

/// Handle `i` of the instances (its pointer at +0).
fn handle(t: &HeapEvents, of: &Instances, i: usize) -> usize {
    of.handles + t.materials.handle * i
}

/// # Safety
/// `of` was read by [`instances`] with handles; handle `i` exists.
unsafe fn stamp(t: &HeapEvents, of: &Instances, i: usize) -> u64 {
    // SAFETY: by the contract.
    unsafe { load(handle(t, of, i) + t.materials.stamp_at) }
}

/// Block `k`'s instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn block_written(t: &HeapEvents, of: &Instances, k: usize) {
    if k >= of.blocks {
        return;
    }
    // SAFETY: by the contract: handle k of n, and the shader's sizes (u16
    // each), read only when not 0.
    unsafe {
        let sizes: usize = load(of.shader + t.materials.block_sizes_at);
        if sizes == 0 {
            return;
        }
        let size = usize::from(load::<u16>(sizes + size_of::<u16>() * k));
        let ptr: usize = load(handle(t, of, k));
        if ptr != 0 && size != 0 {
            feed_written(ptr, size, HeapEventKind::Material);
        }
    }
}

/// The texture-index table's instance is final.
///
/// # Safety
/// `of` was read by [`instances`] with handles.
unsafe fn table_written(t: &HeapEvents, of: &Instances) {
    if of.slots == 0 {
        return;
    }
    // SAFETY: by the contract: with slots, the handles are n + 1 and the
    // table's is H[n].
    let ptr: usize = unsafe { load(handle(t, of, of.blocks)) };
    if ptr != 0 {
        feed_written(ptr, t.materials.table_slot * of.slots, HeapEventKind::Material);
    }
}

/// The setters of a material's instances in flight, which can be inside
/// their function while another thread binds that material
/// (`gbuf_material_set_cb_param_q`, `gbuf_material_set_texture_index_q`,
/// `gbuf_material_rebuild_texture_indices_q`), by the material each was
/// passed, one entry per setter. Fixes material/foliage flicker race.
struct Setters {
    materials: Mutex<Vec<usize>>,
    done: Condvar,
}

static SETTERS: Setters = Setters { materials: Mutex::new(Vec::new()), done: Condvar::new() };

/// How many entries [`SETTERS`] holds: read by every bind with no lock, so
/// that binds take the lock only while some setter is in flight.
static SETTING: AtomicUsize = AtomicUsize::new(0);

/// A setter of the material's instances in flight on this thread, from
/// before its function to after its announcement.
struct Setting(usize);

impl Setting {
    fn new(material: usize) -> Self {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        materials.push(material);
        SETTING.fetch_add(1, Ordering::SeqCst);
        Setting(material)
    }
}

impl Drop for Setting {
    fn drop(&mut self) {
        let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(i) = materials.iter().position(|&m| m == self.0) {
            materials.swap_remove(i);
        }
        SETTING.fetch_sub(1, Ordering::SeqCst);
        drop(materials);
        SETTERS.done.notify_all();
    }
}

/// At the end of a bind of `material`, with a setter in flight somewhere:
/// waits until no setter of `material` is (its announcement is queued).
fn setters_done(material: usize) {
    seen(BIND_WHILE_SETTING, 1);
    let mut materials = SETTERS.materials.lock().unwrap_or_else(PoisonError::into_inner);
    if !materials.contains(&material) {
        return;
    }
    seen(BIND_WAITED, 1);
    while materials.contains(&material) {
        materials = SETTERS.done.wait(materials).unwrap_or_else(PoisonError::into_inner);
    }
}

/// The instances of the material at `material`, as its writer left them.
fn material_written(material: usize, blocks: bool, table: bool) {
    let Some((t, _)) = TABLE.get() else {
        return;
    };
    // SAFETY: the material the title passed to the writer, alive at its
    // return; the handles read only when not 0.
    unsafe {
        let Some(of) = instances(t, material).filter(|of| of.handles != 0) else {
            return;
        };
        if blocks {
            for k in 0..of.blocks {
                block_written(t, &of, k);
            }
        }
        if table {
            table_written(t, &of);
        }
    }
}

/// In place of `gbuf_material_cb_instances_create_q(material)`.
extern "system" fn material_created(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(MATERIAL_CREATE) };
    if !feed_on() {
        return original(material);
    }
    let result = original(material);
    material_written(material, true, true);
    result
}

/// In place of `gbuf_material_set_cb_param_q(material, param, source, size)`.
extern "system" fn material_param_set(
    material: usize,
    param: usize,
    source: usize,
    size: usize,
) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { original(MATERIAL_SET_PARAM) };
    if !feed_on() {
        return original(material, param, source, size);
    }
    let _setting = Setting::new(material);
    let result = original(material, param, source, size);
    // A byte, in the low byte of its register.
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        // SAFETY: the material the title passed, alive at the return.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let k = load::<u16>(params + m.param_stride * (param - 1) + m.param_block_at);
                    block_written(t, &of, usize::from(k));
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_copy_param_q(material, param, source, source_param)`.
extern "system" fn material_param_copied(
    material: usize,
    param: usize,
    source: usize,
    source_param: usize,
) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { original(MATERIAL_COPY_PARAM) };
    if !feed_on() {
        return original(material, param, source, source_param);
    }
    let result = original(material, param, source, source_param);
    let param = param & 0xff;
    if param != 0
        && let Some((t, _)) = TABLE.get()
    {
        let m = &t.materials;
        // SAFETY: the material the title passed, alive at the return.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let params: usize = load(of.shader + m.params_at);
                if params != 0 {
                    let record = params + m.param_stride * (param - 1);
                    if load::<u8>(record + m.param_kind_at) == m.param_constant {
                        block_written(
                            t,
                            &of,
                            usize::from(load::<u16>(record + m.param_block_at)),
                        );
                    }
                }
            }
        }
    }
    result
}

/// In place of `gbuf_material_set_texture_index_q(material, slot)`.
extern "system" fn material_texture_set(material: usize, slot: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 =
        unsafe { original(MATERIAL_SET_TEXTURE) };
    if !feed_on() {
        return original(material, slot);
    }
    let setting = Setting::new(material);
    let result = original(material, slot);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_rebuild_texture_indices_q(material)`.
extern "system" fn material_textures_rebuilt(material: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 =
        unsafe { original(MATERIAL_REBUILD_TEXTURES) };
    if !feed_on() {
        return original(material);
    }
    let setting = Setting::new(material);
    let result = original(material);
    material_written(material, false, true);
    drop(setting);
    result
}

/// In place of `gbuf_material_bind_instances_q(material, ctx, descriptor)`.
extern "system" fn material_binding(material: usize, ctx: usize, descriptor: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { original(MATERIAL_BIND) };
    if !feed_on() || descriptor == 0 {
        return original(material, ctx, descriptor);
    }
    if let Some((t, _)) = TABLE.get() {
        let m = &t.materials;
        // SAFETY: the material and the descriptor the title passed, alive for this call.
        unsafe {
            if let Some(of) = instances(t, material).filter(|of| of.handles != 0) {
                let root: u8 = load(descriptor + m.bind_root_at);
                let view: u8 = load(descriptor + m.bind_view_at);
                if (root != m.no_root_constant || view != 0) && of.slots != 0 {
                    if stamp(t, &of, of.blocks) == 0 {
                        table_written(t, &of);
                    }
                }
                let textures = usize::from(load::<u8>(descriptor + m.bind_textures_at));
                let blocks_at = descriptor + m.bind_textures_at + 1 + textures;
                let named = usize::from(load::<u8>(blocks_at));
                for j in 0..named {
                    let k = usize::from(load::<u8>(blocks_at + 1 + j));
                    if k < of.blocks && stamp(t, &of, k) == 0 {
                        block_written(t, &of, k);
                    }
                }
            }
        }
    }
    let result = original(material, ctx, descriptor);
    fence(Ordering::SeqCst);
    if SETTING.load(Ordering::Relaxed) != 0 {
        setters_done(material);
    }
    result
}

/// Diagnostics: in place of the hit records' builder `sub_144EE0570`.
#[cfg(feature = "diagnostics")]
static HIT_RECORD_TABLES: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "diagnostics")]
extern "system" fn hit_record_built(
    geometry: usize,
    record: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize, usize, usize, usize) -> u64 =
        unsafe { original(HIT_RECORD) };
    let result = original(geometry, record, a3, a4, a5, a6);
    if let Some((t, _)) = TABLE.get()
        && geometry != 0
        && record != 0
    {
        // SAFETY: the geometry and the record the title passed, alive for this call.
        unsafe {
            if load::<u32>(record + t.hit_table_at) != 0 {
                HIT_RECORD_TABLES.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    result
}

/// In place of `gpupool_record48_rebuild_q(set)`.
extern "system" fn record_rebuilt(set: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(RECORD_REBUILD) };
    if !feed_on() {
        return original(set);
    }
    let Some((t, image)) = TABLE.get() else {
        return original(set);
    };
    let r = &t.record_pool;
    // SAFETY: the set the title passed, alive for this call.
    let writes = set != 0 && unsafe { load::<i64>(set + r.rebuild_at) } < 0;
    let result = original(set);
    if writes {
        // SAFETY: the title's global, the pool's descriptor (read only when not 0).
        unsafe {
            let pool: usize = global(image + r.pool);
            if pool != 0 {
                let records: usize = load(pool + r.records_at);
                let stride = load::<u32>(pool + r.stride_at) as usize;
                let index = (result & r.index_mask) as usize;
                if records != 0 {
                    feed_written(records + index * stride, r.record, HeapEventKind::RecordPool);
                }
            }
        }
    }
    result
}

/// In place of `drawpacket_build(item, model, a, b, e)`.
extern "system" fn drawpacket_built(item: usize, model: usize, a: u64, b: u64, e: u64) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, u64, u64, u64) -> u64 =
        unsafe { original(DRAWPACKET_BUILD) };
    if !feed_on() {
        return original(item, model, a, b, e);
    }
    let result = original(item, model, a, b, e);
    if item != 0
        && let Some((t, _)) = TABLE.get()
    {
        // SAFETY: the item the title passed; its caller uses it after the call.
        let record: usize = unsafe { load(item + t.draw_record_at) };
        if record != 0 {
            feed_written(record, t.draw_record, HeapEventKind::WriteBack);
        }
    }
    result
}

/// The drawpacket item of `entity` for `view` with sub-item 0, as the
/// title's `pass_entity_view_item_find(entity, view, 0)` finds it; 0 if it
/// has none.
///
/// # Safety
/// `entity` is an entity the title's list for the view names, alive while
/// the view's finish job runs, laid out as `t` says.
unsafe fn view_item(t: &HeapEvents, entity: usize, view: u32) -> usize {
    let v = &t.view_items;
    // SAFETY: by the contract: the entity's count of items and their addresses.
    unsafe {
        let count = (load::<u32>(entity + v.item_count_at) as usize).min(v.items_most);
        for i in 0..count {
            let item: usize = load(entity + v.items_at + size_of::<u64>() * i);
            if item == 0 {
                continue;
            }
            let key: u32 = load(item + v.item_key_at);
            if key >> v.view_shift == view && (key >> v.sub_shift) & v.sub_mask == 0 {
                return item;
            }
        }
    }
    0
}

/// The key of `object` in the frame's instance map as the finish job forms
/// it, with the pool index `pool`; `None` when the pool has no descriptor.
///
/// # Safety
/// `object` is 0 or an object the view's list names, laid out as `v` says,
/// in an image at `image`.
unsafe fn instance_key(v: &ViewItems, image: usize, object: usize, pool: usize) -> Option<u32> {
    if object == 0 {
        return Some(0x1FFFF);
    }
    // SAFETY: by the contract: the pools' table is the title's.
    unsafe {
        let descriptor: usize = global(image + v.pools + size_of::<u64>() * (pool & 0x1F));
        if descriptor == 0 {
            return None;
        }
        let base: usize = load(descriptor);
        let stride = load::<u32>(descriptor + v.pool_stride_at) as usize;
        let generations: usize = load(descriptor + v.pool_generations_at);
        if stride == 0 || generations == 0 || object < base {
            return None;
        }
        let index = ((object - base) / stride) as u32 & 0x1FFFF;
        let generation: u32 = load(generations + size_of::<u32>() * index as usize);
        Some(index | (pool as u32 & 0x1F) << 17 | (generation << 5) & 0xFFC0_0000)
    }
}

/// Murmur3 finalizer hash matching RAGE 9's instance-map SwissTable probe.
#[inline]
fn instance_map_hash(key: u32) -> u32 {
    let mut h = key ^ (key >> 16);
    h = h.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 13;
    h = h.wrapping_mul(0xC2B2_AE35);
    h ^= h >> 16;
    h
}

/// Whether the frame's instance map holds `key`, probed as its inserter
/// probes it (a group with an empty control byte `0x80` ends the search).
///
/// # Safety
/// The map's globals are the title's, as `v` says, in an image at `image`.
unsafe fn map_holds(v: &ViewItems, image: usize, key: u32) -> bool {
    // SAFETY: by the contract: the map's count and groups, each group read
    // only inside the count.
    unsafe {
        let groups_n = global::<u32>(image + v.map);
        let groups: usize = global(image + v.map + size_of::<u64>());
        if groups_n == 0 || groups == 0 || !groups_n.is_power_of_two() {
            return false;
        }
        let h = instance_map_hash(key);
        let tag = (h & 0x7F) as u8;
        let mut group = (h >> 7) & (groups_n - 1);
        for _ in 0..groups_n {
            let at = groups + v.map_group * group as usize;
            let mut empty = false;
            for i in 0..16 {
                let control: u8 = load(at + i);
                if control == tag && load::<u32>(at + 16 + 8 * i) == key {
                    return true;
                }
                empty |= control == 0x80;
            }
            if empty {
                return false;
            }
            group = (group + 1) & (groups_n - 1);
        }
        false
    }
}

/// How often the finish job was spared an object its map does not hold
/// (boat-freeze fix `a128ae1`).
static UNHELD: AtomicU64 = AtomicU64::new(0);

/// Calls the finish job `original` for `vis`, but first asks the frame's
/// instance map for every object of the view's list as the job will: the
/// job's own probe has no end, so one object the map does not hold keeps it
/// turning and the frame never begins (the stall reporter's "no frame
/// begun", then the title's watchdog; boat-freeze fix `a128ae1`). Such
/// entries are left out of the list the job reads (a list of our own, the
/// title's put back at the return).
///
/// # Safety
/// `vis` is the view the title passed to its finish job, at the job's entry.
unsafe fn without_unheld(vis: usize, original: extern "system" fn(usize) -> u64) -> u64 {
    let Some(&(ref t, image)) = TABLE.get() else {
        return original(vis);
    };
    let v = &t.view_items;
    if vis == 0 || v.map == 0 {
        return original(vis);
    }
    // SAFETY: the view the title passed and its list, which only its job
    // reads while it runs; the list's globals written back before the return.
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return original(vis);
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 || count == 0 || count > WALK_GUARD {
            return original(vis);
        }
        let unheld = |i: usize| -> Option<(usize, u32, usize)> {
            let entry = entries + v.entry * i;
            let entity: usize = load(entry + v.entry_entity_at);
            if entity != 0 && load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                return None;
            }
            let object: usize = load(entry + v.entry_object_at);
            let pool = if object == 0 { 0 } else { load::<u8>(object + v.pool_at) as usize };
            let key = instance_key(v, image, object, pool)?;
            (!map_holds(v, image, key)).then_some((object, key, pool))
        };
        let Some(first) = (0..count).find(|&i| unheld(i).is_some()) else {
            return original(vis);
        };
        // Eight-byte words, as aligned as the title's entries.
        let words = v.entry / size_of::<u64>();
        let mut kept: Vec<u64> = Vec::with_capacity(count * words);
        let mut left = 0;
        for i in 0..count {
            let entry = entries + v.entry * i;
            if i >= first
                && let Some((object, key, pool)) = unheld(i)
            {
                left += 1;
                let n = UNHELD.fetch_add(1, Ordering::Relaxed);
                if n < 32 || n.is_power_of_two() {
                    let entity: usize = load(entry + v.entry_entity_at);
                    let low = instance_key(v, image, object, pool & 0xF)
                        .is_some_and(|k| map_holds(v, image, k));
                    tracing::warn!(
                        "view finish: the frame's instance map does not hold the object of entry {i} of view \
                         {view}'s {count} (object {object:#x}, pool {pool}, key {key:#010x}, entity \
                         {entity:#x}, has an item: {}); held under pool {}: {low}; map {} groups, {} entries; \
                         left out so the finish job does not turn for ever (case {})",
                        view_item(t, entity, view as u32) != 0,
                        pool & 0xF,
                        global::<u32>(image + v.map),
                        global::<u32>(image + v.map + 4),
                        n + 1,
                    );
                }
                continue;
            }
            kept.extend_from_slice(std::slice::from_raw_parts(entry as *const u64, words));
        }
        let entries_at = (list + v.entries_at) as *mut usize;
        let count_at = (list + v.count_at) as *mut u32;
        entries_at.write_volatile(kept.as_ptr() as usize);
        count_at.write_volatile((count - left) as u32);
        let result = original(vis);
        entries_at.write_volatile(entries);
        count_at.write_volatile(count as u32);
        result
    }
}

/// In place of `frameheap_view_finish_fill_items(vis)` (`0x0003_1890`).
extern "system" fn view_finished(vis: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize) -> u64 = unsafe { original(VIEW_FINISH) };
    // SAFETY: the view the title passed, at the entry of its finish job.
    let result = unsafe { without_unheld(vis, original) };
    if !feed_on() {
        return result;
    }
    let Some((t, image)) = TABLE.get() else {
        return result;
    };
    if vis == 0 {
        return result;
    }
    let v = &t.view_items;
    // SAFETY: the view the title passed, alive at the return; its list of CPU-path instances.
    unsafe {
        let view = load::<i32>(vis + v.view_at);
        if view < 0 {
            return result;
        }
        let list = image + v.lists + v.list_stride * view as usize;
        let count = global::<u32>(list + v.count_at) as usize;
        let entries: usize = global(list + v.entries_at);
        if entries == 0 {
            return result;
        }
        // Consecutive entries of one entity are the rule: its item is told once.
        let (mut last, mut told) = (0, 0);
        for i in 0..count.min(WALK_GUARD) {
            let entity: usize = load(entries + v.entry * i + v.entry_entity_at);
            if entity == 0 || entity == last || load::<u8>(entity + v.skip_at) & v.skip_bit != 0 {
                continue;
            }
            last = entity;
            let item = view_item(t, entity, view as u32);
            if item == 0 || item == told {
                continue;
            }
            told = item;
            let record: usize = load(item + t.draw_record_at);
            if record == 0 {
                continue;
            }
            let bytes = load::<u32>(record + v.record_count_at) as usize * v.list_entry;
            for lod in 0..v.lods {
                let lod_list: usize = load(item + v.lod_lists_at + size_of::<u64>() * lod);
                if lod_list != 0 && bytes != 0 {
                    feed_written(lod_list, bytes, HeapEventKind::InstanceLists);
                }
            }
        }
        if count > WALK_GUARD {
            seen(WALK_STOPPED, 1);
        }
    }
    result
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// Ordered list of the 17 production detours (exact upstream order: enqueues
/// and discard first, flip before writeback, view_finish with `without_unheld`
/// last).
fn production_detours(e: &HeapEvents) -> [(&'static str, &HookFn, usize, usize); 17] {
    [
        (e.enqueue_lists.name, &e.enqueue_lists, enqueueing_lists as *const () as usize, ENQUEUE_LISTS),
        (e.enqueue_batch.name, &e.enqueue_batch, enqueueing_batch as *const () as usize, ENQUEUE_BATCH),
        (e.discard_batch.name, &e.discard_batch, discarding as *const () as usize, DISCARD_BATCH),
        (e.kick.name, &e.kick, kicking as *const () as usize, KICK),
        (e.end_phase_submit.name, &e.end_phase_submit, phase_submitting as *const () as usize, END_PHASE_SUBMIT),
        (e.kick_async.name, &e.kick_async, kicking_async as *const () as usize, KICK_ASYNC),
        (e.flip.name, &e.flip, flipping as *const () as usize, FLIP),
        (e.writeback.name, &e.writeback, written_back as *const () as usize, WRITEBACK),
        (e.material_create.name, &e.material_create, material_created as *const () as usize, MATERIAL_CREATE),
        (e.material_set_param.name, &e.material_set_param, material_param_set as *const () as usize, MATERIAL_SET_PARAM),
        (e.material_copy_param.name, &e.material_copy_param, material_param_copied as *const () as usize, MATERIAL_COPY_PARAM),
        (e.material_set_texture.name, &e.material_set_texture, material_texture_set as *const () as usize, MATERIAL_SET_TEXTURE),
        (e.material_rebuild_textures.name, &e.material_rebuild_textures, material_textures_rebuilt as *const () as usize, MATERIAL_REBUILD_TEXTURES),
        (e.material_bind.name, &e.material_bind, material_binding as *const () as usize, MATERIAL_BIND),
        (e.record_rebuild.name, &e.record_rebuild, record_rebuilt as *const () as usize, RECORD_REBUILD),
        (e.drawpacket_build.name, &e.drawpacket_build, drawpacket_built as *const () as usize, DRAWPACKET_BUILD),
        (e.view_finish.name, &e.view_finish, view_finished as *const () as usize, VIEW_FINISH),
    ]
}

/// Detours the title's 17 graphics-heap announcements + `without_unheld`
/// (`0x0003_1890`) in the mapped image `[base, base + size)` when
/// `VICTORY_LS_HEAPFEED=1` is active. Strict no-op when `VICTORY_LS_HEAPFEED`
/// is OFF.
///
/// Calls `(callbacks.hooked)()` ONLY when ALL 17 production hooks succeed;
/// otherwise leaves the feed disarmed so buffers fall back safely to standard
/// host copies.
///
/// # Safety
/// `base..base + size` must be the mapped retail title image and no title
/// thread may be executing yet (single-threaded startup).
pub unsafe fn install(
    table: Option<&'static HeapEvents>,
    base: usize,
    size: usize,
    callbacks: S3Callbacks,
) -> InstallReport {
    let mut report = InstallReport::default();
    if !larp_bus::ls_heapfeed_on() {
        return report;
    }
    let Some(events) = table else {
        tracing::error!(
            "ls_heap_events: no S3 hook table for this executable build; graphics heap will not be fed"
        );
        return report;
    };
    let _ = CALLBACKS.set(callbacks);
    let _ = TABLE.set((*events, base));

    let detours = production_detours(events);
    for (name, f, hook, row) in detours {
        if f.rva + f.entry.len() > size {
            tracing::error!(
                name,
                rva = format_args!("{:#x}", f.rva),
                image_size = format_args!("{size:#x}"),
                "ls_heap_events: hook RVA out of image bounds; aborting S3 heapfeed"
            );
            report.hooks_failed += 1;
            return report;
        }
        if crate::ls_buf_hooks::is_rva_claimed(f.rva)
            || crate::rage_hook::is_rva_hooked_in_registry(f.rva)
        {
            tracing::error!(
                name,
                rva = format_args!("{:#x}", f.rva),
                "ls_heap_events: RVA already hooked by another subsystem (double-hook prevented); aborting S3 heapfeed"
            );
            report.hooks_failed += 1;
            return report;
        }
        // SAFETY: `[base + f.rva .. + f.entry.len()]` is inside the mapped image.
        let found = unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
        // SAFETY: exact verified retail 1.0.2.1 build, single-threaded startup.
        match unsafe { crate::detour::detour(base + f.rva, f.entry, f.rip_relative, hook, &ORIGINALS[row]) } {
            Ok(()) => {
                report.hooks_installed += 1;
                tracing::info!(
                    name,
                    rva = format_args!("{:#x}", f.rva),
                    "ls_heap_events: installed detour"
                );
            }
            Err(e) => {
                report.hooks_failed += 1;
                tracing::error!(
                    name,
                    rva = format_args!("{:#x}", f.rva),
                    expected = %hex_bytes(f.entry),
                    found = %hex_bytes(found),
                    error = %e,
                    "ls_heap_events: detour failed; remaining hooks skipped and graphics heap will not be fed"
                );
                return report;
            }
        }
    }

    // Diagnostics-only 18th hook: hit records' builder (`0x04EE_0570`).
    #[cfg(feature = "diagnostics")]
    {
        let f = &events.hit_record;
        if f.rva + f.entry.len() <= size
            && !crate::ls_buf_hooks::is_rva_claimed(f.rva)
            && !crate::rage_hook::is_rva_hooked_in_registry(f.rva)
        {
            let found =
                unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) };
            match unsafe {
                crate::detour::detour(
                    base + f.rva,
                    f.entry,
                    f.rip_relative,
                    hit_record_built as *const () as usize,
                    &ORIGINALS[HIT_RECORD],
                )
            } {
                Ok(()) => {
                    report.hit_record_installed = true;
                    tracing::info!(
                        name = f.name,
                        rva = format_args!("{:#x}", f.rva),
                        "ls_heap_events: installed diagnostics detour"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        name = f.name,
                        rva = format_args!("{:#x}", f.rva),
                        expected = %hex_bytes(f.entry),
                        found = %hex_bytes(found),
                        error = %e,
                        "ls_heap_events: diagnostics hit_record detour failed (non-fatal)"
                    );
                }
            }
        }
    }

    (callbacks.hooked)();
    report.heapfeed_hooked = true;
    if larp_bus::take_ls_heapfeed_startup_log() {
        tracing::info!(
            hooks = report.hooks_installed,
            without_unheld_rva = format_args!("{:#x}", events.view_finish.rva),
            arena_mb = 16usize,
            own_buf_threshold_mb = 4usize,
            "VICTORY_LS_HEAPFEED on: graphics heap as one card buffer fed by {} title announcements over COPY queue + without_unheld ({:#x}) (16 MiB staging arenas, zero GetWriteWatch, zero submit memcpy, zero compare/copy-back)",
            report.hooks_installed,
            events.view_finish.rva,
        );
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use victory_core::ls_heap_events::{
        FrameHeapGlobals, MaterialInstances, RecordPool, TransientPages,
    };

    fn test_table() -> HeapEvents {
        HeapEvents {
            blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
            writeback: HookFn { name: "xmem_cache_writeback_range", rva: 0x04E4_B670, entry: &[0x48, 0x8D, 0x44, 0x0A, 0xFF], rip_relative: &[] },
            flip: HookFn { name: "frameheap_flip", rva: 0x0267_84B0, entry: &[0x0F, 0xB6, 0x05, 0x4D, 0x5E, 0x13, 0x05], rip_relative: &[3] },
            enqueue_lists: HookFn { name: "frame_gpuqueue_enqueue_lists", rva: 0x002A_42D0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            enqueue_batch: HookFn { name: "frame_gpuqueue_enqueue_batch", rva: 0x0060_7530, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            discard_batch: HookFn { name: "frame_gpuqueue_discard_batch_items_q", rva: 0x001F_6130, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            kick: HookFn { name: "gctx_kick_q", rva: 0x0005_7300, entry: &[0x41, 0x57, 0x41, 0x56, 0x56], rip_relative: &[] },
            kick_async: HookFn { name: "cctx_kick_async_q", rva: 0x0009_4460, entry: &[0x41, 0x57, 0x41, 0x56, 0x56], rip_relative: &[] },
            end_phase_submit: HookFn { name: "gctx_end_phase_submit", rva: 0x0006_0780, entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] },
            material_create: HookFn { name: "gbuf_material_cb_instances_create_q", rva: 0x04F9_66A0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            material_set_param: HookFn { name: "gbuf_material_set_cb_param_q", rva: 0x04F9_6890, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            material_copy_param: HookFn { name: "gbuf_material_copy_param_q", rva: 0x0128_08C0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54], rip_relative: &[] },
            material_set_texture: HookFn { name: "gbuf_material_set_texture_index_q", rva: 0x04F6_69B0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54], rip_relative: &[] },
            material_rebuild_textures: HookFn { name: "gbuf_material_rebuild_texture_indices_q", rva: 0x0249_A790, entry: &[0x55, 0x41, 0x57, 0x41, 0x56], rip_relative: &[] },
            material_bind: HookFn { name: "gbuf_material_bind_instances_q", rva: 0x04DA_8BD0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            hit_record: HookFn { name: "hit_record_builder (sub_144EE0570)", rva: 0x04EE_0570, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            hit_table_at: 64,
            record_rebuild: HookFn { name: "gpupool_record48_rebuild_q", rva: 0x04F3_F640, entry: &[0x41, 0x56, 0x56, 0x57, 0x53], rip_relative: &[] },
            drawpacket_build: HookFn { name: "drawpacket_build", rva: 0x035A_3B80, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            view_finish: HookFn { name: "frameheap_view_finish_fill_items", rva: 0x0003_1890, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
            view_items: ViewItems {
                view_at: 0x184, lists: 0x0856_3F08, list_stride: 16, count_at: 4, entries_at: 8,
                entry: 24, entry_entity_at: 8, skip_at: 0x33C, skip_bit: 4, item_count_at: 0x2B0,
                items_at: 0x160, items_most: 23, item_key_at: 0xA0, view_shift: 25, sub_shift: 23,
                sub_mask: 3, lod_lists_at: 0x28, lods: 4, list_entry: 4, record_count_at: 32,
                map: 0x0876_FC48, map_group: 0x90, entry_object_at: 0, pool_at: 0x30,
                pools: 0x0ABB_E7C0, pool_stride_at: 8, pool_generations_at: 0x28,
            },
            frame_heaps: FrameHeapGlobals {
                base: 0x077A_E310, state: 0x077A_E340, buffers: 0x077A_E1D0, buffer_stride: 0x18,
                buffer_slots: 3, sizes: 0x077A_E260, counts: 0x077A_E280, written_back: [1, 2, 3],
                cards: [4], gpupool: 0x077A_E390, gpupool_size: 0x077A_E398,
            },
            transient: TransientPages {
                pool_base: 0x075D_F1B8, pool_size: 0x075D_F1D0, page_count: 0x075D_F1C8,
                page_size: 0x075D_F1CC, batch_entries_at: 0x58, entry_next_at: 0x70,
                entry_freed_at: 0x68, page_next_at: 0x38, page_memory_at: 0x10,
                entry_taken_at: 0x60, page_next_taken_at: 0x30, page_at: 0x88, cursor_at: 0x90,
                left_at: 0x98, trim: 0x80, context_cmdbuf_at: 0x1_2780, submit_flag_at: 0xC,
                submit_flag: 1,
            },
            materials: MaterialInstances {
                handles_at: 0x30, handle: 16, stamp_at: 8, block_count_at: 0, block_sizes_at: 24,
                params_at: 80, param_stride: 16, param_block_at: 8, param_kind_at: 12,
                param_constant: 3, table_slots_at: 3325, table_slot: 4, view_index_base: 0x0A94_3AA8,
                bind_root_at: 0, bind_view_at: 1, bind_textures_at: 2, no_root_constant: 0xFF,
            },
            record_pool: RecordPool {
                rebuild_at: 16, index_mask: 0x3F_FFFF, pool: 0x08F2_37C8,
                records_at: 16, stride_at: 32, record: 48,
            },
            draw_record_at: 0x60,
            draw_record: 92,
        }
    }

    #[test]
    fn heap_events_trimmed_and_pool_mark() {
        let t = test_table();
        assert_eq!(t.transient.trim, 0x80);

        // Aligned cursor: trim is 0.
        let s = PageState { record: 1, memory: 0x1000, cursor: 0x1100, left: 0x100 };
        assert_eq!(trimmed(&t, s), 0x1100);

        // Unaligned cursor with sufficient `left`: lowers to 0x80 boundary.
        let s = PageState { record: 1, memory: 0x1000, cursor: 0x1134, left: 0x134 };
        assert_eq!(trimmed(&t, s), 0x1100);

        // Unaligned cursor where `left` < cursor % 0x80: lowers only by `left`.
        let s = PageState { record: 1, memory: 0x1000, cursor: 0x1134, left: 0x10 };
        assert_eq!(trimmed(&t, s), 0x1124);

        // Pool::mark alignment and bounds checks.
        let pool = Pool {
            base: 0x2000_0000,
            page: 0x10000,
            marks: (0..4).map(|_| AtomicUsize::new(0)).collect(),
        };
        assert!(pool.mark(0x1FFF_0000).is_none()); // below base
        assert!(pool.mark(0x2000_0001).is_none()); // misaligned
        assert!(pool.mark(0x2004_0000).is_none()); // out of bounds (page 4)
        let m2 = pool.mark(0x2002_0000).expect("page 2 in pool");
        m2.store(0x2002_3400, Ordering::Release);
        assert_eq!(pool.mark(0x2002_0000).unwrap().load(Ordering::Acquire), 0x2002_3400);
    }

    #[test]
    fn heap_events_instance_key_and_map_holds_swisstable() {
        // Synthetic memory layout representing the image globals & SwissTable groups.
        // We use `image = 0` and place offsets as actual addresses in our test buffers.
        let mut generations: [u32; 8] = [0, 0, 0, 0x15, 0, 0, 0, 0];
        let obj_base: usize = 0x5000_0000;
        let stride: u32 = 0x40;
        let obj_index: usize = 3;
        let obj_addr = obj_base + obj_index * stride as usize;
        let pool_idx: usize = 5;

        // Pool descriptor: +0 base (usize), +8 stride (u32), +0x28 generations (*u32).
        let mut desc = [0u64; 8];
        desc[0] = obj_base as u64;
        desc[1] = stride as u64;
        desc[5] = generations.as_mut_ptr() as u64; // 5 * 8 = 0x28

        let mut pools = [0usize; 32];
        pools[pool_idx] = desc.as_ptr() as usize;

        // SwissTable with 4 groups (power of two), each 0x90 bytes:
        // 16 control bytes (0x80 = empty) + 16 * 8-byte slots (u32 key at +0).
        const GROUPS: usize = 4;
        const GROUP_BYTES: usize = 0x90;
        let mut table_mem = vec![0u8; GROUPS * GROUP_BYTES];
        // Initialize all control bytes to 0x80 (empty).
        for g in 0..GROUPS {
            for i in 0..16 {
                table_mem[g * GROUP_BYTES + i] = 0x80;
            }
        }

        // Map header at `map_hdr`: +0 groups_n (u32), +4 entries (u32), +8 groups ptr (usize).
        let mut map_hdr = [0u64; 2];
        map_hdr[0] = GROUPS as u64; // low u32 = groups_n = 4
        map_hdr[1] = table_mem.as_ptr() as u64;

        let mut v = test_table().view_items;
        v.pools = pools.as_ptr() as usize;
        v.map = map_hdr.as_ptr() as usize;
        v.map_group = GROUP_BYTES;

        // Null object always yields sentinel key 0x1FFFF.
        assert_eq!(unsafe { instance_key(&v, 0, 0, 0) }, Some(0x1FFFF));

        // Real object computes exact RAGE 9 key: index | (pool << 17) | ((gen << 5) & 0xFFC0_0000).
        let key = unsafe { instance_key(&v, 0, obj_addr, pool_idx) }.expect("valid key");
        let expected_key = (obj_index as u32)
            | ((pool_idx as u32) << 17)
            | ((0x15u32 << 5) & 0xFFC0_0000);
        assert_eq!(key, expected_key);

        // Empty table: key is absent (stops immediately on 0x80 empty control byte).
        assert!(!unsafe { map_holds(&v, 0, key) });

        // Insert key into its home group with a tag collision in slot 0 and true key in slot 2.
        let h = instance_map_hash(key);
        let tag = (h & 0x7F) as u8;
        let home = ((h >> 7) & (GROUPS as u32 - 1)) as usize;
        let base_off = home * GROUP_BYTES;
        table_mem[base_off] = tag;
        table_mem[base_off + 16..base_off + 20].copy_from_slice(&(key ^ 1).to_le_bytes());
        table_mem[base_off + 2] = tag;
        table_mem[base_off + 16 + 16..base_off + 16 + 20].copy_from_slice(&key.to_le_bytes());
        assert!(unsafe { map_holds(&v, 0, key) });
        assert!(!unsafe { map_holds(&v, 0, key ^ 0x55) });

        // Test wrap-around probe: fill home group with non-empty (0xFE deleted) and place key in (home+1)%4.
        for i in 0..16 {
            table_mem[base_off + i] = 0xFE;
        }
        let next_group = (home + 1) % GROUPS;
        let next_off = next_group * GROUP_BYTES;
        table_mem[next_off + 7] = tag;
        table_mem[next_off + 16 + 7 * 8..next_off + 16 + 7 * 8 + 4]
            .copy_from_slice(&key.to_le_bytes());
        assert!(unsafe { map_holds(&v, 0, key) });
    }

    #[test]
    fn heap_events_table_has_17_unique_rvas_and_zero_overlap_with_s2_and_s13() {
        let t = test_table();
        let detours = production_detours(&t);
        assert_eq!(detours.len(), 17);

        let mut s3_rvas = HashSet::new();
        for (name, f, _, _) in detours {
            assert!(
                s3_rvas.insert(f.rva),
                "duplicate S3 heap_events RVA {:#x} ({name})",
                f.rva
            );
            assert!(
                (5..=19).contains(&f.entry.len()),
                "invalid prologue length {} for {name}",
                f.entry.len()
            );
        }
        // Diagnostics 18th hook must also be unique.
        assert!(
            s3_rvas.insert(t.hit_record.rva),
            "hit_record RVA collides with a production S3 hook"
        );
        // Verify `without_unheld` (`frameheap_view_finish_fill_items`) is at 0x0003_1890.
        assert_eq!(t.view_finish.rva, 0x0003_1890);
        // Verify `flip` has RIP-relative relocation at offset 3.
        assert_eq!(t.flip.rva, 0x0267_84B0);
        assert_eq!(t.flip.rip_relative, &[3]);

        // Zero overlap with all 16 S2 (`ls_buf_hooks`) RVAs.
        let s2_rvas: [usize; 16] = [
            0x0006_DC20, // gbuf_create_resource
            0x04FA_FDB0, // gbuf_release
            0x04FA_FE10, // gbuf_release_parts
            0x0249_59D0, // gbuf_ring_fill
            0x0512_1690, // tex_lock
            0x04E8_ABE0, // tex_unlock
            0x05D1_58A0, // taken_rings[0]
            0x0022_C990, // taken_rings[1]
            0x015E_1170, // taken_rings[2]
            0x00CB_C970, // taken_rings[3]
            0x00CB_BFE0, // object_rings[0]
            0x0512_1550, // gbuf_ring_lock_write
            0x04F8_0240, // gctx_set_root_srv
            0x0248_FF90, // cctx_set_root_srv
            0x0221_A620, // wc_heap_alloc
            0x053E_A000, // wc_heap_free
        ];
        for rva in s2_rvas {
            assert!(
                !s3_rvas.contains(&rva),
                "S3 heap_events collides with S2 ls_buf_hooks RVA {rva:#x}"
            );
        }

        // Zero overlap with S13 (`ls_fixes`) RVAs.
        let s13_rvas = [
            crate::ls_fixes::RVA_SLOT_ENSURE,
            crate::ls_fixes::AUDIO_MIX_UNLOCK_1021.rva,
            crate::ls_fixes::AUDIO_MIX_UNLOCK_1021.no_output_rva,
            0x0200_E050usize, // rain_height_range::prepare
            0x0359_DEFDusize, // rain_height_range::reads[0]
            0x0359_DF10usize, // rain_height_range::reads[1]
        ];
        for rva in s13_rvas {
            assert!(
                !s3_rvas.contains(&rva),
                "S3 heap_events collides with S13 ls_fixes RVA {rva:#x}"
            );
        }
    }

    #[test]
    fn heap_events_install_is_noop_when_flag_off() {
        if std::env::var_os("VICTORY_LS_HEAPFEED").is_some() {
            return;
        }
        fn noop() {}
        fn noop_bool() -> bool { false }
        fn noop_written(_: usize, _: usize, _: HeapEventKind) {}
        fn noop_cards(_: &[(usize, usize)]) {}
        fn noop_regions(_: &[HeapRegion]) {}
        fn noop_tp(_: (usize, usize)) {}
        let report = unsafe {
            install(
                None,
                0,
                0,
                S3Callbacks {
                    hooked: noop,
                    on: noop_bool,
                    written: noop_written,
                    cards_own: noop_cards,
                    regions: noop_regions,
                    transient_pool: noop_tp,
                    flipped: noop,
                },
            )
        };
        assert_eq!(report, InstallReport::default());
    }
}
