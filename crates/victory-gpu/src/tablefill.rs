//! Descriptor tables as the title describes them: what a table bound by
//! address holds, told where the title makes it.
//!
//! The title's unit is the fill. A flush that needs a table allocates it in
//! the context's transient page, fills it whole in one call
//! (`descriptor_table_fill`, `cctx_descriptor_table_fill_impl`: the table's
//! address and its layout) and binds it in the same call, on the same
//! thread. Nothing writes the table after the fill, and a table bound again
//! with no fill is the same table: the title forgets its cached tables at
//! every list begin and kick.
//! The front end detours both fill functions; after the
//! title's own fill each leaves a note for its thread ([`filled`]), which
//! the bind call of that very address takes ([`noted`]).
//!
//! The persistent tables of the title's global blocks are bound by address
//! with no fill before the bind. Each is a table object made once at the
//! title's init with its address and its layout (the same layout type), and
//! the objects stand in one array of the title's, read here once the title
//! has made them ([`persistent`]). Their entries are written only through
//! the device's `CopyDescriptorsSimple` (`crate::descriptor::copy_simple`),
//! which tells each write here ([`written`]): a table's count of writes is
//! what a list built from it stands under.
//!
//! A bind call's address is so described in one of two ways or not at all
//! ([`Described`]); the lists made from a description are `crate::draw`'s
//! (`State::table_lists`), which drops a draw that reads a table nothing
//! described: there is no derivation from title memory to fall back on.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, Once, OnceLock};

/// What describes a table bound by address.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Described {
    /// Nothing: not the table of the thread's last fill, not a persistent
    /// table.
    #[default]
    None,
    /// The table of a fill, with the layout the fill was given (title data,
    /// `rage_desc_table_layout`).
    Transient(u64),
    /// Persistent table `i` of the title's array.
    Persistent(u32),
}

/// An entry's class in a layout: its run of words (shader resource views,
/// unordered access views, constant buffer views), in the order the title
/// lays them out. An entry of [`entries`] is its index in the table with
/// the class at [`CLASS_SHIFT`].
pub(crate) const SRV: u32 = 0;
pub(crate) const UAV: u32 = 1;
pub(crate) const CBV: u32 = 2;
pub(crate) const CLASS_SHIFT: u32 = 16;
/// The entry's index in the table.
pub(crate) const INDEX: u32 = 0xFFFF;

thread_local! {
    /// The thread's last fill no bind has taken: the table's address and
    /// its layout (0: none).
    static NOTE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// Registers the Group 11 callback bridge with `victory-core::larp_bus` when
/// `VICTORY_LS_STAGE=1`. Idempotent and zero-cost when OFF.
pub(crate) fn init() {
    if !victory_core::larp_bus::ls_stage_on() {
        return;
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        victory_core::larp_bus::register_table_fill_callback(filled);
        if let Some((array, count, made, layout_at, table_at)) =
            victory_core::larp_bus::persistent_tables_v2()
        {
            persistent_tables(array, count, made, layout_at, table_at);
        }
    });
}

/// The title has filled the table at `table` (its CPU address, which is the
/// address its bind passes: the layer's heaps have one address for the CPU
/// and the GPU) whole, as `layout` lays it out. Called by the front end's
/// detour of each fill function after the function returned, on the thread
/// that filled; a fill with no bind after it (a table of no slots on a
/// compute flush) leaves a note the next fill replaces.
///
/// The transient fill reads the shader resource views' words by the count
/// at +11 and the unordered access views' by +13; the persistent tables'
/// writer adds +10 and +12 to those runs. A transient layout with either
/// set would be read in the wrong words by the title's own fill: counted,
/// and the first said.
pub fn filled(table: u64, layout: u64) {
    add(N::Fills, 1);
    if layout != 0 {
        // SAFETY: the layout the title's fill has just read, title data.
        let [a, b] =
            unsafe { [((layout + 10) as *const u8).read(), ((layout + 12) as *const u8).read()] };
        if a | b != 0 {
            add(N::OddLayouts, 1);
            static ONCE: Once = Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    layout = format_args!("{layout:#x}"),
                    table = format_args!("{table:#x}"),
                    "descriptor tables: a transient table's layout has bytes +10 or +12 set, which its fill does not read \
                     (said once; counted)"
                )
            });
        }
    }
    NOTE.set((table, layout));
}

