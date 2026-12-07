//! Group 11 (`VICTORY_LARP_TABLE_FILL=1`) descriptor table fill tracking and
//! standing per-root-slot staged descriptor tables (`StageList`).
//!
//! When enabled, `victory-loader::larp_hooks` hooks `descriptor_table_fill`
//! (`0x04d9efd0`) and `cctx_descriptor_table_fill_impl` (`0x04eec8e0`) and
//! delivers `(table_handle, layout_ptr)` on the title thread via `larp_bus`.
//!
//! - Under `VICTORY_THIN=0`, `draw::State::set_table` consumes the TLS record
//!   directly on the title thread.
//! - Under `VICTORY_THIN=1`, `list::thin::{compute_table, graphics_table}`
//!   consumes the TLS record on the title thread, bypasses `FrontShadow`
//!   elision for freshly refilled tables, and embeds compact [`TableFillMeta`]
//!   words into the command stream for worker replay.
//!
//! Default is OFF (`VICTORY_LARP_TABLE_FILL=0` / unset); when OFF none of the
//! caches allocate or execute on the draw hot path.

use std::cell::Cell;
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

/// Sanity upper bound for `TableFillLayout` entry count (`[layout + 0x08]`).
pub(crate) const MAX_TABLE_ENTRIES: u16 = 4096;

const MIN_USER_VA: u64 = 0x1_0000;
const MAX_USER_VA: u64 = 1u64 << 47;

/// Entry flags packed into [`StageEntry::flags`].
pub(crate) const ENTRY_VALID: u32 = 1 << 0;
pub(crate) const ENTRY_CBV: u32 = 1 << 1;
pub(crate) const ENTRY_DIRECT_CBV: u32 = 1 << 2;
pub(crate) const ENTRY_OWED: u32 = 1 << 3;

static FILL_SEQ: AtomicU64 = AtomicU64::new(1);
/// Monotonic epoch bumped whenever an underlying buffer object/range changes
/// (`changed(start, end)`), so staged views rebuild on next use (S2/S8).
static RANGE_CHANGED_SEQ: AtomicU64 = AtomicU64::new(0);

/// Notes that buffer/view ownership over `[start, end)` changed (e.g. a `bufobj`
/// left its class or a taken buffer was registered/released), invalidating any
/// staged descriptors covering that range.
#[inline]
pub(crate) fn changed(_start: u64, _end: u64) {
    RANGE_CHANGED_SEQ.fetch_add(1, Ordering::Release);
}

/// Current range-change invalidation epoch (read by staged descriptor caches).
#[allow(dead_code)]
#[inline]
pub(crate) fn changed_epoch() -> u64 {
    RANGE_CHANGED_SEQ.load(Ordering::Acquire)
}

// 1 Hz telemetry counters (active only when `VICTORY_LARP_TABLE_FILL=1`).
static STAT_FILLS: AtomicU64 = AtomicU64::new(0);
static STAT_UNSUPPORTED_FLAGS: AtomicU64 = AtomicU64::new(0);
static STAT_HITS: AtomicU64 = AtomicU64::new(0);
static STAT_REFRESH_OWED_TABLES: AtomicU64 = AtomicU64::new(0);
static STAT_REFRESH_OWED_SLOTS: AtomicU64 = AtomicU64::new(0);
static STAT_BUILDS: AtomicU64 = AtomicU64::new(0);
static STAT_FALLBACKS: AtomicU64 = AtomicU64::new(0);
static STAT_FED_CBV_DIRECT: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Last `(table_handle, layout_ptr)` observed by Group 11 on this title thread.
    static LAST_FILL: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// Registers the Group 11 callback bridge with `victory-core::larp_bus` when
/// `VICTORY_LARP_TABLE_FILL=1`. Idempotent and zero-cost when OFF.
pub(crate) fn init() {
    if !victory_core::larp_bus::table_fill_on() {
        return;
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        victory_core::larp_bus::register_table_fill_callback(on_title_table_fill);
        if victory_core::larp_bus::take_table_fill_startup_log() {
            tracing::info!(
                "VICTORY_LARP_TABLE_FILL on: Group 11 staged descriptor tables at table fill (0x04d9efd0/0x04eec8e0)"
            );
        }
    });
}

