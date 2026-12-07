//! Clean-room lock-free producer -> COPY-queue dirty span tracker for the
//! 174 MiB RAGE 9 Unified Graphics Heap (`VICTORY_FED_HEAP`).
//!
//! Architecture:
//! - RAGE 9 allocates one `185 MiB` (`0x0b90_0000`) 32-bit reservation (`kind = 0x4_2000`):
//!   - `[0x0000_0000, 0x00b0_0000)` (`11 MiB`): CPU-only prefix (never uploaded to GPU).
//!   - `[0x00b0_0000, 0x09e0_0000)` (`147 MiB`): Regions 2 & 3 (per-frame Gfx/Cs context chunk
//!     arenas, dynamic VB/IB streams, 6 double-ended constant rings, two 48B record pools, and
//!     persistent Material CB pool).
//!   - `[0x09e0_0000, 0x0b90_0000)` (`27 MiB`): Region 4 shader-visible descriptor heap
//!     (translated directly by `victory-gpu::descriptor`, excluded from buffer DMA once
//!     `set_descriptor_region_start` is called).
//! - At `1 KiB` (`1024 B`) block granularity, the entire `174 MiB` tail maps to `178,176` bits =
//!   `2,784` `AtomicU64` words = **`21.75 KiB`** (100% L1D-cache resident, zero heap allocation,
//!   zero ring overflow under teleport/streaming bursts, test-before-`fetch_or` deduplication,
//!   zero locks, zero `VirtualQuery`, and 100% Windows Fiber / SEH safe).

use std::sync::{OnceLock, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// `11 MiB` CPU-only prefix at the start of the `185 MiB` unified graphics reservation.
pub const FED_HEAP_PREFIX_BYTES: usize = 0x00b0_0000;
/// `185 MiB` total reservation requested by RAGE 9 (`XMemVirtualAlloc`, `kind = 0x4_2000`).
pub const FED_HEAP_TOTAL_BYTES: usize = 0x0b90_0000;
/// `174 MiB` GPU-visible tail (`FED_HEAP_TOTAL_BYTES - FED_HEAP_PREFIX_BYTES`).
pub const FED_HEAP_TAIL_BYTES: usize = 0x0ae0_0000;
/// `27 MiB` shader-visible descriptor heap at the end of the `174 MiB` tail (Region 4).
pub const FED_HEAP_DEFAULT_DESC_BYTES: usize = 0x01b0_0000;
/// `147 MiB` buffer-backed span inside the `174 MiB` tail (`Regions 2 & 3`).
pub const FED_HEAP_DEFAULT_DMA_BYTES: usize = FED_HEAP_TAIL_BYTES - FED_HEAP_DEFAULT_DESC_BYTES;

/// Log2 of dirty block size (`2^10 = 1024 B = 1 KiB`, an exact multiple of 256B CBV alignment).
pub const FED_BLOCK_SHIFT: usize = 10;
/// Dirty block size in bytes (`1024 B`).
pub const FED_BLOCK_BYTES: usize = 1 << FED_BLOCK_SHIFT;
/// Total `1 KiB` blocks covering the `174 MiB` tail (`178,176`).
pub const FED_BLOCKS: usize = FED_HEAP_TAIL_BYTES >> FED_BLOCK_SHIFT;
/// Total `AtomicU64` bitmap words covering `FED_BLOCKS` (`2,784` words = `22,272` bytes).
pub const FED_WORDS: usize = FED_BLOCKS / 64;
/// Total `AtomicU64` 2nd-level summary words covering `FED_WORDS` (`44` words = `352` bytes).
pub const FED_SUMMARY_WORDS: usize = FED_WORDS.div_ceil(64);
/// Maximum number of disjoint `GetWriteWatch`-owned exclusion bands handled on the stack.
pub const FED_MAX_BANDS: usize = 16;

/// Half-open virtual-address interval `[lo, hi)` owned by an independent band sync
/// (e.g. `GetWriteWatch` on `g390`, `Ring1Top`, or `Reg2`) and excluded from producer staging
/// and duplicate `DIRTY_WORDS` marking when `VICTORY_FED_BAND_EXCLUSION=1`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FedBand {
    pub lo: usize,
    pub hi: usize,
}

/// Default coalescing gap in `1 KiB` blocks (`0` = merge strictly contiguous dirty blocks only;
/// NEVER bridge clean gaps because clean slots inside the `174 MiB` `DEFAULT` heap may hold
/// GPU-written UAV outputs that stale CPU RAM would overwrite).
pub const FED_DEFAULT_COALESCE_GAP_BLOCKS: usize = 0;

#[cfg(windows)]
const OS_PAGE_SHIFT: usize = 12;
#[cfg(windows)]
const OS_PAGE_BYTES: usize = 1 << OS_PAGE_SHIFT; // 4096 B = 4 x 1 KiB blocks

#[cfg(windows)]
const WRITE_WATCH_FLAG_RESET: u32 = 0x01;

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetWriteWatch(
        dwFlags: u32,
        lpBaseAddress: *const core::ffi::c_void,
        dwRegionSize: usize,
        lpAddresses: *mut *mut core::ffi::c_void,
        lpdwCount: *mut usize,
        lpdwGranularity: *mut u32,
    ) -> u32;
    fn ResetWriteWatch(lpBaseAddress: *const core::ffi::c_void, dwRegionSize: usize) -> u32;
}

/// Operating mode of `VICTORY_FED_HEAP` (`Off` by default).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FedHeapMode {
    /// `VICTORY_FED_HEAP=0` or unset: disabled (stock path).
    #[default]
    Off = 0,
    /// `VICTORY_FED_HEAP=1` / `on` / `hooks`: engine hooks + `.data` cursor harvester feed the
    /// `174 MiB` `DEFAULT` buffer over the dedicated `COPY` queue with zero `GetWriteWatch` on the
    /// main heap.
    On = 1,
    /// `VICTORY_FED_HEAP=verify` / `audit`: runs `On` path and audits via `GetWriteWatch(RESET)`
    /// at every submit, counting and auto-healing any unhooked 4 KiB page before upload.
    Verify = 2,
    /// `VICTORY_FED_HEAP=watch`: feeds the `174 MiB` `DEFAULT` buffer + `COPY` queue purely via
    /// `GetWriteWatch(RESET)` (diagnostic baseline isolating `DEFAULT + COPY` from engine hooks).
    Watch = 3,
    /// `VICTORY_FED_HEAP=live`: production zero-old-path mode — drives the `174 MiB` `DEFAULT`
    /// heap purely from producer hooks + `.data` ring/pool harvesters + surgical sub-slice
    /// watchers with ZERO full-heap `GetWriteWatch` audit and old compare/copy_back/guard paths
    /// bypassed on covered ranges.
    Live = 4,
}

/// Contiguous dirty byte range relative to `tail_base` (`0..FED_HEAP_TAIL_BYTES`).
/// Both `offset` and `len` are multiples of `1024 B` (except possibly if clamped to a non-1KiB
/// `dma_limit`, which in RAGE 9 is 64 KiB-aligned), guaranteeing 256B CBV & 16B raw alignment.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FedSpan {
    pub offset: u32,
    pub len: u32,
}

/// Cumulative lock-free telemetry counters for `[NIGHT:FED]` 1 Hz reporting.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FedStatsSnapshot {
    pub marks: u64,
    pub bytes_marked: u64,
    pub fast_hits: u64,
    pub cursor_harvests: u64,
    pub submits_drained: u64,
    pub spans_emitted: u64,
    pub bytes_emitted: u64,
    pub mat_watch_pages: u64,
    pub verify_announced_pages: u64,
    pub verify_missed_pages: u64,
    pub last_missed_offset: u64,
}

/// Parses a `VICTORY_FED_HEAP` specification string into [`FedHeapMode`].
pub fn parse_mode(raw: Option<&str>) -> FedHeapMode {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("live") => FedHeapMode::Live,
        Some("1" | "on" | "true" | "hooks" | "fed") => FedHeapMode::On,
        Some("verify" | "audit" | "check") => FedHeapMode::Verify,
        Some("watch" | "writewatch") => FedHeapMode::Watch,
        _ => FedHeapMode::Off,
    }
}