/// The layout of the calling thread's last fill, if it filled the table at
/// `table`, which the thread binds now: the note is taken. A table with a
/// note is a table just filled, whatever was bound at its address before.
pub(crate) fn noted(table: u64) -> Option<u64> {
    let (at, layout) = NOTE.get();
    (at == table && layout != 0).then(|| {
        NOTE.set((0, 0));
        layout
    })
}

/// What describes `table`, bound with no fill of the calling thread's
/// before it: the persistent table at that address, else nothing.
pub(crate) fn unfilled(table: u64) -> Described {
    persistent()
        .and_then(|p| p.at(table))
        .map_or(Described::None, Described::Persistent)
}

/// Decodes `rage_desc_table_layout` at `layout` (`persistent`: include bytes
/// +10 and +12 in SRV/UAV counts) into `out` (`k | class << CLASS_SHIFT`),
/// returning the table's slot count. Entries with `k >= count` are skipped
/// (warned once).
pub(crate) fn decode_layout_entries(
    layout: u64,
    persistent: bool,
    out: &mut Vec<u32>,
) -> Option<u32> {
    if layout == 0 {
        return None;
    }
    let byte = |at: u64| -> u32 {
        // SAFETY: a layout the title's fill or table object names, title
        // data that lives as long as the program or the object using it.
        u32::from(unsafe { ((layout + at) as *const u8).read() })
    };
    // SAFETY: as above, its slot count.
    let count = u32::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
    // The runs as the title's code that fills such a table reads them.
    let runs = if persistent {
        [(SRV, byte(10) + byte(11)), (UAV, byte(12) + byte(13)), (CBV, byte(15))]
    } else {
        [(SRV, byte(11)), (UAV, byte(13)), (CBV, byte(15))]
    };
    let mut at = layout + 24;
    out.reserve(runs.iter().map(|r| r.1 as usize).sum());
    for (class, n) in runs {
        for _ in 0..n {
            // SAFETY: as above, the layout's words.
            let word = unsafe { (at as *const u32).read_unaligned() };
            at += 4;
            let k = word >> 16 & 0x3FF;
            if k >= count {
                static OOB_COUNT: AtomicU64 = AtomicU64::new(0);
                let prev = OOB_COUNT.fetch_add(1, Relaxed);
                if prev == 0 {
                    tracing::warn!(
                        layout = format_args!("{layout:#x}"),
                        k,
                        count,
                        "descriptor tables: a layout names an entry past the table's size; left out (said once)"
                    );
                }
                continue;
            }
            out.push(k | class << CLASS_SHIFT);
        }
    }
    Some(count)
}

/// The size in slots of the table `described` describes, with its entries
/// put into `out` (each its index in the table, its class at
/// [`CLASS_SHIFT`]), read from its layout now. None for no description or
/// no layout. An entry at or past the table's size is left out (said once).
pub(crate) fn entries(described: Described, out: &mut Vec<u32>) -> Option<u32> {
    let (layout, persistent) = match described {
        Described::None => return None,
        Described::Transient(layout) => (layout, false),
        Described::Persistent(i) => (*persistent()?.layouts.get(i as usize)?, true),
    };
    decode_layout_entries(layout, persistent, out)
}

/// The front end's place of the title's array of persistent table objects
/// ([`persistent_tables`]): the array's address, its count, the address of
/// the byte that says they are made, and in an object the offsets of the
/// layout pointer and of the table's address.
static OBJECTS: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];

/// Where the title keeps its persistent tables: `count` pointers from
/// `array` to table objects, each with its layout pointer at `layout_at`
/// (the low two bits the table's root index) and its table's address at
/// `table_at`; an object is null for a block that has no layout. The title
/// makes them all in one call at its init and then sets the byte at `made`:
/// the array is read once that byte is set. Called by the front end before
/// the title runs.
pub fn persistent_tables(
    array: usize,
    count: usize,
    made: usize,
    layout_at: usize,
    table_at: usize,
) {
    for (slot, value) in OBJECTS.iter().zip([array, count, made, layout_at, table_at]) {
        slot.store(value, Relaxed);
    }
}

/// One persistent table.
struct Table {
    start: u64,
    end: u64,
    index: u32,
}

