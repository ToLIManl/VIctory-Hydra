//! Lock-free 64 KiB-chunk CPU->GPU dirty-range hints shared across `victory-loader`
//! (`rage_hook`) and `victory-gpu` (`host`) without introducing a crate cycle.
//!
//! Writers mark touched 64 KiB chunks with an `O(1)` test-before-`fetch_or`
//! sparse two-level bitmap over the 47-bit Windows user address space (128 TiB).
//! `victory-submit` drains active bitmap words at submission boundaries into a
//! monotonic chunk-epoch table with a 1-submission grace window (`seq + grace`)
//! so concurrent recording threads cannot hide a write behind an earlier sync.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::ptr::null_mut;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, AtomicU64, AtomicUsize, Ordering};

/// Chunk granularity in bits (`64 KiB`, matching `victory-gpu::watch::PAGE`).
pub const CHUNK_SHIFT: usize = 16;
/// Chunk size in bytes (`65,536`).
pub const CHUNK_SIZE: usize = 1 << CHUNK_SHIFT;
/// Upper bound of the 47-bit Windows x64 user-mode virtual address space (`128 TiB`).
pub const MAX_USER_ADDR: usize = 1usize << 47;

const WORD_BITS: usize = 6; // 64 chunks = 4 MiB per AtomicU64 word
const LEAF_WORDS_LOG2: usize = 10; // 1024 words = 4 GiB per leaf
const LEAF_WORDS: usize = 1 << LEAF_WORDS_LOG2;
const ROOT_SHIFT: usize = WORD_BITS + LEAF_WORDS_LOG2; // 16 -> 65,536 chunks = 4 GiB
const ROOT_LEN: usize = 1usize << (47 - CHUNK_SHIFT - ROOT_SHIFT); // 32,768 = 128 TiB
const EPOCH_L2_LEN: usize = 1 << WORD_BITS; // 64 chunks = 4 MiB per L2 epoch leaf

/// Default submission grace window added when draining live dirty bits (`seq + grace`),
/// spanning ~2+ full frames at ~28 submissions/frame so pre-write allocator hooks never
/// age out before `Subrender` CPU workers finish writing into allocated slices.
const DEFAULT_GRACE_SUBMISSIONS: u64 = 64;

#[repr(align(64))]
struct BitmapLeaf {
    words: [AtomicU64; LEAF_WORDS],
}

#[repr(align(64))]
struct EpochL2 {
    epochs: [AtomicU64; EPOCH_L2_LEN],
}

#[repr(align(64))]
struct EpochL1 {
    slots: [AtomicPtr<EpochL2>; LEAF_WORDS],
}

/// Statistics snapshot for telemetry and `VICTORY_W6_ENGINE_DIRTY_VERIFY=1` audits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyStats {
    pub marks: u64,
    pub bytes_marked: u64,
    pub fast_hits: u64,
    pub fetch_ors: u64,
    pub drains: u64,
    pub drained_chunks: u64,
    pub host_marks: u64,
    pub host_resyncs: u64,
    pub elided_ask: u64,
    pub elided_spans: u64,
    pub elided_bytes: u64,
    pub verify_checked: u64,
    pub verify_clean_match: u64,
    pub verify_misses: u64,
    pub verify_missed_bytes: u64,
}

/// Lock-free 64 KiB-chunk dirty bitmap + drained epoch directory.
pub struct DirtyTracker {
    recording: AtomicBool,
    enabled: AtomicBool,
    verify_mode: AtomicBool,
    tainted: AtomicBool,
    submit_seq: AtomicU64,
    global_dirty_until: AtomicU64,
    reseed_epoch: AtomicU64,
    grace: AtomicU64,

    bitmap_root: [AtomicPtr<BitmapLeaf>; ROOT_LEN],
    active_leaf_lock: Mutex<()>,
    active_leaf_count: AtomicUsize,
    active_leaves: [AtomicU16; ROOT_LEN],

    epoch_root: [AtomicPtr<EpochL1>; ROOT_LEN],

    stat_marks: AtomicU64,
    stat_bytes_marked: AtomicU64,
    stat_fast_hits: AtomicU64,
    stat_fetch_ors: AtomicU64,
    stat_drains: AtomicU64,
    stat_drained_chunks: AtomicU64,
    stat_host_marks: AtomicU64,
    stat_host_resyncs: AtomicU64,
    stat_elided_ask: AtomicU64,
    stat_elided_spans: AtomicU64,
    stat_elided_bytes: AtomicU64,
    stat_verify_checked: AtomicU64,
    stat_verify_clean_match: AtomicU64,
    stat_verify_misses: AtomicU64,
    stat_verify_missed_bytes: AtomicU64,
}

// SAFETY: Every pointer field in `DirtyTracker` is managed via atomic acquire/release
// publication and never freed until `Drop` (exclusive `&mut self`).
unsafe impl Send for DirtyTracker {}
// SAFETY: Concurrent access is synchronized atomically or via `active_leaf_lock`.
unsafe impl Sync for DirtyTracker {}