static MODE_OVERRIDE: AtomicU8 = AtomicU8::new(0xFF);

/// Active [`FedHeapMode`] for this process (`VICTORY_FED_HEAP`, default `Off`).
#[inline]
pub fn mode() -> FedHeapMode {
    let ov = MODE_OVERRIDE.load(Ordering::Relaxed);
    if ov != 0xFF {
        return match ov {
            1 => FedHeapMode::On,
            2 => FedHeapMode::Verify,
            3 => FedHeapMode::Watch,
            4 => FedHeapMode::Live,
            _ => FedHeapMode::Off,
        };
    }
    static MODE: OnceLock<FedHeapMode> = OnceLock::new();
    *MODE.get_or_init(|| parse_mode(std::env::var("VICTORY_FED_HEAP").ok().as_deref()))
}

/// Whether `VICTORY_FED_HEAP` is active (`On`, `Verify`, `Watch`, or `Live`).
#[inline]
pub fn is_enabled() -> bool {
    mode() != FedHeapMode::Off
}

/// Whether `VICTORY_FED_HEAP=live` production mode is active.
#[inline]
pub fn is_live() -> bool {
    mode() == FedHeapMode::Live
}

static BAND_EXCLUSION_OVERRIDE: AtomicU8 = AtomicU8::new(0xFF);
static BAND_EXCLUSION_LOGGED: AtomicBool = AtomicBool::new(false);

/// Parses a default-OFF boolean flag (`1 | on | true | yes`).
pub fn parse_bool_default_off(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "on" | "true" | "yes")
    )
}

/// Whether `VICTORY_FED_BAND_EXCLUSION=1` is enabled (default OFF `false`).
#[inline]
pub fn band_exclusion_enabled() -> bool {
    let ov = BAND_EXCLUSION_OVERRIDE.load(Ordering::Relaxed);
    if ov != 0xFF {
        return ov != 0;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_bool_default_off(std::env::var("VICTORY_FED_BAND_EXCLUSION").ok().as_deref())
    })
}

/// Test-only helper to override [`band_exclusion_enabled()`] without mutating process env vars.
pub fn set_band_exclusion_override_for_test(override_on: Option<bool>) {
    let raw = match override_on {
        None => 0xFF,
        Some(false) => 0,
        Some(true) => 1,
    };
    BAND_EXCLUSION_OVERRIDE.store(raw, Ordering::SeqCst);
}

/// Returns `true` at most once per process when `VICTORY_FED_BAND_EXCLUSION=1` is active so
/// callers emit the startup log line exactly once after tracing is initialized.
pub fn take_band_exclusion_log_once() -> bool {
    band_exclusion_enabled() && !BAND_EXCLUSION_LOGGED.swap(true, Ordering::AcqRel)
}

/// Sorts and merges overlapping or touching `(lo, hi)` intervals into strictly disjoint,
/// ascending [`FedBand`] intervals (`lo < hi` and `bands[i].hi < bands[i + 1].lo`).
pub fn normalize_bands(raw: &[(usize, usize)]) -> Vec<FedBand> {
    let mut sorted: Vec<FedBand> = raw
        .iter()
        .copied()
        .filter(|&(lo, hi)| lo < hi)
        .map(|(lo, hi)| FedBand { lo, hi })
        .collect();
    sorted.sort_unstable_by(|a, b| a.lo.cmp(&b.lo).then_with(|| a.hi.cmp(&b.hi)));
    let mut merged: Vec<FedBand> = Vec::with_capacity(sorted.len());
    for b in sorted {
        if let Some(last) = merged.last_mut()
            && b.lo <= last.hi
        {
            if b.hi > last.hi {
                last.hi = b.hi;
            }
        } else {
            merged.push(b);
        }
    }
    merged
}

/// Pure interval subtraction of sorted disjoint `bands` from `[lo, hi)` into a fixed stack
/// array `out`. Returns `Some((n_fragments, excluded_bytes))` on success, or `None` if the
/// result would exceed `FED_MAX_BANDS` fragments (caller falls back to [`subtract_bands_slice_vec`]).
pub fn subtract_bands_slice(
    lo: usize,
    hi: usize,
    bands: &[FedBand],
    out: &mut [FedBand; FED_MAX_BANDS],
) -> Option<(usize, usize)> {
    if lo >= hi {
        return Some((0, 0));
    }
    let mut cur = lo;
    let mut n = 0usize;
    let mut kept = 0usize;
    for b in bands {
        if b.hi <= cur {
            continue;
        }
        if b.lo >= hi {
            break;
        }
        if b.lo > cur {
            if n >= FED_MAX_BANDS {
                return None;
            }
            out[n] = FedBand { lo: cur, hi: b.lo };
            n += 1;
            kept += b.lo - cur;
        }
        cur = cur.max(b.hi);
        if cur >= hi {
            break;
        }
    }
    if cur < hi {
        if n >= FED_MAX_BANDS {
            return None;
        }
        out[n] = FedBand { lo: cur, hi };
        n += 1;
        kept += hi - cur;
    }
    Some((n, (hi - lo) - kept))
}

/// Pure interval subtraction of sorted disjoint `bands` from `[lo, hi)` into `out: &mut Vec<FedBand>`.
/// Returns `excluded_bytes`. Never drops or merges across excluded bands.
pub fn subtract_bands_slice_vec(
    lo: usize,
    hi: usize,
    bands: &[FedBand],
    out: &mut Vec<FedBand>,
) -> usize {
    out.clear();
    if lo >= hi {
        return 0;
    }
    let mut cur = lo;
    let mut kept = 0usize;
    for b in bands {
        if b.hi <= cur {
            continue;
        }
        if b.lo >= hi {
            break;
        }
        if b.lo > cur {
            out.push(FedBand { lo: cur, hi: b.lo });
            kept += b.lo - cur;
        }
        cur = cur.max(b.hi);
        if cur >= hi {
            break;
        }
    }
    if cur < hi {
        out.push(FedBand { lo: cur, hi });
        kept += hi - cur;
    }
    (hi - lo) - kept
}

/// Read-mostly disjoint VA band registry (`VICTORY_FED_BAND_EXCLUSION=1`).
/// Mirrors `larp.exe` `heapfeed_register_band` (`0001403e0ad0`) + `heapfeed_emit_range`
/// (`0001403e02d0:166-225`) with a lock-free `count == 0` fast-path.
pub struct BandExclusionTable {
    bands: RwLock<Vec<FedBand>>,
    count: AtomicUsize,
}

impl BandExclusionTable {
    pub const fn new() -> Self {
        Self {
            bands: RwLock::new(Vec::new()),
            count: AtomicUsize::new(0),
        }
    }

    pub fn register(&self, raw: &[(usize, usize)]) {
        let norm = normalize_bands(raw);
        {
            let cur = self.bands.read().unwrap_or_else(|e| e.into_inner());
            if *cur == norm {
                return;
            }
        }
        let mut cur = self.bands.write().unwrap_or_else(|e| e.into_inner());
        let len = norm.len();
        *cur = norm;
        self.count.store(len, Ordering::Release);
    }