/// The persistent tables, by address, and by its index in the title's
/// array each one's layout (0: no table there) and count of writes.
struct Persistent {
    tables: Vec<Table>,
    layouts: Box<[u64]>,
    writes: Box<[AtomicU64]>,
    /// The first table's start and the last one's end.
    low: u64,
    high: u64,
}

impl Persistent {
    /// Builds [`Persistent`] by dereferencing the pointer array `[array .. array + 8*count)`
    /// once the byte at `made` is non-zero.
    ///
    /// Fixes the legacy P1-A `lookup_persistent` bug: `g_desc_global_tables`
    /// (`0x0765_0d90`) is an array of pointers to table objects, NOT an array of
    /// raw table addresses (`layout = *(obj + layout_at) & !3`, `start = *(obj + table_at)`).
    fn read_from_objects(
        array: usize,
        count: usize,
        made: usize,
        layout_at: usize,
        table_at: usize,
    ) -> Option<Self> {
        // SAFETY: a byte of the title's image (or test buffer), which the front end placed.
        if array == 0 || count == 0 || made == 0 || unsafe { (made as *const u8).read_volatile() } == 0 {
            return None;
        }
        let mut tables = Vec::with_capacity(count);
        let mut layouts = vec![0u64; count].into_boxed_slice();
        for i in 0..count {
            // SAFETY: the title's array of `count` pointers, in its image.
            let object = unsafe { ((array + 8 * i) as *const usize).read_volatile() };
            if object == 0 {
                continue;
            }
            // SAFETY: a table object the title made, which lives until its shutdown.
            let (layout, start) = unsafe {
                (
                    ((object + layout_at) as *const u64).read() & !3,
                    ((object + table_at) as *const u64).read(),
                )
            };
            if layout == 0 || start == 0 {
                continue;
            }
            // SAFETY: the object's layout, title data.
            let slots = u64::from(unsafe { ((layout + 8) as *const u16).read_unaligned() });
            layouts[i] = layout;
            tables.push(Table {
                start,
                end: start + 32 * slots,
                index: i as u32,
            });
        }
        tables.sort_by_key(|t| t.start);
        let (low, high) = (
            tables.first().map_or(0, |t| t.start),
            tables.iter().map(|t| t.end).max().unwrap_or(0),
        );
        let writes = (0..count).map(|_| AtomicU64::new(0)).collect();
        Some(Self {
            tables,
            layouts,
            writes,
            low,
            high,
        })
    }

    /// The index of the table that begins at `table`.
    fn at(&self, table: u64) -> Option<u32> {
        let i = self.tables.partition_point(|t| t.start < table);
        self.tables
            .get(i)
            .filter(|t| t.start == table)
            .map(|t| t.index)
    }

    /// Increments the write counter for every persistent table overlapping `[dst, dst + len)`.
    fn note_written(&self, dst: u64, len: u64) {
        let end = dst.saturating_add(len);
        if end <= self.low || dst >= self.high {
            return;
        }
        // Tables are disjoint: from the last that begins at or before `dst`.
        let from = self.tables.partition_point(|t| t.start <= dst).saturating_sub(1);
        for t in self.tables[from..].iter().take_while(|t| t.start < end) {
            if t.end > dst {
                self.writes[t.index as usize].fetch_add(1, Relaxed);
            }
        }
    }
}

static PERSISTENT: OnceLock<Persistent> = OnceLock::new();

/// The persistent tables, read from the title's array once the title has
/// made its objects; none before (or without the front end's place of it).
fn persistent() -> Option<&'static Persistent> {
    if let Some(p) = PERSISTENT.get() {
        return Some(p);
    }
    let mut params = OBJECTS.each_ref().map(|a| a.load(Relaxed));
    if params[0] == 0
        && let Some((array, count, made, layout_at, table_at)) =
            victory_core::larp_bus::persistent_tables_v2()
    {
        persistent_tables(array, count, made, layout_at, table_at);
        params = [array, count, made, layout_at, table_at];
    }
    let [array, count, made, layout_at, table_at] = params;
    let built = Persistent::read_from_objects(array, count, made, layout_at, table_at)?;
    let p = PERSISTENT.get_or_init(|| built);
    tracing::info!(
        tables = p.tables.len(),
        low = format_args!("{:#x}", p.low),
        high = format_args!("{:#x}", p.high),
        "descriptor tables: persistent tables read from g_desc_global_tables pointer array"
    );
    Some(p)
}