/// Title-thread callback invoked by `victory-loader::larp_hooks` right after
/// `descriptor_table_fill` or `cctx_descriptor_table_fill_impl` returns.
pub(crate) fn on_title_table_fill(table_handle: u64, layout_ptr: u64) {
    if table_handle == 0 || layout_ptr == 0 {
        return;
    }
    STAT_FILLS.fetch_add(1, Ordering::Relaxed);
    LAST_FILL.with(|cell| cell.set((table_handle, layout_ptr)));
}

/// Decoded header of RAGE 9's `TableFillLayout` (`+0x08..+0x0e`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LayoutHeader {
    pub(crate) count: u16,
    pub(crate) flags_a: u8,
    pub(crate) flags_b: u8,
    pub(crate) flags_c: u8,
    pub(crate) flags_d: u8,
}

/// Pure parser for the 16-byte `TableFillLayout` header (`+0x08` u16 count,
/// `+0x0a..+0x0d` layout flags). Rejects short slices and out-of-range counts.
#[inline]
pub(crate) fn decode_layout_header(bytes: &[u8]) -> Option<LayoutHeader> {
    if bytes.len() < 0x10 {
        return None;
    }
    let count = u16::from_le_bytes([bytes[0x08], bytes[0x09]]);
    if count == 0 || count > MAX_TABLE_ENTRIES {
        return None;
    }
    Some(LayoutHeader {
        count,
        flags_a: bytes[0x0a],
        flags_b: bytes[0x0b],
        flags_c: bytes[0x0c],
        flags_d: bytes[0x0d],
    })
}

/// Matches `larp.exe` (`0001404374d0_sub.c:29`): layouts with non-zero `+0x0a`
/// or `+0x0c` flags fall back to the standard path instead of standing staging.
#[inline]
pub(crate) const fn is_stageable_flags(flags_a: u8, flags_c: u8) -> bool {
    (flags_a | flags_c) == 0
}

/// Captured metadata for one Group 11 table fill, safe to pass across threads
/// in the `VICTORY_THIN=1` command stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TableFillMeta {
    pub(crate) handle: u64,
    pub(crate) layout_ptr: u64,
    pub(crate) count: u16,
    pub(crate) flags_a: u8,
    pub(crate) flags_b: u8,
    pub(crate) flags_c: u8,
    /// Monotonic fill sequence number so a freshly refilled table at the same
    /// `handle` is never falsely elided or confused with an older fill.
    pub(crate) seq: u64,
}

impl TableFillMeta {
    #[inline]
    pub(crate) const fn stageable(&self) -> bool {
        self.count > 0
            && self.count <= MAX_TABLE_ENTRIES
            && is_stageable_flags(self.flags_a, self.flags_c)
    }

    #[inline]
    pub(crate) const fn pack_header_word(&self) -> u64 {
        (self.count as u64)
            | ((self.flags_a as u64) << 16)
            | ((self.flags_b as u64) << 24)
            | ((self.flags_c as u64) << 32)
    }

    #[inline]
    pub(crate) const fn unpack_header_word(
        handle: u64,
        layout_ptr: u64,
        packed: u64,
        seq: u64,
    ) -> Self {
        Self {
            handle,
            layout_ptr,
            count: (packed & 0xFFFF) as u16,
            flags_a: ((packed >> 16) & 0xFF) as u8,
            flags_b: ((packed >> 24) & 0xFF) as u8,
            flags_c: ((packed >> 32) & 0xFF) as u8,
            seq,
        }
    }
}