    pub fn clear(&self) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut cur = self.bands.write().unwrap_or_else(|e| e.into_inner());
        cur.clear();
        self.count.store(0, Ordering::Release);
    }

    pub fn snapshot(&self) -> Vec<FedBand> {
        if self.count.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        self.bands.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Subtracts registered bands from `[lo, hi)` into a stack buffer when
    /// `band_exclusion_enabled()` is `true`. Returns `None` only if more than
    /// [`FED_MAX_BANDS`] fragments are produced (caller uses [`Self::subtract_vec`]).
    #[inline]
    pub fn subtract_into(
        &self,
        lo: usize,
        hi: usize,
        out: &mut [FedBand; FED_MAX_BANDS],
    ) -> Option<(usize, usize)> {
        if lo >= hi {
            return Some((0, 0));
        }
        if !band_exclusion_enabled() || self.count.load(Ordering::Acquire) == 0 {
            out[0] = FedBand { lo, hi };
            return Some((1, 0));
        }
        let guard = self.bands.read().unwrap_or_else(|e| e.into_inner());
        subtract_bands_slice(lo, hi, &guard, out)
    }

    /// Subtracts registered bands from `[lo, hi)` into `out` when `band_exclusion_enabled()`
    /// is `true`. Returns `excluded_bytes`.
    pub fn subtract_vec(&self, lo: usize, hi: usize, out: &mut Vec<FedBand>) -> usize {
        out.clear();
        if lo >= hi {
            return 0;
        }
        if !band_exclusion_enabled() || self.count.load(Ordering::Acquire) == 0 {
            out.push(FedBand { lo, hi });
            return 0;
        }
        let guard = self.bands.read().unwrap_or_else(|e| e.into_inner());
        subtract_bands_slice_vec(lo, hi, &guard, out)
    }
}

impl Default for BandExclusionTable {
    fn default() -> Self {
        Self::new()
    }
}

#[repr(align(64))]
struct AlignedBitmap([AtomicU64; FED_WORDS]);

/// 2nd-level dirty summary bitmap (`44` `AtomicU64` words = `352` bytes):
/// bit `(w_idx & 63)` of `words[w_idx >> 6]` is set whenever `dirty.0[w_idx]` is written.
/// Allows `has_dirty_blocks()` and `drain_*` to skip clean `4 MiB` superblocks in 1 load.
#[repr(align(64))]
pub struct DirtySummary([AtomicU64; FED_SUMMARY_WORDS]);

impl DirtySummary {
    pub const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; FED_SUMMARY_WORDS])
    }

    #[inline]
    pub fn mark_word(&self, w_idx: usize) {
        let s_idx = w_idx >> 6;
        let s_bit = 1u64 << (w_idx & 63);
        let slot = &self.0[s_idx];
        if (slot.load(Ordering::Acquire) & s_bit) == 0 {
            slot.fetch_or(s_bit, Ordering::Release);
        }
    }

    #[inline]
    pub fn is_word_marked(&self, w_idx: usize) -> bool {
        let s_idx = w_idx >> 6;
        let s_bit = 1u64 << (w_idx & 63);
        (self.0[s_idx].load(Ordering::Relaxed) & s_bit) != 0
    }
}

impl Default for DirtySummary {
    fn default() -> Self {
        Self::new()
    }
}

pub struct FedHeapTracker {
    alloc_base: AtomicUsize,
    alloc_len: AtomicUsize,
    tail_base: AtomicUsize,
    dma_limit: AtomicUsize,
    desc_seeded: AtomicBool,
    harvester: AtomicUsize,
    dirty: AlignedBitmap,
    dirty_summary: DirtySummary,
    band_table: BandExclusionTable,
    stat_marks: AtomicU64,
    stat_bytes_marked: AtomicU64,
    stat_fast_hits: AtomicU64,
    stat_cursor_harvests: AtomicU64,
    stat_submits_drained: AtomicU64,
    stat_spans_emitted: AtomicU64,
    stat_bytes_emitted: AtomicU64,
    stat_mat_watch_pages: AtomicU64,
    stat_verify_announced_pages: AtomicU64,
    stat_verify_missed_pages: AtomicU64,
    stat_last_missed_offset: AtomicU64,
    verify_miss_mb: [AtomicU64; 174],
}

impl FedHeapTracker {
    pub const fn new() -> Self {
        Self {
            alloc_base: AtomicUsize::new(0),
            alloc_len: AtomicUsize::new(0),
            tail_base: AtomicUsize::new(0),
            dma_limit: AtomicUsize::new(FED_HEAP_TAIL_BYTES),
            desc_seeded: AtomicBool::new(false),
            harvester: AtomicUsize::new(0),
            dirty: AlignedBitmap([const { AtomicU64::new(0) }; FED_WORDS]),
            dirty_summary: DirtySummary::new(),
            band_table: BandExclusionTable::new(),
            stat_marks: AtomicU64::new(0),
            stat_bytes_marked: AtomicU64::new(0),
            stat_fast_hits: AtomicU64::new(0),
            stat_cursor_harvests: AtomicU64::new(0),
            stat_submits_drained: AtomicU64::new(0),
            stat_spans_emitted: AtomicU64::new(0),
            stat_bytes_emitted: AtomicU64::new(0),
            stat_mat_watch_pages: AtomicU64::new(0),
            stat_verify_announced_pages: AtomicU64::new(0),
            stat_verify_missed_pages: AtomicU64::new(0),
            stat_last_missed_offset: AtomicU64::new(0),
            verify_miss_mb: [const { AtomicU64::new(0) }; 174],
        }
    }

    pub fn register_region(&self, alloc_base: usize, total_len: usize) {
        if alloc_base == 0 || total_len <= FED_HEAP_PREFIX_BYTES {
            return;
        }
        let tail_len = (total_len - FED_HEAP_PREFIX_BYTES).min(FED_HEAP_TAIL_BYTES);
        let tail = alloc_base.saturating_add(FED_HEAP_PREFIX_BYTES);
        self.alloc_base.store(alloc_base, Ordering::Release);
        self.alloc_len.store(total_len, Ordering::Release);
        self.dma_limit.store(tail_len, Ordering::Release);
        self.desc_seeded.store(false, Ordering::Release);
        self.tail_base.store(tail, Ordering::Release);

        #[cfg(windows)]
        if matches!(mode(), FedHeapMode::Verify | FedHeapMode::Watch) {
            // Reset kernel write-watch state before seeding the full initial upload so subsequent
            // `GetWriteWatch` queries reflect only post-registration writes.
            unsafe {
                let _ = ResetWriteWatch(tail as *const core::ffi::c_void, tail_len);
            }
        }

        // Seed initial state across `[0, tail_len)` so any pre-populated headers/zeros upload once.
        self.mark_offset_range_inner(0, tail_len, false);
    }

    #[inline]
    pub fn alloc_range(&self) -> Option<(usize, usize)> {
        let base = self.alloc_base.load(Ordering::Acquire);
        let len = self.alloc_len.load(Ordering::Acquire);
        (base != 0 && len != 0).then_some((base, len))
    }

    #[inline]
    pub fn tail_range(&self) -> Option<(usize, usize)> {
        let tail = self.tail_base.load(Ordering::Acquire);
        let total = self.alloc_len.load(Ordering::Acquire);
        if tail == 0 || total <= FED_HEAP_PREFIX_BYTES {
            return None;
        }
        Some((tail, (total - FED_HEAP_PREFIX_BYTES).min(FED_HEAP_TAIL_BYTES)))
    }

    #[inline]
    pub fn dma_limit_bytes(&self) -> usize {
        self.dma_limit.load(Ordering::Acquire)
    }

    /// Records RAGE 9's Region-4 descriptor heap base (`[title + 0x75df150]`).
    /// NOTE: `reg4_desc` sits at `+74 MiB` (`0x4a00000`), NOT `+147 MiB` — actual GPU buffers
    /// still live above `reg4_desc` inside the upper `100 MiB` of the `174 MiB` tail!
    /// Truncating `dma_limit` to `74 MiB` left `74..174 MiB` zeroed on the GPU (solid blue/white
    /// 3D world + 363-966 ms GPU indirect explosion). Keep full `FED_HEAP_TAIL_BYTES` (`174 MiB`)
    /// active unless `VICTORY_FED_HEAP_CLIP_DESC=1` is explicitly requested.
    pub fn set_descriptor_region_start(&self, desc_va: usize) {
        let tail = self.tail_base.load(Ordering::Acquire);
        if tail == 0 || desc_va <= tail {
            return;
        }
        let off = (desc_va - tail) & !(FED_BLOCK_BYTES - 1);
        if off == 0 || off >= FED_HEAP_TAIL_BYTES {
            return;
        }
        if std::env::var_os("VICTORY_FED_HEAP_CLIP_DESC").is_some_and(|v| v == "1") {
            self.dma_limit.store(off, Ordering::Release);
        }
        self.desc_seeded.store(true, Ordering::Release);
    }