impl Default for DirtyTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl DirtyTracker {
    /// Creates an inactive tracker with zero eager leaf allocations.
    pub const fn new() -> Self {
        Self {
            recording: AtomicBool::new(false),
            enabled: AtomicBool::new(false),
            verify_mode: AtomicBool::new(false),
            tainted: AtomicBool::new(false),
            submit_seq: AtomicU64::new(0),
            global_dirty_until: AtomicU64::new(0),
            reseed_epoch: AtomicU64::new(1),
            grace: AtomicU64::new(DEFAULT_GRACE_SUBMISSIONS),
            bitmap_root: [const { AtomicPtr::new(null_mut()) }; ROOT_LEN],
            active_leaf_lock: Mutex::new(()),
            active_leaf_count: AtomicUsize::new(0),
            active_leaves: [const { AtomicU16::new(0) }; ROOT_LEN],
            epoch_root: [const { AtomicPtr::new(null_mut()) }; ROOT_LEN],
            stat_marks: AtomicU64::new(0),
            stat_bytes_marked: AtomicU64::new(0),
            stat_fast_hits: AtomicU64::new(0),
            stat_fetch_ors: AtomicU64::new(0),
            stat_drains: AtomicU64::new(0),
            stat_drained_chunks: AtomicU64::new(0),
            stat_host_marks: AtomicU64::new(0),
            stat_host_resyncs: AtomicU64::new(0),
            stat_elided_ask: AtomicU64::new(0),
            stat_elided_spans: AtomicU64::new(0),
            stat_elided_bytes: AtomicU64::new(0),
            stat_verify_checked: AtomicU64::new(0),
            stat_verify_clean_match: AtomicU64::new(0),
            stat_verify_misses: AtomicU64::new(0),
            stat_verify_missed_bytes: AtomicU64::new(0),
        }
    }

    /// Allocates an isolated heap-backed `DirtyTracker` (used by unit tests so large
    /// fixed arrays never occupy stack frames).
    pub fn boxed() -> Box<Self> {
        let layout = Layout::new::<Self>();
        // Zero-allocate directly on the heap so the 32,768-slot root tables never
        // spill onto the stack in unoptimized test builds, then initialize non-zero
        // fields (`active_leaf_lock`, `reseed_epoch`, `grace`) in place.
        // SAFETY: `layout` has non-zero size for `DirtyTracker`.
        let raw = unsafe { alloc_zeroed(layout) }.cast::<Self>();
        assert!(!raw.is_null(), "OOM allocating DirtyTracker");
        // SAFETY: `raw` is exclusively owned, valid, aligned, and zeroed.
        unsafe {
            std::ptr::write(&raw mut (*raw).active_leaf_lock, Mutex::new(()));
            (*raw).reseed_epoch.store(1, Ordering::Relaxed);
            (*raw).grace.store(DEFAULT_GRACE_SUBMISSIONS, Ordering::Relaxed);
            Box::from_raw(raw)
        }
    }