/// The count of writes into persistent table `i` so far.
pub(crate) fn writes(i: u32) -> u64 {
    PERSISTENT
        .get()
        .and_then(|p| p.writes.get(i as usize))
        .map_or(0, |w| w.load(Relaxed))
}

/// The device wrote the view descriptors `[dst, dst + len)` (bytes): each
/// persistent table it meets has its count of writes moved.
pub(crate) fn written(dst: u64, len: u64) {
    let Some(p) = PERSISTENT.get() else {
        return;
    };
    p.note_written(dst, len);
}

/// What is counted of tables' lists, since the start.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum N {
    /// Fills noted ([`filled`]).
    Fills,
    /// Lists built, of transient and of persistent tables, and the entries
    /// in them.
    BuiltTransient,
    BuiltPersistent,
    Entries,
    /// Of those entries, the ones named by their bytes' place in the heap
    /// view (`crate::draw`'s `bytes_word`); and the views made of such
    /// bytes at a bind, for a stage whose program takes the entry's word as
    /// a slot alone, and those of them for a program that takes every entry
    /// of the table so (a replacement shader, a table reached at a place
    /// the code computes).
    Bytes,
    ByteViews,
    ByteViewsEvery,
    /// Binds that found their table's list standing with nothing owed by
    /// the entries their stage reads, and of them those with no entry of
    /// the list owed (no entry read).
    Found,
    Skipped,
    /// Binds that made entries their stage reads readable, and those
    /// entries.
    Worked,
    WorkedEntries,
    /// Standing lists whose entries were taken again (a record's staged
    /// slot may have moved), whose entries' work became owed again (the
    /// host list's bits of buffer views or of texture views emptied), and
    /// whose entries of buffer objects' copies' work did (a write lock on
    /// an object opened).
    Retaken,
    Emptied,
    Opened,
    /// Lists copied forward into the scratch chunk a bind reads.
    Copied,
    /// Transient lists built from the list of the fill before at their
    /// root slot (`crate::draw`'s `State::stand`): those lists, the entries
    /// they carried from it, and the lists that kept its place (no word
    /// changed).
    Carries,
    Carried,
    CarriesInPlace,
    /// Diagnostics builds' check: carried entries
    /// whose word was found again as a build finds it, and those found
    /// another.
    #[cfg(feature = "diagnostics")]
    CarryCompared,
    #[cfg(feature = "diagnostics")]
    CarryDifferent,
    /// Of the carried words a build finds another for, not counted
    /// different: a slot of a set of views of per-frame memory that ended
    /// (the list's word shows the same view until the list ends).
    #[cfg(feature = "diagnostics")]
    CarrySetEnded,
    /// Root arguments at a bind (`crate::draw`'s `Sent`): tables, views and
    /// blocks of constants sent to the host list, and those not sent as the
    /// list had them.
    RootTables,
    RootTablesSame,
    RootViews,
    RootViewsSame,
    RootConstants,
    RootConstantsSame,
    /// Draws and dispatches dropped for a table nothing described.
    Dropped,
    /// Fills whose layout has +10 or +12 set.
    OddLayouts,
}

const COUNTS: usize = N::OddLayouts as usize + 1;

static TOTAL: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// A thread's counts not yet in [`TOTAL`], and how many were added since
/// they last went there.
struct Local {
    counts: [Cell<u64>; COUNTS],
    adds: Cell<u32>,
}

thread_local! {
    static LOCAL: Local = const { Local { counts: [const { Cell::new(0) }; COUNTS], adds: Cell::new(0) } };
}

/// A thread's counts go to the total after this many additions.
const TOGETHER: u32 = 256;

/// Counts `by` of `n`. The recording threads count at every bind of every
/// table, so each counts for itself and adds to the total [`TOGETHER`] at a
/// time (a report is short of what its threads still hold: under that many
/// additions each); and only where a report is printed (a diagnostics
/// build, or with `VICTORY_LS_STAGE=1`). What is rare and says a premise is
/// wrong is counted at once, always.
pub(crate) fn add(n: N, by: u64) {
    if matches!(n, N::Dropped | N::OddLayouts) {
        TOTAL[n as usize].fetch_add(by, Relaxed);
        return;
    }
    if !(cfg!(feature = "diagnostics") || victory_core::larp_bus::ls_stage_on()) {
        return;
    }
    LOCAL.with(|l| {
        let c = &l.counts[n as usize];
        c.set(c.get() + by);
        l.adds.set(l.adds.get() + 1);
        if l.adds.get() == TOGETHER {
            l.adds.set(0);
            for (total, mine) in TOTAL.iter().zip(&l.counts) {
                match mine.replace(0) {
                    0 => {}
                    v => {
                        total.fetch_add(v, Relaxed);
                    }
                }
            }
        }
    });
}