    #[inline]
    pub fn is_descriptor_region_seeded(&self) -> bool {
        self.desc_seeded.load(Ordering::Acquire)
    }

    pub fn set_pre_submit_harvester(&self, f: Option<fn()>) {
        let ptr = f.map_or(0, |cb| cb as usize);
        self.harvester.store(ptr, Ordering::Release);
    }

    /// Hot-path producer mark for `[addr, addr + len)` in virtual address space.
    #[inline]
    pub fn mark_range(&self, addr: usize, len: usize) {
        if len == 0 {
            return;
        }
        let tail = self.tail_base.load(Ordering::Relaxed);
        if tail == 0 {
            return;
        }
        let limit = self.dma_limit.load(Ordering::Relaxed);
        let end = addr.saturating_add(len);
        let heap_end = tail.saturating_add(limit);
        if end <= tail || addr >= heap_end {
            return;
        }
        let clamped_lo = addr.max(tail) - tail;
        let clamped_hi = end.min(heap_end) - tail;
        if clamped_hi > clamped_lo {
            self.mark_offset_range_inner(clamped_lo, clamped_hi - clamped_lo, true);
        }
    }

    /// Hot-path producer mark for `[addr, addr + len)` that subtracts registered exclusion
    /// bands when `VICTORY_FED_BAND_EXCLUSION=1`.
    #[inline]
    pub fn mark_range_excluding_bands(&self, addr: usize, len: usize) {
        if len == 0 {
            return;
        }
        if !band_exclusion_enabled() || self.band_table.is_empty() {
            self.mark_range(addr, len);
            return;
        }
        let end = addr.saturating_add(len);
        let mut stack = [FedBand::default(); FED_MAX_BANDS];
        if let Some((n, _excluded)) = self.band_table.subtract_into(addr, end, &mut stack) {
            for f in &stack[..n] {
                self.mark_range(f.lo, f.hi - f.lo);
            }
        } else {
            let mut spill = Vec::with_capacity(FED_MAX_BANDS * 2);
            let _ = self.band_table.subtract_vec(addr, end, &mut spill);
            for f in &spill {
                self.mark_range(f.lo, f.hi - f.lo);
            }
        }
    }

    #[inline]
    pub fn band_table(&self) -> &BandExclusionTable {
        &self.band_table
    }

    /// Marks `[offset, offset + len)` relative to `tail_base`.
    #[inline]
    pub fn mark_offset_range(&self, offset: usize, len: usize) {
        self.mark_offset_range_inner(offset, len, true);
    }