/// Consumes this thread's pending Group 11 fill if it matches `handle`.
/// Leaves non-matching TLS records untouched (matching `0001404c4430_draw_rs.c:32`).
pub(crate) fn take_fill_for(handle: u64) -> Option<TableFillMeta> {
    if handle == 0 {
        return None;
    }
    let (last_handle, last_layout) = LAST_FILL.with(Cell::get);
    if last_handle != handle || last_layout == 0 {
        return None;
    }
    LAST_FILL.with(|cell| cell.set((0, 0)));
    if !(MIN_USER_VA..MAX_USER_VA).contains(&last_layout) {
        return None;
    }
    // SAFETY: `last_layout` came from RAGE 9's `descriptor_table_fill` `rdx`
    // parameter on this thread and passed user-VA bounds checking.
    let bytes = unsafe { std::slice::from_raw_parts(last_layout as *const u8, 0x10) };
    let hdr = decode_layout_header(bytes)?;
    if !is_stageable_flags(hdr.flags_a, hdr.flags_c) {
        STAT_UNSUPPORTED_FLAGS.fetch_add(1, Ordering::Relaxed);
    }
    let seq = FILL_SEQ.fetch_add(1, Ordering::Relaxed);
    Some(TableFillMeta {
        handle,
        layout_ptr: last_layout,
        count: hdr.count,
        flags_a: hdr.flags_a,
        flags_b: hdr.flags_b,
        flags_c: hdr.flags_c,
        seq,
    })
}

/// Looks up `handle` in the verified persistent descriptor table array
/// (`0x07650d90`, len `0x7c`), if published by `victory-loader::larp_hooks`.
pub(crate) fn lookup_persistent(handle: u64) -> Option<u32> {
    if handle == 0 {
        return None;
    }
    let (addr, len) = victory_core::larp_bus::persistent_tables()?;
    if !(MIN_USER_VA..MAX_USER_VA).contains(&(addr as u64)) || len == 0 || len > 4096 {
        return None;
    }
    // SAFETY: verified writable `.data` array in `game_scarlett_master.exe` `1.0.2.1`.
    let table = unsafe { std::slice::from_raw_parts(addr as *const u64, len) };
    table.iter().position(|&h| h == handle).map(|idx| idx as u32)
}

/// Per-root-slot fill provenance recorded when `set_table` / `set_table_filled` runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SlotFill {
    #[default]
    None,
    Transient(TableFillMeta),
    Persistent(u32),
}

impl SlotFill {
    /// Returns a unique staging sequence key if this slot is eligible for standing
    /// `StageList` caching (`None` when unhooked or carrying unsupported flags).
    #[inline]
    pub(crate) const fn stage_seq(&self) -> Option<u64> {
        match self {
            Self::Transient(meta) if meta.stageable() => Some(meta.seq),
            Self::Persistent(id) => Some((*id as u64) | (1u64 << 63)),
            _ => None,
        }
    }

    /// Returns `true` if the recorded fill covers at least `slot_count` descriptors.
    #[inline]
    pub(crate) const fn covers_slots(&self, slot_count: u32) -> bool {
        match self {
            Self::Transient(meta) => meta.stageable() && (meta.count as u32) >= slot_count,
            Self::Persistent(_) => true,
            Self::None => false,
        }
    }
}

/// How a standing [`StageList`] is bound on the host heap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StageMode {
    /// Direct in-place binding at the title's own descriptor table slots.
    #[default]
    Direct,
    /// Staged dynamic descriptor run in `HostHeap` (`host_first..host_first + host_len`).
    Dynamic { host_first: u32, host_len: u32 },
}

/// Snapshot metadata for one staged descriptor slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StageEntry {
    pub(crate) record: [u32; 3],
    pub(crate) flags: u32,
}

/// Inputs checked by [`StageList::try_reuse`] on every draw.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StageQuery {
    pub(crate) handle: u64,
    pub(crate) fill_seq: u64,
    pub(crate) heap_id: u64,
    pub(crate) list_epoch: u64,
    pub(crate) shadow_epoch: u64,
    pub(crate) watch_epoch: u64,
    pub(crate) pipeline: usize,
    pub(crate) plan_ptr: usize,
    pub(crate) tested_depth_res: usize,
    pub(crate) stores: bool,
    pub(crate) has_uav: bool,
    pub(crate) has_indexed: bool,
    pub(crate) need_dynamic: bool,
    pub(crate) slot_count: u32,
    pub(crate) fill_words_hash: u64,
}