/// The counts since the last call with `seen`, per frame.
fn since(seen: &Mutex<[u64; COUNTS]>, frames: f64) -> [f64; COUNTS] {
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    std::array::from_fn(|i| {
        let now = TOTAL[i].load(Relaxed);
        let n = now.wrapping_sub(seen[i]);
        seen[i] = now;
        n as f64 / frames.max(1.0)
    })
}

/// The counts since the last call with `seen` (raw deltas, for 1 Hz `LS:STAGE` telemetry).
fn delta(seen: &Mutex<[u64; COUNTS]>) -> [u64; COUNTS] {
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    std::array::from_fn(|i| {
        let now = TOTAL[i].load(Relaxed);
        let n = now.wrapping_sub(seen[i]);
        seen[i] = now;
        n
    })
}

/// The counts as a report's text.
fn text(v: &[f64; COUNTS]) -> String {
    let at = |n: N| v[n as usize];
    format!(
        "{:.0} fills noted; lists built {:.0} of transient tables, {:.0} of persistent ones ({:.0} entries, {:.0} of \
         them views named by their bytes' place in the heap view; {:.1} views made of such bytes for a stage whose program \
         takes the entry as a slot alone, {:.1} of them for a program that takes every entry of the table so); binds of a standing list: {:.0} with nothing owed by the entries their stage reads ({:.0} of them with no entry of the \
         list owed: none read), {:.0} that made {:.0} entries readable; {:.0} standing lists taken again (a staged slot \
         may have moved), {:.0} with their entries' work owed again (bits emptied), {:.0} with their buffer objects' \
         entries' work owed again (a write lock on an object opened); {:.1} lists copied forward into a bind's scratch \
         chunk; {:.1} draws or dispatches dropped for a table nothing described; {:.1} fills whose layout has +10 or +12 \
         set; {:.0} transient lists built from the list of the fill before at their root slot, {:.0} entries carried \
         from it, {:.0} of those lists in its place (no word changed); root arguments at a bind, sent and not sent as \
         the host list had them: tables {:.0} and {:.0}, views {:.0} and {:.0}, blocks of constants {:.0} and {:.0}{}",
        at(N::Fills),
        at(N::BuiltTransient),
        at(N::BuiltPersistent),
        at(N::Entries),
        at(N::Bytes),
        at(N::ByteViews),
        at(N::ByteViewsEvery),
        at(N::Found),
        at(N::Skipped),
        at(N::Worked),
        at(N::WorkedEntries),
        at(N::Retaken),
        at(N::Emptied),
        at(N::Opened),
        at(N::Copied),
        at(N::Dropped),
        at(N::OddLayouts),
        at(N::Carries),
        at(N::Carried),
        at(N::CarriesInPlace),
        at(N::RootTables),
        at(N::RootTablesSame),
        at(N::RootViews),
        at(N::RootViewsSame),
        at(N::RootConstants),
        at(N::RootConstantsSame),
        carry_check_text(v),
    )
}

/// The check's counts, for [`text`].
fn carry_check_text(_v: &[f64; COUNTS]) -> String {
    #[cfg(feature = "diagnostics")]
    return format!(
        "; check: {:.0} carried words compared with the word a build finds, {:.3} different, {:.3} more a slot of \
         an ended set of views of per-frame memory",
        _v[N::CarryCompared as usize],
        _v[N::CarryDifferent as usize],
        _v[N::CarrySetEnded as usize],
    );
    #[cfg(not(feature = "diagnostics"))]
    String::new()
}

/// The diagnostics report's line (`crate::descriptor::host::drawstat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::debug!(
        "  descriptor tables from the title's fills per frame: {}",
        text(&since(&SEEN, frames))
    );
}

/// Periodic report per frame.
#[allow(dead_code)]
pub(crate) fn report(frames: f64) {
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    tracing::info!(
        "descriptor tables from the title's fills, per frame over {frames:.0} frames: {}",
        text(&since(&SEEN, frames))
    );
}