    /// Fast hot-path check for hooked RAGE writers.
    #[inline(always)]
    pub fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Relaxed)
    }

    /// Returns whether live dirty skipping is active (and not tainted by verification misses).
    #[inline(always)]
    pub fn is_skipping_active(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
            && !self.verify_mode.load(Ordering::Acquire)
            && !self.tainted.load(Ordering::Acquire)
    }

    /// Configures live `(enabled, verify)` phase flags.
    ///
    /// Enabling either mode from an inactive recording state bumps `reseed_epoch` and
    /// `global_dirty_until` so writes that happened while recording was off cannot be
    /// erroneously elided in the new phase.
    pub fn set_phase_state(&self, enabled: bool, verify: bool) {
        let want_record = enabled || verify;
        if self.enabled.load(Ordering::Relaxed) == enabled
            && self.verify_mode.load(Ordering::Relaxed) == verify
            && self.recording.load(Ordering::Relaxed) == want_record
        {
            return;
        }
        let prev_enabled = self.enabled.swap(enabled, Ordering::AcqRel);
        let prev_verify = self.verify_mode.swap(verify, Ordering::AcqRel);
        let prev_rec = self.recording.swap(want_record, Ordering::AcqRel);
        if want_record && (!prev_rec || (!prev_enabled && enabled) || (!prev_verify && verify)) {
            let _ = self.invalidate_reseed();
        }
    }

    /// Sets recording directly (used when `rage_hook` tracks standalone hooks).
    pub fn set_recording(&self, on: bool) {
        let prev = self.recording.swap(on, Ordering::AcqRel);
        if on && !prev {
            let _ = self.invalidate_reseed();
        }
    }

    #[inline(always)]
    pub fn reseed_epoch(&self) -> u64 {
        self.reseed_epoch.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn current_seq(&self) -> u64 {
        self.submit_seq.load(Ordering::Acquire)
    }

    #[inline(always)]
    pub fn is_tainted(&self) -> bool {
        self.tainted.load(Ordering::Acquire)
    }

    /// Forces all buffers to re-sync cleanly once on the next submission (e.g., on A/B
    /// `0 -> 1` phase switch or global `Step::Run`).
    pub fn invalidate_reseed(&self) -> u64 {
        let epoch = self.reseed_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let cur = self.submit_seq.load(Ordering::Acquire);
        let grace = self.grace.load(Ordering::Relaxed);
        self.global_dirty_until
            .fetch_max(cur.saturating_add(grace).saturating_add(1), Ordering::Release);
        epoch
    }

    /// Marks everything dirty through `until_seq` without bumping `reseed_epoch`.
    pub fn mark_global_dirty(&self, until_seq: u64) {
        self.global_dirty_until.fetch_max(until_seq, Ordering::Release);
    }

    /// Records a conservative host-side write or `dstorage`/`xmem` resync event.
    pub fn note_host_resync(&self) {
        self.stat_host_resyncs.fetch_add(1, Ordering::Relaxed);
        let cur = self.submit_seq.load(Ordering::Acquire);
        let grace = self.grace.load(Ordering::Relaxed);
        self.global_dirty_until.fetch_max(cur.saturating_add(grace), Ordering::Release);
    }

    #[cold]
    fn get_or_alloc_bitmap_leaf(&self, l0: usize) -> *mut BitmapLeaf {
        let ptr = self.bitmap_root[l0].load(Ordering::Acquire);
        if !ptr.is_null() {
            return ptr;
        }
        let _guard = self.active_leaf_lock.lock().unwrap_or_else(|e| e.into_inner());
        let again = self.bitmap_root[l0].load(Ordering::Acquire);
        if !again.is_null() {
            return again;
        }
        // SAFETY: zero-initialized `[AtomicU64; 1024]` is valid directly on heap without stack spill.
        let new_ptr = unsafe { alloc_zeroed(Layout::new::<BitmapLeaf>()) }.cast::<BitmapLeaf>();
        if new_ptr.is_null() {
            self.tainted.store(true, Ordering::Release);
            return null_mut();
        }
        self.bitmap_root[l0].store(new_ptr, Ordering::Release);
        let idx = self.active_leaf_count.load(Ordering::Relaxed);
        if idx < ROOT_LEN {
            self.active_leaves[idx].store(l0 as u16, Ordering::Relaxed);
            self.active_leaf_count.store(idx + 1, Ordering::Release);
        }
        new_ptr
    }

    #[inline(always)]
    fn bitmap_leaf_fast(&self, l0: usize) -> *mut BitmapLeaf {
        let ptr = self.bitmap_root[l0].load(Ordering::Acquire);
        if !ptr.is_null() {
            ptr
        } else {
            self.get_or_alloc_bitmap_leaf(l0)
        }
    }

    #[inline]
    fn get_or_alloc_epoch_l2(&self, chunk: usize) -> *mut EpochL2 {
        let l0 = chunk >> ROOT_SHIFT;
        let mut l1_ptr = self.epoch_root[l0].load(Ordering::Acquire);
        if l1_ptr.is_null() {
            // SAFETY: zero-initialized `[AtomicPtr<EpochL2>; 1024]` is valid directly on heap.
            let fresh = unsafe { alloc_zeroed(Layout::new::<EpochL1>()) }.cast::<EpochL1>();
            if fresh.is_null() {
                self.tainted.store(true, Ordering::Release);
                return null_mut();
            }
            match self.epoch_root[l0].compare_exchange(
                null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => l1_ptr = fresh,
                Err(winner) => {
                    // SAFETY: `fresh` was never published.
                    unsafe { dealloc(fresh.cast(), Layout::new::<EpochL1>()) };
                    l1_ptr = winner;
                }
            }
        }
        // SAFETY: `l1_ptr` stays valid until `&mut self` is dropped.
        let l1 = unsafe { &*l1_ptr };
        let l1_idx = (chunk >> WORD_BITS) & (LEAF_WORDS - 1);
        let mut l2_ptr = l1.slots[l1_idx].load(Ordering::Acquire);
        if l2_ptr.is_null() {
            // SAFETY: zero-initialized `[AtomicU64; 64]` is valid directly on heap.
            let fresh = unsafe { alloc_zeroed(Layout::new::<EpochL2>()) }.cast::<EpochL2>();
            if fresh.is_null() {
                self.tainted.store(true, Ordering::Release);
                return null_mut();
            }
            match l1.slots[l1_idx].compare_exchange(
                null_mut(),
                fresh,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => l2_ptr = fresh,
                Err(winner) => {
                    // SAFETY: `fresh` was never published.
                    unsafe { dealloc(fresh.cast(), Layout::new::<EpochL2>()) };
                    l2_ptr = winner;
                }
            }
        }
        l2_ptr
    }

    #[inline(always)]
    fn load_chunk_epoch(&self, chunk: usize) -> u64 {
        let l0 = chunk >> ROOT_SHIFT;
        let l1_ptr = self.epoch_root[l0].load(Ordering::Acquire);
        if l1_ptr.is_null() {
            return 0;
        }
        // SAFETY: published `EpochL1` remains immutable pointer until `Drop`.
        let l1 = unsafe { &*l1_ptr };
        let l1_idx = (chunk >> WORD_BITS) & (LEAF_WORDS - 1);
        let l2_ptr = l1.slots[l1_idx].load(Ordering::Acquire);
        if l2_ptr.is_null() {
            return 0;
        }
        // SAFETY: published `EpochL2` remains immutable pointer until `Drop`.
        let l2 = unsafe { &*l2_ptr };
        l2.epochs[chunk & (EPOCH_L2_LEN - 1)].load(Ordering::Acquire)
    }

    /// Marks `[addr, addr + len)` dirty in 64 KiB chunks using test-before-`fetch_or`.
    /// Fast no-op when recording is disabled or address lies outside canonical user RAM.
    #[inline]
    pub fn mark_dirty_range(&self, addr: usize, len: usize) {
        if len == 0 || !(CHUNK_SIZE..MAX_USER_ADDR).contains(&addr) || !self.is_recording() {
            return;
        }
        self.mark_dirty_range_inner(addr, len);
    }

    /// Marks `[addr, addr + len)` dirty for host-initiated writes (`Step::Copy`, `Placed`, `copy_back`).
    #[inline]
    pub fn mark_host_dirty_range(&self, addr: usize, len: usize) {
        if len == 0 || !(CHUNK_SIZE..MAX_USER_ADDR).contains(&addr) || !self.is_recording() {
            return;
        }
        self.stat_host_marks.fetch_add(1, Ordering::Relaxed);
        self.mark_dirty_range_inner(addr, len);
    }

    #[inline]
    fn mark_dirty_range_inner(&self, addr: usize, len: usize) {
        let end = addr.saturating_add(len).min(MAX_USER_ADDR);
        if end <= addr {
            return;
        }
        let first_chunk = addr >> CHUNK_SHIFT;
        let last_chunk = (end - 1) >> CHUNK_SHIFT;
        self.stat_marks.fetch_add(1, Ordering::Relaxed);
        self.stat_bytes_marked.fetch_add((end - addr) as u64, Ordering::Relaxed);

        let first_word = first_chunk >> WORD_BITS;
        let last_word = last_chunk >> WORD_BITS;
        if first_word == last_word {
            let l0 = first_chunk >> ROOT_SHIFT;
            let leaf_ptr = self.bitmap_leaf_fast(l0);
            if leaf_ptr.is_null() {
                return;
            }
            let mask = bitrange_mask(first_chunk & 63, (last_chunk & 63) + 1);
            // SAFETY: `leaf_ptr` points to valid `BitmapLeaf` allocated for lifetime of `self`.
            let word = &unsafe { &*leaf_ptr }.words[first_word & (LEAF_WORDS - 1)];
            if (word.load(Ordering::Relaxed) & mask) == mask {
                self.stat_fast_hits.fetch_add(1, Ordering::Relaxed);
            } else {
                word.fetch_or(mask, Ordering::Release);
                self.stat_fetch_ors.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }

        let mut chunk = first_chunk;
        while chunk <= last_chunk {
            let l0 = chunk >> ROOT_SHIFT;
            let leaf_ptr = self.bitmap_leaf_fast(l0);
            if leaf_ptr.is_null() {
                return;
            }
            // SAFETY: `leaf_ptr` points to valid `BitmapLeaf`.
            let leaf = unsafe { &*leaf_ptr };
            let leaf_end_chunk = (((l0 + 1) << ROOT_SHIFT) - 1).min(last_chunk);
            while chunk <= leaf_end_chunk {
                let word_idx = (chunk >> WORD_BITS) & (LEAF_WORDS - 1);
                let lo = chunk & 63;
                let word_end_chunk = (((chunk >> WORD_BITS) + 1) << WORD_BITS) - 1;
                let hi_chunk = word_end_chunk.min(leaf_end_chunk);
                let hi = (hi_chunk & 63) + 1;
                let mask = bitrange_mask(lo, hi);
                let word = &leaf.words[word_idx];
                if (word.load(Ordering::Relaxed) & mask) == mask {
                    self.stat_fast_hits.fetch_add(1, Ordering::Relaxed);
                } else {
                    word.fetch_or(mask, Ordering::Release);
                    self.stat_fetch_ors.fetch_add(1, Ordering::Relaxed);
                }
                chunk = hi_chunk + 1;
            }
        }
    }

    /// Starts a new submission sequence (`1, 2, ...`) and drains all currently set dirty
    /// bits from active leaves into `CHUNK_EPOCHS`, stamping `seq + grace` monotonically.
    ///
    /// Called on the single submission thread (`victory-submit`) before checking spans.
    pub fn begin_submit(&self) -> u64 {
        let seq = self.submit_seq.fetch_add(1, Ordering::AcqRel) + 1;
        if !self.is_recording() {
            return seq;
        }
        let dirty_until = seq.saturating_add(self.grace.load(Ordering::Relaxed));
        let count = self.active_leaf_count.load(Ordering::Acquire).min(ROOT_LEN);
        let mut drained = 0u64;
        for i in 0..count {
            let l0 = usize::from(self.active_leaves[i].load(Ordering::Relaxed));
            let leaf_ptr = self.bitmap_root[l0].load(Ordering::Acquire);
            if leaf_ptr.is_null() {
                continue;
            }
            // SAFETY: `leaf_ptr` points to valid permanently published `BitmapLeaf`.
            let leaf = unsafe { &*leaf_ptr };
            for (w_idx, word) in leaf.words.iter().enumerate() {
                if word.load(Ordering::Relaxed) == 0 {
                    continue;
                }
                let mut bits = word.swap(0, Ordering::AcqRel);
                while bits != 0 {
                    let bit = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let chunk = (l0 << ROOT_SHIFT) | (w_idx << WORD_BITS) | bit;
                    let l2_ptr = self.get_or_alloc_epoch_l2(chunk);
                    if !l2_ptr.is_null() {
                        // SAFETY: `l2_ptr` points to valid `EpochL2`.
                        let l2 = unsafe { &*l2_ptr };
                        l2.epochs[chunk & (EPOCH_L2_LEN - 1)].fetch_max(dirty_until, Ordering::Release);
                        drained += 1;
                    }
                }
            }
        }
        self.stat_drains.fetch_add(1, Ordering::Relaxed);
        if drained != 0 {
            self.stat_drained_chunks.fetch_add(drained, Ordering::Relaxed);
        }
        seq
    }

    /// Returns `true` if `[addr, addr + len)` is provably clean since `(synced_seq, reseed_epoch)`:
    /// - `synced_seq > 0` and matches current `reseed_epoch`,
    /// - `global_dirty_until <= synced_seq`,
    /// - ZERO bits currently set in the live writer bitmap covering `[addr, addr + len)`,
    /// - ALL drained chunk epochs covering `[addr, addr + len)` are `<= synced_seq`.
    pub fn is_range_clean(
        &self,
        addr: usize,
        len: usize,
        synced_seq: u64,
        reseed_epoch: u64,
    ) -> bool {
        if len == 0 {
            return true;
        }
        if synced_seq == 0
            || !(CHUNK_SIZE..MAX_USER_ADDR).contains(&addr)
            || !self.is_recording()
            || reseed_epoch != self.reseed_epoch.load(Ordering::Acquire)
            || self.global_dirty_until.load(Ordering::Acquire) > synced_seq
        {
            return false;
        }
        let end = addr.saturating_add(len);
        if end > MAX_USER_ADDR || end <= addr {
            return false;
        }
        let first_chunk = addr >> CHUNK_SHIFT;
        let last_chunk = (end - 1) >> CHUNK_SHIFT;

        // 1. Check live un-drained bits first (catches writes made after `begin_submit`).
        let mut chunk = first_chunk;
        while chunk <= last_chunk {
            let l0 = chunk >> ROOT_SHIFT;
            let leaf_ptr = self.bitmap_root[l0].load(Ordering::Acquire);
            let leaf_end = (((l0 + 1) << ROOT_SHIFT) - 1).min(last_chunk);
            if leaf_ptr.is_null() {
                chunk = leaf_end + 1;
                continue;
            }
            // SAFETY: `leaf_ptr` points to valid `BitmapLeaf`.
            let leaf = unsafe { &*leaf_ptr };
            while chunk <= leaf_end {
                let word_idx = (chunk >> WORD_BITS) & (LEAF_WORDS - 1);
                let lo = chunk & 63;
                let word_end = (((chunk >> WORD_BITS) + 1) << WORD_BITS) - 1;
                let hi_chunk = word_end.min(leaf_end);
                let mask = bitrange_mask(lo, (hi_chunk & 63) + 1);
                if (leaf.words[word_idx].load(Ordering::Acquire) & mask) != 0 {
                    return false;
                }
                chunk = hi_chunk + 1;
            }
        }

        // 2. Check drained per-chunk dirty epochs against `synced_seq`.
        let mut chunk = first_chunk;
        while chunk <= last_chunk {
            let l0 = chunk >> ROOT_SHIFT;
            let l1_ptr = self.epoch_root[l0].load(Ordering::Acquire);
            let leaf_end = (((l0 + 1) << ROOT_SHIFT) - 1).min(last_chunk);
            if l1_ptr.is_null() {
                chunk = leaf_end + 1;
                continue;
            }
            // SAFETY: `l1_ptr` points to valid `EpochL1`.
            let l1 = unsafe { &*l1_ptr };
            while chunk <= leaf_end {
                let l1_idx = (chunk >> WORD_BITS) & (LEAF_WORDS - 1);
                let word_end = ((((chunk >> WORD_BITS) + 1) << WORD_BITS) - 1).min(leaf_end);
                let l2_ptr = l1.slots[l1_idx].load(Ordering::Acquire);
                if l2_ptr.is_null() {
                    chunk = word_end + 1;
                    continue;
                }
                // SAFETY: `l2_ptr` points to valid `EpochL2`.
                let l2 = unsafe { &*l2_ptr };
                while chunk <= word_end {
                    if l2.epochs[chunk & (EPOCH_L2_LEN - 1)].load(Ordering::Acquire) > synced_seq {
                        return false;
                    }
                    chunk += 1;
                }
            }
        }
        true
    }

    #[inline]
    pub fn max_dirty_epoch_in_range(&self, addr: usize, len: usize) -> u64 {
        if len == 0 || !(CHUNK_SIZE..MAX_USER_ADDR).contains(&addr) {
            return u64::MAX;
        }
        let end = addr.saturating_add(len).min(MAX_USER_ADDR);
        if end <= addr {
            return u64::MAX;
        }
        let first_chunk = addr >> CHUNK_SHIFT;
        let last_chunk = (end - 1) >> CHUNK_SHIFT;
        let mut best = self.global_dirty_until.load(Ordering::Acquire);
        for chunk in first_chunk..=last_chunk {
            best = best.max(self.load_chunk_epoch(chunk));
        }
        best
    }

    pub fn record_elide(&self, asks: u64, spans: u64, bytes: u64) {
        if asks != 0 {
            self.stat_elided_ask.fetch_add(asks, Ordering::Relaxed);
        }
        if spans != 0 {
            self.stat_elided_spans.fetch_add(spans, Ordering::Relaxed);
        }
        if bytes != 0 {
            self.stat_elided_bytes.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    pub fn record_verify(&self, checked: u64, clean_match: u64) {
        if checked != 0 {
            self.stat_verify_checked.fetch_add(checked, Ordering::Relaxed);
        }
        if clean_match != 0 {
            self.stat_verify_clean_match.fetch_add(clean_match, Ordering::Relaxed);
        }
    }

    /// Notes a missed dirty write observed under `VICTORY_W6_ENGINE_DIRTY_VERIFY=1` and
    /// latches `tainted = true` so skipping remains disallowed until 0 misses are proven.
    pub fn note_verify_miss(&self, bytes: u64) {
        self.tainted.store(true, Ordering::Release);
        self.stat_verify_misses.fetch_add(1, Ordering::Relaxed);
        self.stat_verify_missed_bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn stats_snapshot(&self) -> DirtyStats {
        DirtyStats {
            marks: self.stat_marks.load(Ordering::Relaxed),
            bytes_marked: self.stat_bytes_marked.load(Ordering::Relaxed),
            fast_hits: self.stat_fast_hits.load(Ordering::Relaxed),
            fetch_ors: self.stat_fetch_ors.load(Ordering::Relaxed),
            drains: self.stat_drains.load(Ordering::Relaxed),
            drained_chunks: self.stat_drained_chunks.load(Ordering::Relaxed),
            host_marks: self.stat_host_marks.load(Ordering::Relaxed),
            host_resyncs: self.stat_host_resyncs.load(Ordering::Relaxed),
            elided_ask: self.stat_elided_ask.load(Ordering::Relaxed),
            elided_spans: self.stat_elided_spans.load(Ordering::Relaxed),
            elided_bytes: self.stat_elided_bytes.load(Ordering::Relaxed),
            verify_checked: self.stat_verify_checked.load(Ordering::Relaxed),
            verify_clean_match: self.stat_verify_clean_match.load(Ordering::Relaxed),
            verify_misses: self.stat_verify_misses.load(Ordering::Relaxed),
            verify_missed_bytes: self.stat_verify_missed_bytes.load(Ordering::Relaxed),
        }
    }
}

impl Drop for DirtyTracker {
    fn drop(&mut self) {
        for slot in &mut self.bitmap_root {
            let p = *slot.get_mut();
            if !p.is_null() {
                // SAFETY: `&mut self` has unique ownership of all published leaves.
                unsafe { dealloc(p.cast(), Layout::new::<BitmapLeaf>()) };
            }
        }
        for l0_slot in &mut self.epoch_root {
            let l1_ptr = *l0_slot.get_mut();
            if !l1_ptr.is_null() {
                // SAFETY: unique ownership under `&mut self`.
                let l1 = unsafe { &mut *l1_ptr };
                for l1_slot in &mut l1.slots {
                    let l2_ptr = *l1_slot.get_mut();
                    if !l2_ptr.is_null() {
                        // SAFETY: unique ownership under `&mut self`.
                        unsafe { dealloc(l2_ptr.cast(), Layout::new::<EpochL2>()) };
                    }
                }
                // SAFETY: unique ownership under `&mut self`.
                unsafe { dealloc(l1_ptr.cast(), Layout::new::<EpochL1>()) };
            }
        }
    }
}

#[inline(always)]
const fn bitrange_mask(lo: usize, hi: usize) -> u64 {
    debug_assert!(lo < 64 && hi <= 64 && lo < hi);
    let count = hi - lo;
    if count >= 64 {
        u64::MAX
    } else {
        ((1u64 << count) - 1) << lo
    }
}

/// Process-wide dirty tracker shared between `victory-loader::rage_hook` and `victory-gpu::host`.
pub static GLOBAL_TRACKER: DirtyTracker = DirtyTracker::new();

#[inline(always)]
pub fn is_recording() -> bool {
    GLOBAL_TRACKER.is_recording()
}

#[inline]
pub fn set_recording(on: bool) {
    GLOBAL_TRACKER.set_recording(on);
}

#[inline]
pub fn mark_dirty_range(addr: usize, len: usize) {
    GLOBAL_TRACKER.mark_dirty_range(addr, len);
}

#[inline]
pub fn mark_host_dirty_range(addr: usize, len: usize) {
    GLOBAL_TRACKER.mark_host_dirty_range(addr, len);
}

pub fn set_phase_state(enabled: bool, verify: bool) {
    GLOBAL_TRACKER.set_phase_state(enabled, verify);
}

pub fn stats_snapshot() -> DirtyStats {
    GLOBAL_TRACKER.stats_snapshot()
}

// ---------------------------------------------------------------------------
// C-ABI FFI shims linked transitively by `victory-gpu` (`victory-pipeline` -> `victory-core`)
// without editing `crates/victory-gpu/Cargo.toml`.
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_set_phase(enabled: u8, verify: u8) {
    GLOBAL_TRACKER.set_phase_state(enabled != 0, verify != 0);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_begin_submit() -> u64 {
    GLOBAL_TRACKER.begin_submit()
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_mark_host(addr: usize, len: usize) {
    GLOBAL_TRACKER.mark_host_dirty_range(addr, len);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_mark_global(until_seq: u64) {
    GLOBAL_TRACKER.mark_global_dirty(until_seq);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_note_host_resync() {
    GLOBAL_TRACKER.note_host_resync();
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_invalidate_reseed() -> u64 {
    GLOBAL_TRACKER.invalidate_reseed()
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_reseed_epoch() -> u64 {
    GLOBAL_TRACKER.reseed_epoch()
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_current_seq() -> u64 {
    GLOBAL_TRACKER.current_seq()
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_is_range_clean(
    addr: usize,
    len: usize,
    synced_seq: u64,
    reseed_epoch: u64,
) -> u8 {
    u8::from(GLOBAL_TRACKER.is_range_clean(addr, len, synced_seq, reseed_epoch))
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_is_recording() -> u8 {
    u8::from(GLOBAL_TRACKER.is_recording())
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_is_skipping_active() -> u8 {
    u8::from(GLOBAL_TRACKER.is_skipping_active())
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_is_tainted() -> u8 {
    u8::from(GLOBAL_TRACKER.is_tainted())
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_record_elide(asks: u64, spans: u64, bytes: u64) {
    GLOBAL_TRACKER.record_elide(asks, spans, bytes);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_record_verify(checked: u64, clean_match: u64) {
    GLOBAL_TRACKER.record_verify(checked, clean_match);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_dirty_hints_note_miss(bytes: u64) {
    GLOBAL_TRACKER.note_verify_miss(bytes);
}

/// Writes 15 `u64` stat fields into `out_15_u64` matching `DirtyStats` order.
///
/// # Safety
/// `out_15_u64` must be non-null and writable for at least `15 * size_of::<u64>()` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn victory_dirty_hints_snapshot_stats(out_15_u64: *mut u64) {
    if out_15_u64.is_null() {
        return;
    }
    let s = GLOBAL_TRACKER.stats_snapshot();
    let vals = [
        s.marks,
        s.bytes_marked,
        s.fast_hits,
        s.fetch_ors,
        s.drains,
        s.drained_chunks,
        s.host_marks,
        s.host_resyncs,
        s.elided_ask,
        s.elided_spans,
        s.elided_bytes,
        s.verify_checked,
        s.verify_clean_match,
        s.verify_misses,
        s.verify_missed_bytes,
    ];
    // SAFETY: caller guarantees `out_15_u64` holds 15 `u64` elements.
    unsafe {
        std::ptr::copy_nonoverlapping(vals.as_ptr(), out_15_u64, vals.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_before_fetch_or_hits_fast_path_and_cross_boundaries() {
        let t = DirtyTracker::boxed();
        t.set_phase_state(true, false);
        let reseed = t.reseed_epoch();

        // Single 64 KiB chunk write: first mark does fetch_or, repeat marks hit read-only fast path.
        let base = 0x2_0000_0000usize;
        t.mark_dirty_range(base + 0x100, 64);
        t.mark_dirty_range(base + 0x200, 128);
        t.mark_dirty_range(base + 0x4000, 256);

        let st = t.stats_snapshot();
        assert_eq!(st.fetch_ors, 1);
        assert_eq!(st.fast_hits, 2);

        // Live bit immediately blocks clean check even before `begin_submit`.
        assert!(!t.is_range_clean(base, CHUNK_SIZE, 10, reseed));

        // Drain at seq=1 stamps dirty_until = 1 + DEFAULT_GRACE_SUBMISSIONS (65).
        // `invalidate_reseed` on `set_phase_state(true, false)` also sets `global_dirty_until = 65`.
        let seq1 = t.begin_submit();
        assert_eq!(seq1, 1);
        assert!(!t.is_range_clean(base, CHUNK_SIZE, seq1, reseed));

        // Neighboring clean chunk stays blocked through `global_dirty_until = 65`, then settles cleanly.
        assert!(!t.is_range_clean(base + CHUNK_SIZE, CHUNK_SIZE, seq1, reseed));
        let mut last_seq = seq1;
        for _ in 0..DEFAULT_GRACE_SUBMISSIONS {
            assert!(!t.is_range_clean(base, CHUNK_SIZE, last_seq, reseed));
            last_seq = t.begin_submit();
        }
        assert_eq!(last_seq, 1 + DEFAULT_GRACE_SUBMISSIONS);
        assert!(t.is_range_clean(base, CHUNK_SIZE, last_seq, reseed));
        assert!(t.is_range_clean(base + CHUNK_SIZE, CHUNK_SIZE, last_seq, reseed));

        // Multi-word / 4 GiB boundary write near 0x3_FFFF_0000..0x4_0002_0000.
        let cross = 0x3_FFFF_0000usize;
        t.mark_dirty_range(cross, 3 * CHUNK_SIZE);
        let seq_cross = t.begin_submit();
        assert!(!t.is_range_clean(cross, CHUNK_SIZE, last_seq, reseed));
        assert!(!t.is_range_clean(cross + 2 * CHUNK_SIZE, CHUNK_SIZE, last_seq, reseed));
        assert!(t.is_range_clean(cross + 3 * CHUNK_SIZE, CHUNK_SIZE, last_seq, reseed));
        assert_eq!(seq_cross, last_seq + 1);
    }

    #[test]
    fn inactive_recording_is_noop_and_ab_toggle_bumps_reseed() {
        let t = DirtyTracker::boxed();
        let addr = 0x1_8000_0000usize;

        // Default OFF ignores writes.
        assert!(!t.is_recording());
        assert!(!t.is_skipping_active());
        t.mark_dirty_range(addr, 4096);
        assert_eq!(t.stats_snapshot().marks, 0);

        let e0 = t.reseed_epoch();
        t.set_phase_state(true, false);
        let e1 = t.reseed_epoch();
        assert!(e1 > e0);
        assert!(t.is_skipping_active());

        // Old epoch cannot pass clean check after 0 -> 1 toggle.
        let s1 = t.begin_submit();
        assert!(!t.is_range_clean(addr, 4096, s1, e0));
        assert!(!t.is_range_clean(addr, 4096, 0, e1));

        // 1 -> 0 -> 1 again bumps reseed epoch and forces fresh sync.
        t.set_phase_state(false, false);
        assert!(!t.is_skipping_active());
        t.set_phase_state(true, false);
        let e2 = t.reseed_epoch();
        assert!(e2 > e1);
        assert!(!t.is_range_clean(addr, 4096, s1, e1));
    }

    #[test]
    fn verify_miss_taints_skipping_forever() {
        let t = DirtyTracker::boxed();
        t.set_phase_state(true, true);
        assert!(!t.is_skipping_active(), "verify mode must never skip");

        t.note_verify_miss(4096);
        t.set_phase_state(true, false);
        assert!(t.is_tainted());
        assert!(!t.is_skipping_active(), "tainted tracker must stay disabled");
    }

    #[test]
    fn invalid_and_unaligned_bounds_are_safe() {
        let t = DirtyTracker::boxed();
        t.set_phase_state(true, false);
        t.mark_dirty_range(0, 1024);
        t.mark_dirty_range(0x5000, 1024);
        t.mark_dirty_range(0x2_0000_0000, 0);
        t.mark_dirty_range(usize::MAX - 32, 4096);
        assert_eq!(t.stats_snapshot().marks, 0);
        assert!(!t.is_range_clean(0x1000, 64, 1, t.reseed_epoch()));
        assert!(t.is_range_clean(0x2_0000_0000, 0, 1, t.reseed_epoch()));
    }
}