/// Outcome of probing a root slot's standing [`StageList`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StageReuse {
    /// Exact O(1) hit: zero descriptor work needed for this `TableGroup`.
    Hit {
        byte_offset: Option<u32>,
        tested_depth_hit: bool,
    },
    /// Same table fill and host slots, but list/copy/depth epoch moved:
    /// iterate only set bits in [`StageList::for_each_owed`].
    RefreshOwed { byte_offset: Option<u32> },
    /// Cache miss or invalidated: rebuild the table and update [`StageList`].
    Miss,
}

/// Per-root-slot standing staged descriptor table cache.
#[derive(Clone, Debug, Default)]
pub(crate) struct StageList {
    pub(crate) valid: bool,
    pub(crate) mode: StageMode,
    pub(crate) handle: u64,
    pub(crate) fill_seq: u64,
    pub(crate) heap_id: u64,
    pub(crate) list_epoch: u64,
    pub(crate) shadow_epoch: u64,
    pub(crate) watch_epoch: u64,
    pub(crate) pipeline: usize,
    pub(crate) plan_ptr: usize,
    pub(crate) tested_depth_res: usize,
    pub(crate) tested_depth_hit: bool,
    pub(crate) stores: bool,
    pub(crate) fill_words_hash: u64,
    pub(crate) entries: Vec<StageEntry>,
    pub(crate) owed_words: Vec<u64>,
    pub(crate) owed_count: u32,
}