/// §10 1 Hz counter line for `diag_log::raw_line("LS:STAGE", ...)` when any S8
/// flag (`VICTORY_LS_STAGE`, `VICTORY_LS_BYTEVIEWS`, `VICTORY_LS_PERF_FLAGS`) is ON.
pub(crate) fn diag_line() -> Option<String> {
    let stage_on = victory_core::larp_bus::ls_stage_on();
    let bv_on = victory_core::larp_bus::ls_byteviews_on();
    let perf_on = victory_core::larp_bus::ls_perf_flags_on();
    if !stage_on && !bv_on && !perf_on {
        return None;
    }
    static SEEN: Mutex<[u64; COUNTS]> = Mutex::new([0; COUNTS]);
    let d = delta(&SEEN);
    let at = |n: N| d[n as usize];
    let bv = crate::byteviews::stats_delta();
    let hv = crate::halves::stats_snapshot();
    Some(format!(
        "fills={} built_tr={} built_ps={} entries={} bytes={} hits={} skip={} worked={} retaken={} carries={} in_place={} drop={} odd={} root_tbl={}/{} root_v={}/{} root_c={}/{} bv_off={} bv_el={} bv_4g_null={} bv_ref={} halves_prog={} halves_twins={} halves_unh={}",
        at(N::Fills),
        at(N::BuiltTransient),
        at(N::BuiltPersistent),
        at(N::Entries),
        at(N::Bytes),
        at(N::Found),
        at(N::Skipped),
        at(N::Worked),
        at(N::Retaken),
        at(N::Carries),
        at(N::CarriesInPlace),
        at(N::Dropped),
        at(N::OddLayouts),
        at(N::RootTables),
        at(N::RootTablesSame),
        at(N::RootViews),
        at(N::RootViewsSame),
        at(N::RootConstants),
        at(N::RootConstantsSame),
        bv.by_offset,
        bv.by_element,
        bv.null_over_4gib,
        bv.refused,
        hv.programs,
        hv.twins,
        hv.unhandled,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_layout_bytes(
        count: u16,
        b10: u8,
        b11: u8,
        b12: u8,
        b13: u8,
        b15: u8,
        words: &[u32],
    ) -> Vec<u8> {
        let mut buf = vec![0u8; 24 + words.len() * 4];
        buf[8..10].copy_from_slice(&count.to_le_bytes());
        buf[10] = b10;
        buf[11] = b11;
        buf[12] = b12;
        buf[13] = b13;
        buf[15] = b15;
        for (i, &w) in words.iter().enumerate() {
            buf[24 + i * 4..24 + (i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        buf
    }

    #[test]
    fn entries_decodes_transient_vs_persistent_and_drops_oob() {
        // 1 extra persistent SRV (+10), 2 SRVs (+11), 1 extra persistent UAV (+12),
        // 1 UAV (+13), 1 CBV (+15). Word slots encoded in bits 16..26 (`k << 16`).
        let words = [
            1u32 << 16,  // SRV 0
            2u32 << 16,  // SRV 1
            99u32 << 16, // OOB (count = 16) -> skipped
            5u32 << 16,  // UAV 0 (persistent) / CBV 0 (transient: after 2 SRV + 1 UAV = word index 3)
            7u32 << 16,  // UAV 1 (persistent)
            10u32 << 16, // CBV 0 (persistent)
        ];
        let layout = make_layout_bytes(16, 1, 2, 1, 1, 1, &words);
        let ptr = layout.as_ptr() as u64;

        let mut tr = Vec::new();
        assert_eq!(decode_layout_entries(ptr, false, &mut tr), Some(16));
        // Transient reads: 2 SRV (words[0..2]), 1 UAV (words[2] -> k=99 OOB dropped), 1 CBV (words[3] -> k=5)
        assert_eq!(
            tr,
            vec![
                1 | (SRV << CLASS_SHIFT),
                2 | (SRV << CLASS_SHIFT),
                5 | (CBV << CLASS_SHIFT),
            ]
        );

        let mut ps = Vec::new();
        assert_eq!(decode_layout_entries(ptr, true, &mut ps), Some(16));
        // Persistent reads: 3 SRV (words[0..3], k=99 dropped), 2 UAV (words[3..5]), 1 CBV (words[5])
        assert_eq!(
            ps,
            vec![
                1 | (SRV << CLASS_SHIFT),
                2 | (SRV << CLASS_SHIFT),
                5 | (UAV << CLASS_SHIFT),
                7 | (UAV << CLASS_SHIFT),
                10 | (CBV << CLASS_SHIFT),
            ]
        );
    }

    #[test]
    fn lookup_persistent_dereferences_pointer_array_after_made_flag() {
        // Simulates `g_desc_global_tables` (`0x0765_0d90`) pointer array +
        // `made` byte (`0x0765_118c`) + object layout_at=0x08 (low 2 bits = root index),
        // table_at=0x10.
        #[repr(C, align(8))]
        struct FakeTableObj {
            _pad0: u64,
            layout_tagged: u64, // +0x08
            table_addr: u64,    // +0x10
        }

        let layout_a = make_layout_bytes(8, 0, 1, 0, 0, 0, &[3u32 << 16]);
        let layout_b = make_layout_bytes(16, 0, 0, 0, 1, 0, &[4u32 << 16]);
        let obj_a = FakeTableObj {
            _pad0: 0,
            layout_tagged: (layout_a.as_ptr() as u64) | 0x3, // root_idx bits must be masked by `& !3`
            table_addr: 0x0000_0020_0000_1000,
        };
        let obj_b = FakeTableObj {
            _pad0: 0,
            layout_tagged: (layout_b.as_ptr() as u64) | 0x1,
            table_addr: 0x0000_0020_0000_4000,
        };
        let ptr_array: [usize; 4] = [
            0,
            &obj_a as *const FakeTableObj as usize,
            0,
            &obj_b as *const FakeTableObj as usize,
        ];
        let mut made: u8 = 0;

        // Before `made` is set: must return None (uninitialized array).
        assert!(Persistent::read_from_objects(
            ptr_array.as_ptr() as usize,
            ptr_array.len(),
            &made as *const u8 as usize,
            0x08,
            0x10,
        )
        .is_none());

        // After `made` is set: dereferences object pointers, masks low 2 bits of layout,
        // indexes by table_addr (`+0x10`), and tracks `note_written` over `[start, start + 32*slots)`.
        made = 1;
        let p = Persistent::read_from_objects(
            ptr_array.as_ptr() as usize,
            ptr_array.len(),
            &made as *const u8 as usize,
            0x08,
            0x10,
        )
        .expect("persistent tables parsed once made != 0");

        assert_eq!(p.at(0x0000_0020_0000_1000), Some(1));
        assert_eq!(p.at(0x0000_0020_0000_4000), Some(3));
        assert_eq!(p.at(&obj_a as *const FakeTableObj as u64), None); // object ptr itself is NOT table_addr
        assert_eq!(p.layouts[1], layout_a.as_ptr() as u64);
        assert_eq!(p.layouts[3], layout_b.as_ptr() as u64);

        // Table 1 spans `[0x20_0000_1000, 0x20_0000_1100)` (8 * 32 = 256 B).
        // Table 3 spans `[0x20_0000_4000, 0x20_0000_4200)` (16 * 32 = 512 B).
        p.note_written(0x0000_0020_0000_1020, 64);
        assert_eq!(p.writes[1].load(Relaxed), 1);
        assert_eq!(p.writes[3].load(Relaxed), 0);

        // Write outside both tables does not bump either.
        p.note_written(0x0000_0020_0000_2000, 64);
        assert_eq!(p.writes[1].load(Relaxed), 1);
        assert_eq!(p.writes[3].load(Relaxed), 0);

        // Write spanning both tables bumps both.
        p.note_written(0x0000_0020_0000_10e0, 0x3000);
        assert_eq!(p.writes[1].load(Relaxed), 2);
        assert_eq!(p.writes[3].load(Relaxed), 1);
    }

    #[test]
    fn noted_takes_matching_fill_and_preserves_other() {
        let layout = make_layout_bytes(4, 0, 1, 0, 0, 0, &[0]);
        let ptr = layout.as_ptr() as u64;
        filled(0x5000_0000, ptr);
        // Non-matching table leaves note untouched.
        assert_eq!(noted(0x5000_0100), None);
        // Matching table consumes note.
        assert_eq!(noted(0x5000_0000), Some(ptr));
        // Second call sees empty note.
        assert_eq!(noted(0x5000_0000), None);
    }
}