    #[inline]
    fn mark_offset_range_inner(&self, offset: usize, len: usize, count_stats: bool) {
        let limit = self.dma_limit.load(Ordering::Relaxed).min(FED_HEAP_TAIL_BYTES);
        if len == 0 || offset >= limit {
            return;
        }
        let end = offset.saturating_add(len).min(limit);
        if end <= offset {
            return;
        }
        let first_block = offset >> FED_BLOCK_SHIFT;
        let last_block = (end - 1) >> FED_BLOCK_SHIFT;
        let first_word = first_block >> 6;
        let last_word = last_block >> 6;

        let mut all_already_set = true;
        if first_word == last_word {
            let mask = bitrange_mask(first_block & 63, (last_block & 63) + 1);
            let slot = &self.dirty.0[first_word];
            if (slot.load(Ordering::Acquire) & mask) != mask {
                slot.fetch_or(mask, Ordering::AcqRel);
                self.dirty_summary.mark_word(first_word);
                all_already_set = false;
            }
        } else {
            let first_mask = bitrange_mask(first_block & 63, 64);
            let slot0 = &self.dirty.0[first_word];
            if (slot0.load(Ordering::Acquire) & first_mask) != first_mask {
                slot0.fetch_or(first_mask, Ordering::AcqRel);
                self.dirty_summary.mark_word(first_word);
                all_already_set = false;
            }
            for w in (first_word + 1)..last_word {
                let slot = &self.dirty.0[w];
                if slot.load(Ordering::Acquire) != u64::MAX {
                    slot.swap(u64::MAX, Ordering::AcqRel);
                    self.dirty_summary.mark_word(w);
                    all_already_set = false;
                }
            }
            let last_mask = bitrange_mask(0, (last_block & 63) + 1);
            let slot_last = &self.dirty.0[last_word];
            if (slot_last.load(Ordering::Acquire) & last_mask) != last_mask {
                slot_last.fetch_or(last_mask, Ordering::AcqRel);
                self.dirty_summary.mark_word(last_word);
                all_already_set = false;
            }
        }

        if count_stats {
            self.stat_marks.fetch_add(1, Ordering::Relaxed);
            self.stat_bytes_marked
                .fetch_add((end - offset) as u64, Ordering::Relaxed);
            if all_already_set {
                self.stat_fast_hits.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    #[inline]
    pub fn note_cursor_harvest(&self) {
        self.stat_cursor_harvests.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn note_mat_watch_pages(&self, pages: u64) {
        if pages != 0 {
            self.stat_mat_watch_pages.fetch_add(pages, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn note_verify_missed_pages(&self, pages: u64, first_offset: u32) {
        if pages != 0 {
            self.stat_verify_missed_pages
                .fetch_add(pages, Ordering::Relaxed);
            self.stat_last_missed_offset
                .store(u64::from(first_offset), Ordering::Relaxed);
        }
    }

    /// Fast lock-free check whether any dirty 1 KiB block bit is currently set in `DIRTY_WORDS`.
    /// Scans at most `44` 2nd-level `DirtySummary` words (`352` bytes) instead of `2,784` words.
    #[inline]
    pub fn has_dirty_blocks(&self) -> bool {
        let limit = self.dma_limit.load(Ordering::Relaxed).min(FED_HEAP_TAIL_BYTES);
        if limit == 0 {
            return false;
        }
        let max_blocks = limit.div_ceil(FED_BLOCK_BYTES).min(FED_BLOCKS);
        let max_words = max_blocks.div_ceil(64).min(FED_WORDS);
        let max_summary = max_words.div_ceil(64).min(FED_SUMMARY_WORDS);
        for s_idx in 0..max_summary {
            if self.dirty_summary.0[s_idx].load(Ordering::Relaxed) != 0 {
                return true;
            }
        }
        false
    }

    /// Shared 2nd-level summary-driven bitmap drain.
    /// Ordering invariant: `summary[s_idx].swap(0, AcqRel)` happens BEFORE `dirty[w].swap(0, AcqRel)`,
    /// paired with `dirty[w].fetch_or(..., AcqRel)` BEFORE `summary[s_idx].fetch_or(..., Release)`
    /// in `mark_offset_range_inner` so concurrent marks can never be lost.
    fn drain_dirty_words_inner(
        &self,
        limit: usize,
        coalesce_gap_blocks: usize,
        out: &mut Vec<FedSpan>,
    ) -> u64 {
        let max_blocks = limit.div_ceil(FED_BLOCK_BYTES).min(FED_BLOCKS);
        let max_words = max_blocks.div_ceil(64).min(FED_WORDS);
        let max_summary = max_words.div_ceil(64).min(FED_SUMMARY_WORDS);
        let gap_limit = coalesce_gap_blocks;
        let mut run_start: Option<usize> = None;
        let mut run_end: usize = 0; // exclusive block index
        let mut total_bytes = 0u64;

        for s_idx in 0..max_summary {
            if self.dirty_summary.0[s_idx].load(Ordering::Relaxed) == 0 {
                if let Some(s_blk) = run_start
                    && ((s_idx + 1) * 64 * 64).saturating_sub(run_end) > gap_limit
                {
                    total_bytes += push_clamped_span(out, s_blk, run_end, limit);
                    run_start = None;
                }
                continue;
            }
            let mut sum_bits = self.dirty_summary.0[s_idx].swap(0, Ordering::AcqRel);
            while sum_bits != 0 {
                let b = sum_bits.trailing_zeros() as usize;
                sum_bits &= sum_bits - 1;
                let w_idx = s_idx * 64 + b;
                if w_idx >= max_words {
                    break;
                }
                if let Some(s_blk) = run_start
                    && (w_idx * 64).saturating_sub(run_end) > gap_limit
                {
                    total_bytes += push_clamped_span(out, s_blk, run_end, limit);
                    run_start = None;
                }
                let mut bits = self.dirty.0[w_idx].swap(0, Ordering::AcqRel);
                if w_idx + 1 == max_words && (max_blocks & 63) != 0 {
                    bits &= (1u64 << (max_blocks & 63)) - 1;
                }
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    let ones = (bits >> tz).trailing_ones() as usize;
                    let seg_lo = w_idx * 64 + tz;
                    let seg_hi = seg_lo + ones;
                    match run_start {
                        None => {
                            run_start = Some(seg_lo);
                            run_end = seg_hi;
                        }
                        Some(s_blk) => {
                            if seg_lo <= run_end + gap_limit {
                                run_end = seg_hi;
                            } else {
                                total_bytes += push_clamped_span(out, s_blk, run_end, limit);
                                run_start = Some(seg_lo);
                                run_end = seg_hi;
                            }
                        }
                    }
                    if tz + ones >= 64 {
                        break;
                    }
                    bits &= !(((1u64 << ones) - 1) << tz);
                }
            }
        }
        if let Some(s_blk) = run_start {
            total_bytes += push_clamped_span(out, s_blk, run_end, limit);
        }
        total_bytes
    }

    /// Drains ONLY already-marked bits in `DIRTY_WORDS` without invoking the pre-submit harvester
    /// or OS `GetWriteWatch` (used by the sending thread to pick up tiny late `wrote_through` deltas
    /// after `fed-copy-worker` already completed the main submission drain).
    pub fn drain_dirty_spans_no_harvest(
        &self,
        coalesce_gap_blocks: usize,
        out: &mut Vec<FedSpan>,
    ) -> u64 {
        out.clear();
        if mode() == FedHeapMode::Off || self.tail_base.load(Ordering::Acquire) == 0 {
            return 0;
        }
        let limit = self.dma_limit.load(Ordering::Acquire).min(FED_HEAP_TAIL_BYTES);
        if limit == 0 {
            return 0;
        }
        let total_bytes = self.drain_dirty_words_inner(limit, coalesce_gap_blocks, out);
        if !out.is_empty() {
            self.stat_spans_emitted
                .fetch_add(out.len() as u64, Ordering::Relaxed);
            self.stat_bytes_emitted
                .fetch_add(total_bytes, Ordering::Relaxed);
        }
        total_bytes
    }

    /// Runs the pre-submit `.data` cursor harvester (if registered), applies `Watch` or `Verify`
    /// `GetWriteWatch` pass when configured, atomically drains `DIRTY_WORDS`, and coalesces spans
    /// separated by `<= coalesce_gap_blocks` into `out`.
    pub fn drain_dirty_spans_for_submit(
        &self,
        coalesce_gap_blocks: usize,
        out: &mut Vec<FedSpan>,
    ) -> u64 {
        out.clear();
        let active_mode = mode();
        if active_mode == FedHeapMode::Off {
            return 0;
        }
        let tail = self.tail_base.load(Ordering::Acquire);
        if tail == 0 {
            return 0;
        }

        // 1. Invoke `victory-loader`'s pre-submit ring/arena cursor harvester in On, Verify & Live modes.
        if matches!(active_mode, FedHeapMode::On | FedHeapMode::Verify | FedHeapMode::Live) {
            let raw_fn = self.harvester.load(Ordering::Acquire);
            if raw_fn != 0 {
                // SAFETY: `raw_fn` was stored strictly from a valid `fn()` pointer in `set_pre_submit_harvester`.
                let cb: fn() = unsafe { core::mem::transmute::<usize, fn()>(raw_fn) };
                cb();
            }
        }

        let limit = self.dma_limit.load(Ordering::Acquire).min(FED_HEAP_TAIL_BYTES);
        if limit == 0 {
            return 0;
        }

        // 2. Apply kernel `GetWriteWatch` pass in `Watch` (sole feeder) or `Verify` (audit + auto-heal).
        #[cfg(windows)]
        if matches!(active_mode, FedHeapMode::Watch | FedHeapMode::Verify) {
            self.apply_os_write_watch(tail, limit, active_mode == FedHeapMode::Verify);
        }

        // 3. Drain non-zero `AtomicU64` words up to `limit` via 2nd-level `DirtySummary` and coalesce runs.
        let total_bytes = self.drain_dirty_words_inner(limit, coalesce_gap_blocks, out);

        self.stat_submits_drained.fetch_add(1, Ordering::Relaxed);
        if !out.is_empty() {
            self.stat_spans_emitted
                .fetch_add(out.len() as u64, Ordering::Relaxed);
            self.stat_bytes_emitted
                .fetch_add(total_bytes, Ordering::Relaxed);
        }
        total_bytes
    }

    #[cfg(windows)]
    fn apply_os_write_watch(&self, tail: usize, limit: usize, verify_audit: bool) {
        const BATCH_PAGES: usize = 1024;
        let mut addrs = [core::ptr::null_mut::<core::ffi::c_void>(); BATCH_PAGES];
        let mut cursor = tail;
        let region_end = tail.saturating_add(limit);
        let mut missed = 0u64;
        let mut announced = 0u64;
        let mut first_missed_off = 0u32;

        while cursor < region_end {
            let rem = region_end - cursor;
            let mut count = BATCH_PAGES;
            let mut gran = 0u32;
            let rc = unsafe {
                GetWriteWatch(
                    WRITE_WATCH_FLAG_RESET,
                    cursor as *const core::ffi::c_void,
                    rem,
                    addrs.as_mut_ptr(),
                    &mut count,
                    &mut gran,
                )
            };
            if rc != 0 || count == 0 {
                break;
            }
            let page_sz = (gran as usize).max(OS_PAGE_BYTES);
            for &ptr in &addrs[..count] {
                let va = ptr as usize;
                if va < tail || va >= region_end {
                    continue;
                }
                let off = va - tail;
                let end_off = (off + page_sz).min(limit);
                if verify_audit {
                    let blk = off >> FED_BLOCK_SHIFT;
                    let w_idx = blk >> 6;
                    let bit_lo = blk & 63;
                    let n_blocks = ((end_off - off) >> FED_BLOCK_SHIFT).clamp(1, 64 - bit_lo);
                    let mask = bitrange_mask(bit_lo, bit_lo + n_blocks);
                    let cur_word = self.dirty.0[w_idx].load(Ordering::Acquire);
                    // A 4 KiB OS page was missed if ZERO of its 1 KiB sub-blocks were marked dirty.
                    if (cur_word & mask) == 0 {
                        if missed == 0 {
                            first_missed_off = off as u32;
                        }
                        missed += 1;
                        let mb_idx = off >> 20;
                        if mb_idx < self.verify_miss_mb.len() {
                            self.verify_miss_mb[mb_idx].fetch_add(1, Ordering::Relaxed);
                        }
                    } else {
                        announced += 1;
                    }
                    // Auto-heal the full OS page in `Verify` mode so visuals stay 100% intact.
                    if (cur_word & mask) != mask {
                        self.dirty.0[w_idx].fetch_or(mask, Ordering::AcqRel);
                        self.dirty_summary.mark_word(w_idx);
                    }
                } else {
                    self.mark_offset_range_inner(off, end_off - off, false);
                }
            }
            if count < BATCH_PAGES {
                break;
            }
            let last_va = addrs[count - 1] as usize;
            let next_cursor = last_va.saturating_add(page_sz);
            if next_cursor <= cursor {
                break;
            }
            cursor = next_cursor;
        }

        if verify_audit {
            if announced != 0 {
                self.stat_verify_announced_pages
                    .fetch_add(announced, Ordering::Relaxed);
            }
            if missed != 0 {
                self.note_verify_missed_pages(missed, first_missed_off);
            }
        }
    }

    pub fn drain_verify_miss_top(&self, top_n: usize) -> Vec<(usize, u64)> {
        let mut items: Vec<(usize, u64)> = self
            .verify_miss_mb
            .iter()
            .enumerate()
            .filter_map(|(mb, c)| {
                let v = c.swap(0, Ordering::Relaxed);
                (v != 0).then_some((mb, v))
            })
            .collect();
        items.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        items.truncate(top_n);
        items
    }

    pub fn stats_snapshot(&self) -> FedStatsSnapshot {
        FedStatsSnapshot {
            marks: self.stat_marks.load(Ordering::Relaxed),
            bytes_marked: self.stat_bytes_marked.load(Ordering::Relaxed),
            fast_hits: self.stat_fast_hits.load(Ordering::Relaxed),
            cursor_harvests: self.stat_cursor_harvests.load(Ordering::Relaxed),
            submits_drained: self.stat_submits_drained.load(Ordering::Relaxed),
            spans_emitted: self.stat_spans_emitted.load(Ordering::Relaxed),
            bytes_emitted: self.stat_bytes_emitted.load(Ordering::Relaxed),
            mat_watch_pages: self.stat_mat_watch_pages.load(Ordering::Relaxed),
            verify_announced_pages: self.stat_verify_announced_pages.load(Ordering::Relaxed),
            verify_missed_pages: self.stat_verify_missed_pages.load(Ordering::Relaxed),
            last_missed_offset: self.stat_last_missed_offset.load(Ordering::Relaxed),
        }
    }
}

impl Default for FedHeapTracker {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn bitrange_mask(lo: usize, hi_excl: usize) -> u64 {
    debug_assert!(lo < hi_excl && hi_excl <= 64);
    let width = hi_excl - lo;
    if width >= 64 {
        u64::MAX
    } else {
        ((1u64 << width) - 1) << lo
    }
}

#[inline]
fn push_clamped_span(
    out: &mut Vec<FedSpan>,
    start_block: usize,
    end_block: usize,
    limit: usize,
) -> u64 {
    let byte_lo = (start_block << FED_BLOCK_SHIFT).min(limit);
    let byte_hi = (end_block << FED_BLOCK_SHIFT).min(limit);
    if byte_hi <= byte_lo {
        return 0;
    }
    let len = byte_hi - byte_lo;
    out.push(FedSpan {
        offset: byte_lo as u32,
        len: len as u32,
    });
    len as u64
}

pub static GLOBAL_FED_HEAP: FedHeapTracker = FedHeapTracker::new();

#[inline]
pub fn tracker() -> &'static FedHeapTracker {
    &GLOBAL_FED_HEAP
}

pub fn register_heap_region(alloc_base: usize, total_len: usize) {
    GLOBAL_FED_HEAP.register_region(alloc_base, total_len);
}

#[inline]
pub fn alloc_range() -> Option<(usize, usize)> {
    GLOBAL_FED_HEAP.alloc_range()
}

#[inline]
pub fn tail_range() -> Option<(usize, usize)> {
    GLOBAL_FED_HEAP.tail_range()
}

#[inline]
pub fn dma_limit_bytes() -> usize {
    GLOBAL_FED_HEAP.dma_limit_bytes()
}

pub fn set_descriptor_region_start(desc_va: usize) {
    GLOBAL_FED_HEAP.set_descriptor_region_start(desc_va);
}

pub fn set_pre_submit_harvester(f: fn()) {
    GLOBAL_FED_HEAP.set_pre_submit_harvester(Some(f));
}

#[inline]
pub fn has_dirty_blocks() -> bool {
    GLOBAL_FED_HEAP.has_dirty_blocks()
}

pub fn drain_dirty_spans_no_harvest(coalesce_gap_blocks: usize, out: &mut Vec<FedSpan>) -> u64 {
    GLOBAL_FED_HEAP.drain_dirty_spans_no_harvest(coalesce_gap_blocks, out)
}

#[inline]
pub fn mark_range(addr: usize, len: usize) {
    GLOBAL_FED_HEAP.mark_range(addr, len);
}

#[inline]
pub fn mark_range_excluding_bands(addr: usize, len: usize) {
    GLOBAL_FED_HEAP.mark_range_excluding_bands(addr, len);
}

pub fn register_bands(raw: &[(usize, usize)]) {
    GLOBAL_FED_HEAP.band_table().register(raw);
}

pub fn clear_bands() {
    GLOBAL_FED_HEAP.band_table().clear();
}

pub fn registered_bands_snapshot() -> Vec<FedBand> {
    GLOBAL_FED_HEAP.band_table().snapshot()
}

#[inline]
pub fn subtract_bands(
    lo: usize,
    hi: usize,
    out: &mut [FedBand; FED_MAX_BANDS],
) -> Option<(usize, usize)> {
    GLOBAL_FED_HEAP.band_table().subtract_into(lo, hi, out)
}

pub fn subtract_bands_vec(lo: usize, hi: usize, out: &mut Vec<FedBand>) -> usize {
    GLOBAL_FED_HEAP.band_table().subtract_vec(lo, hi, out)
}

#[inline]
pub fn mark_offset_range(offset: usize, len: usize) {
    GLOBAL_FED_HEAP.mark_offset_range(offset, len);
}

#[inline]
pub fn note_cursor_harvest() {
    GLOBAL_FED_HEAP.note_cursor_harvest();
}

#[inline]
pub fn note_mat_watch_pages(pages: u64) {
    GLOBAL_FED_HEAP.note_mat_watch_pages(pages);
}

#[inline]
pub fn note_verify_missed_pages(pages: u64, first_offset: u32) {
    GLOBAL_FED_HEAP.note_verify_missed_pages(pages, first_offset);
}

pub fn drain_dirty_spans_for_submit(coalesce_gap_blocks: usize, out: &mut Vec<FedSpan>) -> u64 {
    GLOBAL_FED_HEAP.drain_dirty_spans_for_submit(coalesce_gap_blocks, out)
}

pub fn stats_snapshot() -> FedStatsSnapshot {
    GLOBAL_FED_HEAP.stats_snapshot()
}

pub fn drain_verify_miss_top(top_n: usize) -> Vec<(usize, u64)> {
    GLOBAL_FED_HEAP.drain_verify_miss_top(top_n)
}

/// Force-disables `VICTORY_FED_HEAP` (`FedHeapMode::Off`) at startup when a
/// mutually exclusive subsystem (such as S3 `VICTORY_LS_HEAPFEED=1`) takes
/// ownership of the graphics heap.
pub fn force_disable() {
    MODE_OVERRIDE.store(FedHeapMode::Off as u8, Ordering::SeqCst);
}

/// Test-only helper to override [`mode()`] without mutating process environment variables.
pub fn set_mode_override_for_test(override_mode: Option<FedHeapMode>) {
    let raw = match override_mode {
        None => 0xFF,
        Some(m) => m as u8,
    };
    MODE_OVERRIDE.store(raw, Ordering::SeqCst);
}

// ---------------------------------------------------------------------------
// C-ABI FFI shims (usable by `victory-gpu` via transitive link `victory-pipeline -> victory-core`
// even without adding a direct `victory-core` dependency to `victory-gpu/Cargo.toml`).
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_mode() -> u8 {
    mode() as u8
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_is_enabled() -> u8 {
    u8::from(is_enabled())
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_register_region(alloc_base: usize, total_len: usize) {
    register_heap_region(alloc_base, total_len);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_tail_base() -> usize {
    tail_range().map_or(0, |(base, _)| base)
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_tail_len() -> usize {
    tail_range().map_or(0, |(_, len)| len)
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_dma_limit_bytes() -> usize {
    dma_limit_bytes()
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_set_descriptor_region_start(desc_va: usize) {
    set_descriptor_region_start(desc_va);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_mark_range(addr: usize, len: usize) {
    mark_range(addr, len);
}

#[unsafe(no_mangle)]
pub extern "C" fn victory_fed_heap_band_exclusion_enabled() -> u8 {
    u8::from(band_exclusion_enabled())
}

/// Registers disjoint VA exclusion bands from C-ABI callers.
///
/// # Safety
/// If `len > 0`, `ptr` must point to `len` valid [`FedBand`] elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn victory_fed_heap_register_bands(ptr: *const FedBand, len: usize) {
    if ptr.is_null() || len == 0 {
        clear_bands();
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts(ptr, len) };
    let pairs: Vec<(usize, usize)> = slice.iter().map(|b| (b.lo, b.hi)).collect();
    register_bands(&pairs);
}

/// Drains coalesced [`FedSpan`] records into a caller-provided slice `(out_ptr, out_cap)`.
/// If `out_spans` exceeds `out_cap`, merges any trailing spans into the final slot so **zero**
/// dirty bytes are ever dropped even with a fixed stack buffer! Writes span count to `*out_len`
/// and returns total dirty bytes covered.
///
/// # Safety
/// - `out_ptr` must be valid for writes of `out_cap` [`FedSpan`] elements (when `out_cap > 0`).
/// - `out_len` must be a valid writable pointer to `usize`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn victory_fed_heap_drain_spans(
    coalesce_gap_blocks: usize,
    out_ptr: *mut FedSpan,
    out_cap: usize,
    out_len: *mut usize,
) -> u64 {
    let mut tmp = Vec::with_capacity(64);
    let bytes = drain_dirty_spans_for_submit(coalesce_gap_blocks, &mut tmp);
    if out_ptr.is_null() || out_cap == 0 || tmp.is_empty() {
        if !out_len.is_null() {
            unsafe { *out_len = 0 };
        }
        return 0;
    }
    if tmp.len() <= out_cap {
        unsafe {
            core::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr, tmp.len());
            if !out_len.is_null() {
                *out_len = tmp.len();
            }
        }
        bytes
    } else {
        // Collapse `[out_cap - 1 ..]` into one bounding tail span so 0 dirty bytes are lost!
        let keep = out_cap - 1;
        let tail_first = tmp[keep];
        let tail_last = tmp[tmp.len() - 1];
        let merged_end = tail_last.offset.saturating_add(tail_last.len);
        let merged = FedSpan {
            offset: tail_first.offset,
            len: merged_end.saturating_sub(tail_first.offset),
        };
        let mut total = 0u64;
        for s in &tmp[..keep] {
            total += u64::from(s.len);
        }
        total += u64::from(merged.len);
        unsafe {
            if keep > 0 {
                core::ptr::copy_nonoverlapping(tmp.as_ptr(), out_ptr, keep);
            }
            *out_ptr.add(keep) = merged;
            if !out_len.is_null() {
                *out_len = out_cap;
            }
        }
        total
    }
}

/// Copies a [`FedStatsSnapshot`] into `*out_stats`.
///
/// # Safety
/// `out_stats` must point to a writable [`FedStatsSnapshot`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn victory_fed_heap_stats_snapshot(out_stats: *mut FedStatsSnapshot) {
    if !out_stats.is_null() {
        unsafe { *out_stats = stats_snapshot() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU32;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn mode_parsing_defaults_off_and_recognizes_all_variants() {
        assert_eq!(parse_mode(None), FedHeapMode::Off);
        assert_eq!(parse_mode(Some("0")), FedHeapMode::Off);
        assert_eq!(parse_mode(Some("off")), FedHeapMode::Off);
        assert_eq!(parse_mode(Some("1")), FedHeapMode::On);
        assert_eq!(parse_mode(Some("on")), FedHeapMode::On);
        assert_eq!(parse_mode(Some("hooks")), FedHeapMode::On);
        assert_eq!(parse_mode(Some("verify")), FedHeapMode::Verify);
        assert_eq!(parse_mode(Some("watch")), FedHeapMode::Watch);
        assert_eq!(parse_mode(Some("live")), FedHeapMode::Live);
        assert_eq!(parse_mode(Some("LIVE")), FedHeapMode::Live);
    }

    #[test]
    fn registration_marks_initial_seed_clamps_descriptor_region_and_coalesces_spans() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_mode_override_for_test(Some(FedHeapMode::On));

        let t = FedHeapTracker::new();
        let fake_alloc = 0x2000_0000usize;
        t.register_region(fake_alloc, FED_HEAP_TOTAL_BYTES);
        assert_eq!(
            t.tail_range(),
            Some((fake_alloc + FED_HEAP_PREFIX_BYTES, FED_HEAP_TAIL_BYTES))
        );

        // Region-4 descriptor start is recorded without truncating `dma_limit` below `174 MiB`
        // (buffers above `reg4_desc` at `+74 MiB` still require DMA sync unless `CLIP_DESC=1`).
        let desc_va = fake_alloc + FED_HEAP_PREFIX_BYTES + FED_HEAP_DEFAULT_DMA_BYTES;
        t.set_descriptor_region_start(desc_va);
        assert!(t.is_descriptor_region_seeded());
        assert_eq!(t.dma_limit_bytes(), FED_HEAP_TAIL_BYTES);

        // First drain consumes the full initial `174 MiB` seed.
        let mut spans = Vec::new();
        let seed_bytes = t.drain_dirty_spans_for_submit(4, &mut spans);
        assert_eq!(seed_bytes, FED_HEAP_TAIL_BYTES as u64);
        assert_eq!(
            spans,
            vec![FedSpan {
                offset: 0,
                len: FED_HEAP_TAIL_BYTES as u32
            }]
        );
        let mut empty = Vec::new();
        assert_eq!(t.drain_dirty_spans_for_submit(4, &mut empty), 0);
        assert!(empty.is_empty());

        let tail = fake_alloc + FED_HEAP_PREFIX_BYTES;
        // Out-of-range writes (in 11 MiB CPU prefix and beyond 174 MiB tail) are ignored!
        t.mark_range(fake_alloc + 0x1000, 4096);
        t.mark_range(tail + FED_HEAP_TAIL_BYTES + 0x2000, 8192);
        assert_eq!(t.drain_dirty_spans_for_submit(4, &mut empty), 0);

        // Nearby 256B CB writes within `<= 4 KiB` (`4` blocks) coalesce into ONE DMA span,
        // while a distant write across words emits a second DMA span!
        t.mark_range(tail + 0x1000, 256); // block 4 (`[0x1000, 0x1400)`)
        t.mark_range(tail + 0x1100, 256); // same block 4 -> fast-hit!
        t.mark_range(tail + 0x2000, 256); // block 8 (`gap = 3 <= 4` -> coalesces `[0x1000, 0x2400)`)
        t.mark_range(tail + 0x4_0200, 0x2_0400); // cross-word span `[0x40000, 0x60800)`

        let drained = t.drain_dirty_spans_for_submit(4, &mut spans);
        assert_eq!(
            spans,
            vec![
                FedSpan {
                    offset: 0x1000,
                    len: 0x1400,
                },
                FedSpan {
                    offset: 0x4_0000,
                    len: 0x2_0800,
                },
            ]
        );
        assert_eq!(drained, 0x1400 + 0x2_0800);
        assert!(t.stats_snapshot().fast_hits >= 1);

        set_mode_override_for_test(None);
    }

    #[test]
    fn pre_submit_harvester_runs_automatically_and_c_abi_overflow_merges_without_dropping_bytes() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_mode_override_for_test(Some(FedHeapMode::On));

        static HARVEST_CALLS: AtomicU32 = AtomicU32::new(0);
        fn fake_harvester() {
            HARVEST_CALLS.fetch_add(1, Ordering::SeqCst);
            if let Some((tail, _)) = tail_range() {
                mark_range(tail + 0x10_000, 1024);
                mark_range(tail + 0x20_000, 1024);
                mark_range(tail + 0x30_000, 1024);
            }
        }

        let base = 0x3000_0000usize;
        register_heap_region(base, FED_HEAP_TOTAL_BYTES);
        set_descriptor_region_start(base + FED_HEAP_PREFIX_BYTES + FED_HEAP_DEFAULT_DMA_BYTES);
        let mut init_spans = Vec::new();
        let _ = drain_dirty_spans_for_submit(4, &mut init_spans);

        HARVEST_CALLS.store(0, Ordering::SeqCst);
        set_pre_submit_harvester(fake_harvester);

        // Drain into a 2-element C-ABI buffer when 3 disjoint spans are dirty:
        // Span 0 stays exact (`0x10_000, 0x400`), Spans 1 & 2 merge into `[0x20_000, 0x30_400)`!
        let mut c_out = [FedSpan::default(); 2];
        let mut c_len = 0usize;
        let bytes = unsafe { victory_fed_heap_drain_spans(0, c_out.as_mut_ptr(), 2, &mut c_len) };
        assert_eq!(HARVEST_CALLS.load(Ordering::SeqCst), 1);
        assert_eq!(c_len, 2);
        assert_eq!(
            c_out[0],
            FedSpan {
                offset: 0x10_000,
                len: 0x400
            }
        );
        assert_eq!(
            c_out[1],
            FedSpan {
                offset: 0x20_000,
                len: 0x10_400
            }
        );
        assert_eq!(bytes, 0x400 + 0x10_400);

        GLOBAL_FED_HEAP.set_pre_submit_harvester(None);
        set_mode_override_for_test(None);
    }

    #[test]
    fn band_registration_merges_and_subtracts_exact_ida_cases() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tbl = BandExclusionTable::new();
        tbl.register(&[
            (0x2000, 0x4000),
            (0x1000, 0x2500),
            (0x4000, 0x5000),
            (0x8000, 0x9000),
            (0x7000, 0x7000), // empty dropped
            (0x9500, 0x9100), // inverted dropped
        ]);
        assert_eq!(
            tbl.snapshot(),
            vec![
                FedBand { lo: 0x1000, hi: 0x5000 },
                FedBand { lo: 0x8000, hi: 0x9000 },
            ]
        );

        set_band_exclusion_override_for_test(Some(true));
        let mut out = [FedBand::default(); FED_MAX_BANDS];

        // Completely inside band.
        let (n, excl) = tbl.subtract_into(0x2000, 0x3000, &mut out).unwrap();
        assert_eq!(n, 0);
        assert_eq!(excl, 0x1000);

        // Completely outside bands.
        let (n, excl) = tbl.subtract_into(0x6000, 0x7000, &mut out).unwrap();
        assert_eq!(&out[..n], &[FedBand { lo: 0x6000, hi: 0x7000 }]);
        assert_eq!(excl, 0);

        // Straddling multiple bands.
        let (n, excl) = tbl.subtract_into(0x0800, 0xA000, &mut out).unwrap();
        assert_eq!(
            &out[..n],
            &[
                FedBand { lo: 0x0800, hi: 0x1000 },
                FedBand { lo: 0x5000, hi: 0x8000 },
                FedBand { lo: 0x9000, hi: 0xA000 },
            ]
        );
        assert_eq!(excl, 0x5000);

        // Overflow past FED_MAX_BANDS falls back cleanly via subtract_vec without re-including bands.
        let mut many_bands = Vec::new();
        for i in 0..20usize {
            many_bands.push((0x10000 + i * 0x2000, 0x10000 + i * 0x2000 + 0x1000));
        }
        tbl.register(&many_bands);
        assert!(tbl.subtract_into(0x0F000, 0x40000, &mut out).is_none());
        let mut spill = Vec::new();
        let excl_many = tbl.subtract_vec(0x0F000, 0x40000, &mut spill);
        assert_eq!(spill.len(), 21);
        assert_eq!(excl_many, 20 * 0x1000);

        // Disabled flag bypasses subtraction completely.
        set_band_exclusion_override_for_test(Some(false));
        let (n, excl) = tbl.subtract_into(0x0800, 0xA000, &mut out).unwrap();
        assert_eq!(&out[..n], &[FedBand { lo: 0x0800, hi: 0xA000 }]);
        assert_eq!(excl, 0);

        set_band_exclusion_override_for_test(None);
    }

    #[test]
    fn dirty_summary_bitmap_matches_dense_scan_across_boundaries() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_mode_override_for_test(Some(FedHeapMode::On));

        let t = FedHeapTracker::new();
        let fake_alloc = 0x2800_0000usize;
        t.register_region(fake_alloc, FED_HEAP_TOTAL_BYTES);
        let mut spans = Vec::new();
        assert!(t.has_dirty_blocks());
        let seed_bytes = t.drain_dirty_spans_for_submit(0, &mut spans);
        assert_eq!(seed_bytes, FED_HEAP_TAIL_BYTES as u64);
        assert!(!t.has_dirty_blocks());

        // Mark across word boundary (blocks 63 & 64), superblock boundary (blocks 4095 & 4096),
        // full middle words across superblock boundary, and final block of 174 MiB tail.
        let mark_pattern = |tr: &FedHeapTracker| {
            tr.mark_offset_range(63 * FED_BLOCK_BYTES, FED_BLOCK_BYTES); // word 0 bit 63
            tr.mark_offset_range(64 * FED_BLOCK_BYTES, FED_BLOCK_BYTES); // word 1 bit 0 -> contiguous with 63!
            tr.mark_offset_range(4095 * FED_BLOCK_BYTES, FED_BLOCK_BYTES); // summary 0 word 63 bit 63
            tr.mark_offset_range(4096 * FED_BLOCK_BYTES, FED_BLOCK_BYTES); // summary 1 word 64 bit 0 -> contiguous!
            // Multi-word full-word run spanning words 126..=130 (across summary 1 -> 2 boundary).
            tr.mark_offset_range(126 * 64 * FED_BLOCK_BYTES + 512, 4 * 64 * FED_BLOCK_BYTES);
            // Isolated single block near the very end of the 174 MiB tail.
            tr.mark_offset_range(FED_HEAP_TAIL_BYTES - FED_BLOCK_BYTES, FED_BLOCK_BYTES);
        };

        mark_pattern(&t);
        assert!(t.has_dirty_blocks());
        let mut s_submit = Vec::new();
        let b_submit = t.drain_dirty_spans_for_submit(0, &mut s_submit);
        assert!(!t.has_dirty_blocks());

        mark_pattern(&t);
        assert!(t.has_dirty_blocks());
        let mut s_no_harvest = Vec::new();
        let b_no_harvest = t.drain_dirty_spans_no_harvest(0, &mut s_no_harvest);
        assert!(!t.has_dirty_blocks());

        assert_eq!(b_submit, b_no_harvest);
        assert_eq!(s_submit, s_no_harvest);
        assert_eq!(
            s_submit,
            vec![
                FedSpan {
                    offset: (63 * FED_BLOCK_BYTES) as u32,
                    len: (2 * FED_BLOCK_BYTES) as u32,
                },
                FedSpan {
                    offset: (4095 * FED_BLOCK_BYTES) as u32,
                    len: (2 * FED_BLOCK_BYTES) as u32,
                },
                FedSpan {
                    offset: (126 * 64 * FED_BLOCK_BYTES) as u32,
                    len: ((4 * 64 + 1) * FED_BLOCK_BYTES) as u32,
                },
                FedSpan {
                    offset: (FED_HEAP_TAIL_BYTES - FED_BLOCK_BYTES) as u32,
                    len: FED_BLOCK_BYTES as u32,
                },
            ]
        );

        set_mode_override_for_test(None);
    }
}