impl StageList {
    pub(crate) fn new_empty() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
    }

    pub(crate) fn clear_owed(&mut self) {
        for w in &mut self.owed_words {
            *w = 0;
        }
        self.owed_count = 0;
    }

    /// Marks descriptor offset `slot_idx` (in 32-byte descriptors from table base)
    /// as needing `readable()` / freshness validation when epochs advance.
    #[inline]
    pub(crate) fn set_owed(&mut self, slot_idx: u32) {
        let word = (slot_idx / 64) as usize;
        let bit = 1u64 << (slot_idx % 64);
        if self.owed_words.len() <= word {
            self.owed_words.resize(word + 1, 0);
        }
        if (self.owed_words[word] & bit) == 0 {
            self.owed_words[word] |= bit;
            self.owed_count += 1;
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn is_owed(&self, slot_idx: u32) -> bool {
        let word = (slot_idx / 64) as usize;
        let bit = 1u64 << (slot_idx % 64);
        self.owed_words.get(word).is_some_and(|w| (w & bit) != 0)
    }

    /// Visits every owed slot index in ascending order using `m &= m - 1`
    /// (`O(popcount)` over the bitmask).
    #[inline]
    pub(crate) fn for_each_owed(&self, mut f: impl FnMut(u32)) {
        for (wi, &word) in self.owed_words.iter().enumerate() {
            let mut m = word;
            let base = (wi as u32) * 64;
            while m != 0 {
                let tz = m.trailing_zeros();
                f(base + tz);
                m &= m - 1;
            }
        }
    }

    /// Checks whether this standing `StageList` can satisfy `q` in O(1) or via
    /// an owed-only refresh.
    pub(crate) fn try_reuse(&self, q: &StageQuery) -> StageReuse {
        if !self.valid || q.has_uav || q.has_indexed {
            return StageReuse::Miss;
        }
        let byte_offset = match (q.need_dynamic, self.mode) {
            (false, StageMode::Direct) => None,
            (true, StageMode::Dynamic { host_first, host_len }) if host_len >= q.slot_count => {
                Some(host_first * 32)
            }
            _ => return StageReuse::Miss,
        };
        if self.handle != q.handle
            || self.fill_seq != q.fill_seq
            || self.fill_words_hash != q.fill_words_hash
            || self.heap_id != q.heap_id
            || self.pipeline != q.pipeline
            || self.plan_ptr != q.plan_ptr
            || self.stores != q.stores
        {
            return StageReuse::Miss;
        }
        if self.list_epoch == q.list_epoch
            && self.shadow_epoch == q.shadow_epoch
            && self.watch_epoch == q.watch_epoch
            && self.tested_depth_res == q.tested_depth_res
        {
            return StageReuse::Hit {
                byte_offset,
                tested_depth_hit: self.tested_depth_hit,
            };
        }
        if self.owed_count == 0 && self.tested_depth_res == q.tested_depth_res {
            return StageReuse::Hit {
                byte_offset,
                tested_depth_hit: self.tested_depth_hit,
            };
        }
        StageReuse::RefreshOwed { byte_offset }
    }

    /// Updates cached epochs after an owed-only refresh pass completes.
    #[inline]
    pub(crate) fn note_refreshed(
        &mut self,
        list_epoch: u64,
        shadow_epoch: u64,
        watch_epoch: u64,
        tested_depth_res: usize,
        tested_depth_hit: bool,
    ) {
        self.list_epoch = list_epoch;
        self.shadow_epoch = shadow_epoch;
        self.watch_epoch = watch_epoch;
        self.tested_depth_res = tested_depth_res;
        self.tested_depth_hit = tested_depth_hit;
    }

    /// Returns `true` if `slot_idx` previously held the exact same non-copied
    /// descriptor record words (not a non-direct CBV).
    #[cfg(test)]
    #[inline]
    pub(crate) fn entry_record_unchanged(&self, slot_idx: u32, record: [u32; 3]) -> bool {
        self.entries.get(slot_idx as usize).is_some_and(|e| {
            (e.flags & ENTRY_VALID) != 0
                && ((e.flags & ENTRY_CBV) == 0 || (e.flags & ENTRY_DIRECT_CBV) != 0)
                && e.record == record
        })
    }
}

#[inline]
pub(crate) fn note_hit() {
    STAT_HITS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_refresh_owed(slots: u32) {
    STAT_REFRESH_OWED_TABLES.fetch_add(1, Ordering::Relaxed);
    STAT_REFRESH_OWED_SLOTS.fetch_add(u64::from(slots), Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_build() {
    STAT_BUILDS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_fallback() {
    STAT_FALLBACKS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_fed_cbv_direct() {
    STAT_FED_CBV_DIRECT.fetch_add(1, Ordering::Relaxed);
}

/// 1 Hz diagnostic summary emitted from `descriptor::sync_line` when
/// `VICTORY_LARP_TABLE_FILL=1`. Silent when OFF.
#[cfg(windows)]
pub(crate) fn line(frames: f64) {
    if !victory_core::larp_bus::table_fill_on() {
        return;
    }
    let fills = STAT_FILLS.swap(0, Ordering::Relaxed);
    let unsup = STAT_UNSUPPORTED_FLAGS.swap(0, Ordering::Relaxed);
    let hits = STAT_HITS.swap(0, Ordering::Relaxed);
    let ref_tbl = STAT_REFRESH_OWED_TABLES.swap(0, Ordering::Relaxed);
    let ref_slots = STAT_REFRESH_OWED_SLOTS.swap(0, Ordering::Relaxed);
    let builds = STAT_BUILDS.swap(0, Ordering::Relaxed);
    let fallbacks = STAT_FALLBACKS.swap(0, Ordering::Relaxed);
    let fed_cbv = STAT_FED_CBV_DIRECT.swap(0, Ordering::Relaxed);
    if fills + hits + ref_tbl + builds + fallbacks == 0 {
        return;
    }
    let f = frames.max(1.0);
    tracing::info!(
        "VICTORY_LARP_TABLE_FILL per frame: fills {:.0} (unsup {:.0}), stage hits {:.0}, owed-refresh {:.0} ({:.0} slots), builds {:.0}, fallbacks {:.0}, fed-CBV direct {:.0}",
        fills as f64 / f,
        unsup as f64 / f,
        hits as f64 / f,
        ref_tbl as f64 / f,
        ref_slots as f64 / f,
        builds as f64 / f,
        fallbacks as f64 / f,
        fed_cbv as f64 / f,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_layout_header_validates_bounds_and_flags() {
        assert_eq!(decode_layout_header(&[0u8; 8]), None);

        let mut raw = [0u8; 0x10];
        // count = 0 -> rejected
        assert_eq!(decode_layout_header(&raw), None);

        // count = 4097 (> MAX_TABLE_ENTRIES) -> rejected
        raw[0x08..0x0a].copy_from_slice(&(MAX_TABLE_ENTRIES + 1).to_le_bytes());
        assert_eq!(decode_layout_header(&raw), None);

        // valid count = 16, flags_a = 0, flags_b = 1, flags_c = 0, flags_d = 2
        raw[0x08..0x0a].copy_from_slice(&16u16.to_le_bytes());
        raw[0x0a] = 0;
        raw[0x0b] = 1;
        raw[0x0c] = 0;
        raw[0x0d] = 2;
        let hdr = decode_layout_header(&raw).expect("valid layout header");
        assert_eq!(hdr.count, 16);
        assert_eq!(hdr.flags_a, 0);
        assert_eq!(hdr.flags_b, 1);
        assert_eq!(hdr.flags_c, 0);
        assert_eq!(hdr.flags_d, 2);
        assert!(is_stageable_flags(hdr.flags_a, hdr.flags_c));

        // flags_a or flags_c non-zero -> not stageable
        assert!(!is_stageable_flags(1, 0));
        assert!(!is_stageable_flags(0, 2));
    }

    #[test]
    fn table_fill_meta_pack_unpack_roundtrip() {
        let meta = TableFillMeta {
            handle: 0x1000_2000,
            layout_ptr: 0x7ff0_0001_0000,
            count: 37,
            flags_a: 0,
            flags_b: 5,
            flags_c: 0,
            seq: 99,
        };
        let packed = meta.pack_header_word();
        let unpacked = TableFillMeta::unpack_header_word(meta.handle, meta.layout_ptr, packed, meta.seq);
        assert_eq!(unpacked, meta);
        assert!(unpacked.stageable());
    }

    #[test]
    fn tls_take_fill_matches_preserves_other_and_increments_seq() {
        let mut layout = [0u8; 0x20];
        layout[0x08..0x0a].copy_from_slice(&12u16.to_le_bytes());
        let layout_ptr = layout.as_ptr() as u64;
        let handle = 0x2000_4000u64;

        on_title_table_fill(handle, layout_ptr);
        // Non-matching handle does not consume TLS.
        assert_eq!(take_fill_for(handle + 0x20), None);
        // Matching handle consumes TLS once.
        let m1 = take_fill_for(handle).expect("first take succeeds");
        assert_eq!(m1.handle, handle);
        assert_eq!(m1.count, 12);
        assert!(m1.stageable());
        assert_eq!(take_fill_for(handle), None);

        // Refilling the same handle produces a strictly larger monotonic seq.
        on_title_table_fill(handle, layout_ptr);
        let m2 = take_fill_for(handle).expect("second take succeeds");
        assert_eq!(m2.handle, handle);
        assert!(m2.seq > m1.seq);
    }

    #[test]
    fn stage_list_hit_refresh_owed_and_invalidation() {
        let mut sl = StageList::new_empty();
        sl.valid = true;
        sl.mode = StageMode::Dynamic { host_first: 64, host_len: 80 };
        sl.handle = 0x3000_0000;
        sl.fill_seq = 10;
        sl.heap_id = 7;
        sl.list_epoch = 3;
        sl.shadow_epoch = 100;
        sl.watch_epoch = 50;
        sl.pipeline = 0xDEAD;
        sl.plan_ptr = 0xBEEF;
        sl.tested_depth_res = 0x5555;
        sl.tested_depth_hit = true;
        sl.stores = false;
        sl.entries = vec![
            StageEntry { record: [1, 2, 3], flags: ENTRY_VALID | ENTRY_OWED },
            StageEntry { record: [4, 5, 6], flags: ENTRY_VALID | ENTRY_CBV | ENTRY_DIRECT_CBV },
            StageEntry { record: [7, 8, 9], flags: ENTRY_VALID | ENTRY_CBV },
        ];
        sl.set_owed(0);
        sl.set_owed(67);
        sl.set_owed(0); // idempotent
        assert_eq!(sl.owed_count, 2);
        assert!(sl.is_owed(0));
        assert!(sl.is_owed(67));
        assert!(!sl.is_owed(1));
        assert!(sl.entry_record_unchanged(0, [1, 2, 3]));
        assert!(sl.entry_record_unchanged(1, [4, 5, 6]));
        assert!(!sl.entry_record_unchanged(2, [7, 8, 9])); // non-direct CBV never reused blindly

        let mut visited = Vec::new();
        sl.for_each_owed(|idx| visited.push(idx));
        assert_eq!(visited, vec![0, 67]);

        sl.fill_words_hash = 0xCAFE_BABE_1234_5678;
        let base_q = StageQuery {
            handle: 0x3000_0000,
            fill_seq: 10,
            heap_id: 7,
            list_epoch: 3,
            shadow_epoch: 100,
            watch_epoch: 50,
            pipeline: 0xDEAD,
            plan_ptr: 0xBEEF,
            tested_depth_res: 0x5555,
            stores: false,
            has_uav: false,
            has_indexed: false,
            need_dynamic: true,
            slot_count: 70,
            fill_words_hash: 0xCAFE_BABE_1234_5678,
        };

        // Exact match -> O(1) Hit.
        assert_eq!(
            sl.try_reuse(&base_q),
            StageReuse::Hit { byte_offset: Some(64 * 32), tested_depth_hit: true }
        );

        // Epoch change with owed slots -> RefreshOwed.
        let mut moved_epoch = base_q;
        moved_epoch.list_epoch = 4;
        assert_eq!(
            sl.try_reuse(&moved_epoch),
            StageReuse::RefreshOwed { byte_offset: Some(64 * 32) }
        );
        sl.note_refreshed(4, 100, 50, 0x5555, false);
        assert_eq!(
            sl.try_reuse(&moved_epoch),
            StageReuse::Hit { byte_offset: Some(64 * 32), tested_depth_hit: false }
        );

        // Refill (`fill_seq` changed) -> Miss.
        let mut refilled = moved_epoch;
        refilled.fill_seq = 11;
        assert_eq!(sl.try_reuse(&refilled), StageReuse::Miss);

        // Handle, pipeline, heap, UAV, indexed, or slot_count overflow -> Miss.
        for mutate in [
            |q: &mut StageQuery| q.handle += 32,
            |q: &mut StageQuery| q.fill_words_hash ^= 1,
            |q: &mut StageQuery| q.pipeline += 1,
            |q: &mut StageQuery| q.heap_id += 1,
            |q: &mut StageQuery| q.has_uav = true,
            |q: &mut StageQuery| q.has_indexed = true,
            |q: &mut StageQuery| q.slot_count = 81,
            |q: &mut StageQuery| q.need_dynamic = false,
        ] {
            let mut q = moved_epoch;
            mutate(&mut q);
            assert_eq!(sl.try_reuse(&q), StageReuse::Miss);
        }

        // Zero owed slots -> O(1) Hit even when shadow_epoch moves (e.g. fed-CBV-only table).
        sl.clear_owed();
        let mut shadow_moved = moved_epoch;
        shadow_moved.shadow_epoch = 101;
        assert_eq!(
            sl.try_reuse(&shadow_moved),
            StageReuse::Hit { byte_offset: Some(64 * 32), tested_depth_hit: false }
        );

        // Invalidate -> Miss.
        sl.invalidate();
        assert_eq!(sl.try_reuse(&moved_epoch), StageReuse::Miss);
    }
}
