//! Clean-room GPU half of `VICTORY_FED_HEAP` (default OFF `0`, 1 Hz `[NIGHT:FED]` telemetry).
//!
//! Architecture:
//! - **Part A (`VICTORY_FED_HEAP=1|on|verify|watch`):**
//!   - Allocates one `174 MiB` (`0x0ae0_0000`) `D3D12_HEAP_TYPE_DEFAULT` heap + single master
//!     `ALLOW_UNORDERED_ACCESS` buffer (`COMMON` initial state) backing the GPU-visible tail of
//!     RAGE 9's `185 MiB` Unified Graphics Heap (`[alloc_base + 11 MiB, alloc_base + 185 MiB)`).
//!   - All buffer/window placements inside `[fed.start, fed.end)` share this single `ID3D12Resource`
//!     with exact byte `bias = start - fed.start` and `gpu = fed.gpu + bias` (preserving mod-16,
//!     mod-256, and mod-64KiB alignment with zero placed-resource aliasing).
//!   - Before each host `ExecuteCommandLists`, drains dirty 1 KiB spans from
//!     `victory_core::fed_heap::drain_dirty_spans_for_submit` (or refines `GetWriteWatch` pages at
//!     64-byte cache-line granularity under `VICTORY_FED_HEAP=watch`), stages them into a
//!     persistently mapped `64 MiB` `D3D12_HEAP_TYPE_UPLOAD` circular ring, submits
//!     `CopyBufferRegion` batches on a dedicated `D3D12_COMMAND_LIST_TYPE_COPY` queue, signals
//!     `copy_fence`, and orders `target_queue.Wait(&copy_fence, val)` on the GPU timeline.
//!   - Zero per-buffer shadow mirrors, zero `blake3` passes, and zero `copy_back` on the 174 MiB
//!     graphics heap.
//! - **Part B (`VICTORY_FED_WC_NO_BACK` & `VICTORY_FED_REBAR_SMALL`, default ON when `VICTORY_FED_HEAP`
//!   is enabled, toggleable `=0`):**
//!   - `VICTORY_FED_WC_NO_BACK` (default `1`, `VICTORY_FED_WC_NO_BACK_MIN_KB=16` KiB): leaves GPU
//!     shader writes in write-combined (`PAGE_WRITECOMBINE`) memory on the card without readback,
//!     preserving `< 16 KiB` exposure/histogram buffers.
//!   - `VICTORY_FED_REBAR_SMALL` (default `1`, `VICTORY_FED_REBAR_MAX_KB=960` KiB, budget
//!     `VICTORY_FED_REBAR_MB=128` MiB): places hot small dynamic buffers (`<= 960 KiB`, non-UAV,
//!     outside the `0xfb0c00000` physical page pool) into CPU-mapped BAR1 VRAM (`GPU_UPLOAD` ->
//!     NVAPI CPU-visible VRAM -> `CUSTOM WRITE_BACK L0`), plus cached `WRITE_BACK L0` side-tables
//!     for descriptor stride/remap tables that the CPU also reads.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

use victory_core::fed_heap::{
    FED_DEFAULT_COALESCE_GAP_BLOCKS, FED_HEAP_TAIL_BYTES, FED_MAX_BANDS, FedBand, FedHeapMode,
    FedSpan,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::Interface;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

const K64: u64 = 64 << 10;
const RING_ALIGN: usize = 256;
const CACHE_LINE_BYTES: usize = 64;
const WATCH_COALESCE_GAP_BYTES: usize = 256;
const REBAR_SLAB_BYTES: u64 = 32 << 20;
const STATIC_VIEW_POOL_FLOOR: u64 = 0x0f00_0000_0000;

static LAYOUT: OnceLock<crate::heap_twin::Layout> = OnceLock::new();
static FED: OnceLock<FedHeapGpu> = OnceLock::new();
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static RAW_BUF_KEY: AtomicU64 = AtomicU64::new(0);

// 1 Hz interval / cumulative counters for `[NIGHT:FED]`.
static STAT_COPY_BATCHES: AtomicU64 = AtomicU64::new(0);
static STAT_COPY_SPANS: AtomicU64 = AtomicU64::new(0);
static STAT_COPY_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT_RING_PEAK_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT_RING_WAITS: AtomicU64 = AtomicU64::new(0);
static STAT_WC_NO_BACK_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT_REBAR_BUFS: AtomicU64 = AtomicU64::new(0);
static STAT_REBAR_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT_UAV_SUBMITS: AtomicU64 = AtomicU64::new(0);
static STAT_OLD_BYPASS_REFRESHES: AtomicU64 = AtomicU64::new(0);
static STAT_OLD_BYPASS_UAVS: AtomicU64 = AtomicU64::new(0);
static STAT_SYNC_HARVEST_NS: AtomicU64 = AtomicU64::new(0);
static STAT_SYNC_MEMCPY_NS: AtomicU64 = AtomicU64::new(0);
static STAT_SYNC_KICK_NS: AtomicU64 = AtomicU64::new(0);
static STAT_SYNC_WAIT_NS: AtomicU64 = AtomicU64::new(0);
static STAT_SYNC_SENDING_NS: AtomicU64 = AtomicU64::new(0);

struct AsyncCopySync {
    mu: Mutex<(u64, u64)>, // (req_gen, done_gen)
    cv_req: Condvar,
    cv_done: Condvar,
}

static ASYNC_WORKER: OnceLock<AsyncCopySync> = OnceLock::new();

/// Legacy background Condvar worker (`VICTORY_FED_ASYNC_WORKER=1`, default OFF `0`:
/// FED 14 proved Condvar wakeups on a 90%-saturated CPU add ~15 ms/frame wakeup jitter).
fn async_worker_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FED_ASYNC_WORKER").is_some_and(|v| v == "1"))
}

/// Direct producer-thread ring staging (`VICTORY_FED_PRODUCER_STAGE=1`, default OFF `0`,
/// mirrors `larp.exe` `sub_1403BCB50`): copies dirty bytes straight into the `UPLOAD` ring
/// on title worker threads (outside the lock) so the sending thread performs ZERO `memcpy`.
fn producer_stage_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        victory_core::fed_heap::parse_bool_default_off(
            std::env::var("VICTORY_FED_PRODUCER_STAGE").ok().as_deref(),
        )
    })
}

static PRODUCER_DRAIN_HOLD: AtomicUsize = AtomicUsize::new(0);
static IN_FLIGHT_PRODUCER_COPIES: AtomicUsize = AtomicUsize::new(0);
static STAT_PRODUCER_STAGED_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT_BAND_EXCLUDED_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT_PSTAGE_SPANS: AtomicU64 = AtomicU64::new(0);
static STAT_PSTAGE_FALLBACK_BYTES: AtomicU64 = AtomicU64::new(0);
static STAT_VEH_ARMED: AtomicU64 = AtomicU64::new(0);
static STAT_VEH_FAULTS_TITLE: AtomicU64 = AtomicU64::new(0);
static STAT_VEH_FAULTS_US: AtomicU64 = AtomicU64::new(0);
static STAT_VEH_NS: AtomicU64 = AtomicU64::new(0);
static VEH_DISARM_EPOCH: AtomicU64 = AtomicU64::new(1);
// Standalone `Shadow` copy_back declaration histogram: [<=16K, 16..64K, 64..256K, 256..1024K, >1M, wc, nonwc]
static STAT_CB_HIST: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

static PREV_CORE_MARKS: AtomicU64 = AtomicU64::new(0);
static PREV_CORE_HARVESTS: AtomicU64 = AtomicU64::new(0);
static PREV_CORE_MAT_PAGES: AtomicU64 = AtomicU64::new(0);
static PREV_CORE_ANNOUNCED: AtomicU64 = AtomicU64::new(0);
static PREV_CORE_MISSED: AtomicU64 = AtomicU64::new(0);

/// Whether `VICTORY_FED_HEAP` is requested (`On`, `Verify`, or `Watch`).
#[inline]
pub(crate) fn enabled() -> bool {
    victory_core::fed_heap::is_enabled()
}

/// Active [`FedHeapMode`].
#[inline]
pub(crate) fn mode() -> FedHeapMode {
    victory_core::fed_heap::mode()
}

/// Whether the `174 MiB` `DEFAULT` fed heap has been created on the host GPU.
#[inline]
pub(crate) fn active() -> bool {
    RANGE[1].load(Ordering::Relaxed) != 0
}

/// Raw COM pointer key of the master `174 MiB` `ID3D12Resource`, if active.
#[inline]
pub(crate) fn raw_buffer_key() -> usize {
    RAW_BUF_KEY.load(Ordering::Relaxed) as usize
}

pub(crate) fn set_layout(layout: crate::heap_twin::Layout) {
    let _ = LAYOUT.set(layout);
}

pub(crate) fn wanted() -> Option<crate::heap_twin::Layout> {
    if !enabled() {
        return None;
    }
    LAYOUT.get().copied()
}

#[inline]
fn inside(start: u64, end: u64, at: u64, len: u64) -> bool {
    end != 0 && at >= start && at.checked_add(len).is_some_and(|e| e <= end)
}

#[inline]
pub(crate) fn contains(at: u64, len: u64) -> bool {
    active() && inside(RANGE[0].load(Ordering::Relaxed), RANGE[1].load(Ordering::Relaxed), at, len)
}

#[inline]
pub(crate) fn start_of(at: u64) -> Option<u64> {
    contains(at, 1).then(|| RANGE[0].load(Ordering::Relaxed))
}

/// Refines `victory_core::fed_heap`'s DMA ceiling when RAGE creates its Region-4
/// shader-visible `CBV_SRV_UAV` descriptor heap at the top `27 MiB` of the `174 MiB` tail.
pub(crate) fn note_descriptor_heap(start: usize) {
    if enabled() {
        victory_core::fed_heap::set_descriptor_region_start(start);
    }
}

/// Marks a host-side write into title memory `[at, at + len)` so the next `COPY`
/// submission uploads those 1 KiB blocks to the `DEFAULT` fed heap.
#[inline]
pub(crate) fn wrote_through(at: usize, len: usize) {
    if active() && len > 0 {
        victory_core::fed_heap::mark_range(at, len);
    }
}

fn parse_cbv_align_env(raw: Option<&str>, heap_too: bool) -> u32 {
    let asked = match raw.map(str::trim) {
        None | Some("") => 1,
        Some(s) => s.parse::<u32>().unwrap_or(1),
    };
    let level = asked.min(2);
    if level == 2 && !heap_too {
        return 1;
    }
    level
}

/// Effective `VICTORY_CBV_ALIGN` level when `VICTORY_FED_HEAP` is enabled.
/// Defaults to `1` (the 6 transient pool sites + `view_block` `0x2bd271a` via `run.rs`,
/// without expanding the persistent material constant heap unless `VICTORY_CBV_ALIGN=2`
/// and `VICTORY_CBV_ALIGN_HEAP=1`). Set `VICTORY_CBV_ALIGN=0` to disable.
pub(crate) fn cbv_align_level() -> u32 {
    static LEVEL: OnceLock<u32> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        if !enabled() && !victory_core::larp_bus::cbv_align_on() {
            return 0;
        }
        if let Ok(larp_raw) = std::env::var("VICTORY_LARP_CBV_ALIGN") {
            let trimmed = larp_raw.trim();
            if !trimmed.is_empty() {
                let heap_too = std::env::var("VICTORY_CBV_ALIGN_HEAP").is_ok_and(|v| v.trim() == "1");
                return parse_cbv_align_env(Some(trimmed), heap_too);
            }
        }
        let raw = std::env::var("VICTORY_CBV_ALIGN").ok();
        let heap_too = std::env::var("VICTORY_CBV_ALIGN_HEAP").is_ok_and(|v| v.trim() == "1");
        parse_cbv_align_env(raw.as_deref(), heap_too)
    })
}

#[inline]
pub(crate) fn cbv_direct() -> bool {
    active() && cbv_align_level() > 0 && !crate::port_cbv::on()
}

pub(crate) fn constants_at(address: u64, bytes: u64) -> Option<(ID3D12Resource, u64)> {
    if !contains(address, bytes) {
        return None;
    }
    let fed = FED.get()?;
    Some((fed.buffer.clone(), fed.gpu + (address - fed.start as u64)))
}

pub(crate) fn place(
    _device: &ID3D12Device,
    at: u64,
    end: u64,
    start: u64,
) -> windows::core::Result<crate::inplace::Placed> {
    if !contains(at, end.saturating_sub(at)) {
        return Err(windows::core::Error::empty());
    }
    let fed = FED.get().ok_or_else(windows::core::Error::empty)?;
    let bias = start - fed.start as u64;
    Ok(crate::inplace::Placed {
        buffer: fed.buffer.clone(),
        heap: fed.heap.clone(),
        backing: crate::inplace::PlacementBacking::HeapTwin,
        gpu: fed.gpu + bias,
        bias,
        _view: None,
    })
}

fn ring_capacity_bytes() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("VICTORY_FED_RING_MB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(128)
            .clamp(4, 512);
        mb << 20
    })
}

fn serialize_uav_on_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FED_SERIALIZE_UAV").is_none_or(|v| v != "0"))
}

/// D3D12 multi-engine rule: `fed.buffer` cannot simultaneously be in `COPY_DEST` on `COPY` queue
/// and in read/UAV states on `DIRECT`/`COMPUTE` queues. Default ON (`1`) so `copy_queue` waits
/// on the previous `DIRECT`/`COMPUTE` fence before `CopyBufferRegion` (pure GPU semaphore, 0 CPU wait).
fn serialize_all_on_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FED_SERIALIZE_ALL").is_none_or(|v| v != "0"))
}

#[inline]
pub(crate) fn note_old_bypass_refresh() {
    if active() {
        STAT_OLD_BYPASS_REFRESHES.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
pub(crate) fn note_old_bypass_uav() {
    if active() {
        STAT_OLD_BYPASS_UAVS.fetch_add(1, Ordering::Relaxed);
    }
}

#[inline]
pub(crate) fn note_copyback_decl(len: u64, is_wc: bool) {
    if !enabled() {
        return;
    }
    let idx = if len <= 16 * 1024 {
        0
    } else if len <= 64 * 1024 {
        1
    } else if len <= 256 * 1024 {
        2
    } else if len <= 1024 * 1024 {
        3
    } else {
        4
    };
    STAT_CB_HIST[idx].fetch_add(1, Ordering::Relaxed);
    STAT_CB_HIST[if is_wc { 5 } else { 6 }].fetch_add(1, Ordering::Relaxed);
}

// ============================================================================
// Pure Circular Ring Allocator & 64B Watch-Diff Helpers (Unit-Testable)
// ============================================================================

#[derive(Debug)]
struct RingRing {
    capacity: usize,
    write_pos: usize,
    in_flight: VecDeque<(u64, usize, usize)>,
    staged: Vec<(usize, usize)>,
}

impl RingRing {
    fn new(capacity: usize) -> Self {
        assert!(capacity >= RING_ALIGN * 2 && capacity.is_multiple_of(RING_ALIGN));
        Self {
            capacity,
            write_pos: 0,
            in_flight: VecDeque::with_capacity(16),
            staged: Vec::with_capacity(8),
        }
    }

    fn max_chunk(&self) -> usize {
        (self.capacity / 2) & !(RING_ALIGN - 1)
    }

    fn reclaim(&mut self, completed_fence: u64) {
        while let Some(&(f, _, _)) = self.in_flight.front() {
            if f <= completed_fence {
                let _ = self.in_flight.pop_front();
            } else {
                break;
            }
        }
        if self.in_flight.is_empty() && self.staged.is_empty() {
            self.write_pos = 0;
        }
    }

    fn used_bytes(&self) -> usize {
        let flight: usize = self.in_flight.iter().map(|&(_, s, e)| e - s).sum();
        let staged: usize = self.staged.iter().map(|&(s, e)| e - s).sum();
        (flight + staged).min(self.capacity)
    }

    fn first_conflict(&self, lo: usize, hi: usize) -> Option<Option<u64>> {
        for &(s, e) in &self.staged {
            if lo < e && s < hi {
                // Overlaps bytes staged in the current open command list (must flush current list first).
                return Some(None);
            }
        }
        for &(fence_val, s, e) in &self.in_flight {
            if lo < e && s < hi {
                return Some(Some(fence_val));
            }
        }
        None
    }

    fn record_staged(&mut self, start: usize, end: usize) {
        if let Some((_, last_end)) = self.staged.last_mut()
            && *last_end == start
        {
            *last_end = end;
            return;
        }
        self.staged.push((start, end));
    }

    /// Attempts to allocate `len` bytes (`1 <= len <= max_chunk()`), returning `Ok(offset)`
    /// on success or `Err(wait_fence)` (`None` = flush current staged batch first;
    /// `Some(val)` = wait on `copy_fence >= val` after flushing).
    fn try_alloc(&mut self, len: usize) -> Result<usize, Option<u64>> {
        let aligned_need = len.max(1).next_multiple_of(RING_ALIGN);
        debug_assert!(aligned_need <= self.capacity);

        let cand = self.write_pos.next_multiple_of(RING_ALIGN);
        if cand + aligned_need <= self.capacity {
            if let Some(conflict) = self.first_conflict(cand, cand + aligned_need) {
                return Err(conflict);
            }
            let end = cand + aligned_need;
            self.record_staged(cand, end);
            self.write_pos = if end == self.capacity { 0 } else { end };
            return Ok(cand);
        }

        // Wrap to offset 0.
        if let Some(conflict) = self.first_conflict(0, aligned_need) {
            return Err(conflict);
        }
        self.record_staged(0, aligned_need);
        self.write_pos = if aligned_need == self.capacity { 0 } else { aligned_need };
        Ok(0)
    }

    fn commit_batch(&mut self, fence_val: u64) {
        for (s, e) in self.staged.drain(..) {
            self.in_flight.push_back((fence_val, s, e));
        }
    }
}

/// Refines a dirty span `src` against `mirror` at 64-byte cache-line granularity, updating
/// `mirror` in place and appending `(rel_offset, byte_len)` runs (coalescing clean gaps
/// `<= WATCH_COALESCE_GAP_BYTES`).
fn diff_and_update_64b(src: &[u8], mirror: &mut [u8], out: &mut Vec<(usize, usize)>) {
    debug_assert_eq!(src.len(), mirror.len());
    let n = src.len();
    let mut i = 0usize;
    let mut open: Option<(usize, usize)> = None;

    while i < n {
        let step = (n - i).min(CACHE_LINE_BYTES);
        if src[i..i + step] != mirror[i..i + step] {
            mirror[i..i + step].copy_from_slice(&src[i..i + step]);
            match &mut open {
                Some((_, end)) if i <= *end + WATCH_COALESCE_GAP_BYTES => {
                    // Also keep any bridged gap in sync (mirror already equals src on clean lines).
                    *end = i + step;
                }
                Some((start, end)) => {
                    out.push((*start, *end - *start));
                    open = Some((i, i + step));
                }
                None => {
                    open = Some((i, i + step));
                }
            }
        }
        i += step;
    }
    if let Some((start, end)) = open {
        out.push((start, end - start));
    }
}

// ============================================================================
// Dedicated D3D12 COPY Queue Engine + 174 MiB DEFAULT Fed Heap
// ============================================================================

struct CopyCmdSlot {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    fence_val: u64,
}

struct FedCopyState {
    cmd_pool: VecDeque<CopyCmdSlot>,
    ring: RingRing,
    next_fence: u64,
    last_signalled: u64,
    waited_queues: Vec<(usize, u64)>,
    pending_uav_fences: [Option<(ID3D12Fence, u64)>; 2],
    drained_spans: Vec<FedSpan>,
    refined_spans: Vec<FedSpan>,
    /// Pre-staged `(dst_off, ring_off, len)` tuples copied lock-free on producer threads.
    pre_staged: Vec<(usize, usize, usize)>,
    watch_mirror: Vec<u8>,
    watch_seeded: bool,
}

struct FedHeapGpu {
    start: usize,
    end: usize,
    heap: ID3D12Heap,
    buffer: ID3D12Resource,
    gpu: u64,
    ring_buffer: ID3D12Resource,
    ring_ptr: *mut u8,
    copy_queue: ID3D12CommandQueue,
    copy_fence: ID3D12Fence,
    copy_event: HANDLE,
    state: Mutex<FedCopyState>,
}

// SAFETY: D3D12 interfaces are free-threaded; mutable ring/list state is guarded by `state: Mutex`.
unsafe impl Send for FedHeapGpu {}
// SAFETY: As above.
unsafe impl Sync for FedHeapGpu {}

impl Drop for FedHeapGpu {
    fn drop(&mut self) {
        let none = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: `ring_buffer` was persistently mapped once in `make_fed_heap`, and `copy_event` is owned here.
        unsafe {
            self.ring_buffer.Unmap(0, Some(&none));
            let _ = CloseHandle(self.copy_event);
        }
    }
}

fn buffer_resource_desc(width: u64, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: width.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    }
}

fn create_copy_slot(device: &ID3D12Device) -> Result<CopyCmdSlot, String> {
    // SAFETY: plain D3D12 `COPY` allocator + command list creation; closed immediately for pool reuse.
    unsafe {
        let allocator: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)
            .map_err(|e| format!("CreateCommandAllocator(COPY) failed: {e}"))?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)
            .map_err(|e| format!("CreateCommandList(COPY) failed: {e}"))?;
        list.Close()
            .map_err(|e| format!("Close(COPY list) failed: {e}"))?;
        Ok(CopyCmdSlot {
            allocator,
            list,
            fence_val: 0,
        })
    }
}

fn make_fed_heap_on_device(
    device: &ID3D12Device,
    start: usize,
    len: usize,
    ring_cap: usize,
) -> Result<FedHeapGpu, String> {
    let heap_desc = D3D12_HEAP_DESC {
        SizeInBytes: len as u64,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain DEFAULT buffer heap creation.
    unsafe { device.CreateHeap(&heap_desc, &mut heap) }
        .map_err(|e| format!("CreateHeap(DEFAULT {} MiB) failed: {e}", len >> 20))?;
    let heap = heap.ok_or("CreateHeap returned None")?;

    let mut buffer: Option<ID3D12Resource> = None;
    let buf_desc = buffer_resource_desc(len as u64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    // SAFETY: placed at offset 0 of `heap` in `COMMON` state.
    unsafe {
        device.CreatePlacedResource(
            &heap,
            0,
            &buf_desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut buffer,
        )
    }
    .map_err(|e| format!("CreatePlacedResource(DEFAULT {} MiB) failed: {e}", len >> 20))?;
    let buffer = buffer.ok_or("CreatePlacedResource returned None")?;
    // SAFETY: live D3D12 buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };

    let upload_props = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_UPLOAD,
        ..Default::default()
    };
    let ring_desc = buffer_resource_desc(ring_cap as u64, D3D12_RESOURCE_FLAG_NONE);
    let mut ring_buffer: Option<ID3D12Resource> = None;
    // SAFETY: committed UPLOAD ring creation.
    unsafe {
        device.CreateCommittedResource(
            &upload_props,
            D3D12_HEAP_FLAG_NONE,
            &ring_desc,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            None,
            &mut ring_buffer,
        )
    }
    .map_err(|e| format!("CreateCommittedResource(UPLOAD {} MiB) failed: {e}", ring_cap >> 20))?;
    let ring_buffer = ring_buffer.ok_or("CreateCommittedResource(UPLOAD) returned None")?;

    let mut mapped: *mut c_void = std::ptr::null_mut();
    let no_read = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: persistent write-only CPU mapping of `UPLOAD` ring.
    unsafe { ring_buffer.Map(0, Some(&no_read), Some(&mut mapped)) }
        .map_err(|e| format!("Map(UPLOAD {} MiB) failed: {e}", ring_cap >> 20))?;
    if mapped.is_null() {
        // SAFETY: paired with `Map` above.
        unsafe {
            ring_buffer.Unmap(0, Some(&no_read));
        }
        return Err("Map(UPLOAD) returned null pointer".into());
    }

    let copy_queue: ID3D12CommandQueue =
        // SAFETY: dedicated `D3D12_COMMAND_LIST_TYPE_COPY` queue creation.
        unsafe {
            device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_COPY,
                ..Default::default()
            })
        }
        .map_err(|e| format!("CreateCommandQueue(COPY) failed: {e}"))?;

    // SAFETY: monotonic fence + Win32 auto-reset event for ring backpressure.
    let copy_fence: ID3D12Fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }
        .map_err(|e| format!("CreateFence(COPY) failed: {e}"))?;
    let copy_event = match unsafe { CreateEventW(None, false, false, None) } {
        Ok(ev) => ev,
        Err(e) => {
            // SAFETY: unmap `ring_buffer` before returning error.
            unsafe {
                ring_buffer.Unmap(0, Some(&no_read));
            }
            return Err(format!("CreateEventW(COPY) failed: {e}"));
        }
    };

    let mut cmd_pool = VecDeque::with_capacity(4);
    for _ in 0..2 {
        match create_copy_slot(device) {
            Ok(slot) => cmd_pool.push_back(slot),
            Err(e) => {
                // SAFETY: clean up mapped ring and event handle on error.
                unsafe {
                    ring_buffer.Unmap(0, Some(&no_read));
                    let _ = CloseHandle(copy_event);
                }
                return Err(e);
            }
        }
    }

    Ok(FedHeapGpu {
        start,
        end: start + len,
        heap,
        buffer,
        gpu,
        ring_buffer,
        ring_ptr: mapped.cast::<u8>(),
        copy_queue,
        copy_fence,
        copy_event,
        state: Mutex::new(FedCopyState {
            cmd_pool,
            ring: RingRing::new(ring_cap),
            next_fence: 0,
            last_signalled: 0,
            waited_queues: Vec::with_capacity(4),
            pending_uav_fences: [None, None],
            drained_spans: Vec::with_capacity(512),
            refined_spans: Vec::with_capacity(512),
            pre_staged: Vec::with_capacity(256),
            watch_mirror: Vec::new(),
            watch_seeded: false,
        }),
    })
}

pub(crate) fn heap_private(at: usize, len: usize) {
    let Some(layout) = wanted() else {
        return;
    };
    if len <= layout.prefix {
        return;
    }
    let Some(host) = crate::host::host() else {
        tracing::warn!("VICTORY_FED_HEAP: no host device when graphics heap was allocated");
        return;
    };
    let tail_start = at + layout.prefix;
    let tail_len = (len - layout.prefix).min(FED_HEAP_TAIL_BYTES);
    let ring_cap = ring_capacity_bytes();

    match make_fed_heap_on_device(&host.device, tail_start, tail_len, ring_cap) {
        Ok(fed) => {
            crate::host::name(&fed.buffer, || {
                format!("fed graphics heap {tail_start:#x}+{tail_len:#x} (DEFAULT)")
            });
            crate::host::name(&fed.ring_buffer, || {
                format!("fed graphics heap upload ring ({} MiB)", ring_cap >> 20)
            });
            let raw_key = fed.buffer.as_raw() as usize as u64;
            let gpu_va = fed.gpu;
            if FED.set(fed).is_err() {
                tracing::warn!("VICTORY_FED_HEAP: fed heap already initialized");
                return;
            }
            victory_core::fed_heap::register_heap_region(at, len);
            RAW_BUF_KEY.store(raw_key, Ordering::Release);
            RANGE[0].store(tail_start as u64, Ordering::SeqCst);
            RANGE[1].store((tail_start + tail_len) as u64, Ordering::SeqCst);
            victory_core::larp_bus::register_gpu_mem_callbacks(
                on_producer_buf_write,
                on_gbuf_release_disarm,
                |_addr, _len| {},
            );
            if async_worker_enabled() {
                let sync = ASYNC_WORKER.get_or_init(|| AsyncCopySync {
                    mu: Mutex::new((0, 0)),
                    cv_req: Condvar::new(),
                    cv_done: Condvar::new(),
                });
                let _ = std::thread::Builder::new()
                    .name("fed-copy-worker".to_string())
                    .spawn(move || loop {
                        let target_gen = {
                            let mut g = sync.mu.lock().unwrap_or_else(|e| e.into_inner());
                            while g.0 == g.1 {
                                g = sync.cv_req.wait(g).unwrap_or_else(|e| e.into_inner());
                            }
                            g.0
                        };
                        run_copy_drain_internal(true, None);
                        let mut g = sync.mu.lock().unwrap_or_else(|e| e.into_inner());
                        if g.1 < target_gen {
                            g.1 = target_gen;
                        }
                        sync.cv_done.notify_all();
                    });
            }
            tracing::info!(
                mode = ?mode(),
                alloc_base = format_args!("{at:#x}"),
                tail_start = format_args!("{tail_start:#x}"),
                tail_mb = tail_len >> 20,
                ring_mb = ring_cap >> 20,
                gpu = format_args!("{gpu_va:#x}"),
                cbv_align = cbv_align_level(),
                rebar_small = rebar_small_on(),
                wc_no_back = wc_no_back_cutoff().is_some(),
                async_worker = async_worker_enabled(),
                producer_stage = producer_stage_enabled(),
                band_exclusion = victory_core::fed_heap::band_exclusion_enabled(),
                "VICTORY_FED_HEAP on: 174 MiB DEFAULT buffer + dedicated D3D12 COPY queue"
            );
            if producer_stage_enabled() {
                tracing::info!(
                    min_kb = producer_stage_min_bytes() >> 10,
                    ring_mb = ring_cap >> 20,
                    "VICTORY_FED_PRODUCER_STAGE on: lock-free producer UPLOAD ring staging with drain-hold TOCTOU guard"
                );
            }
            if victory_core::fed_heap::take_band_exclusion_log_once() {
                tracing::info!(
                    "VICTORY_FED_BAND_EXCLUSION on: disjoint FedBand VA exclusion + DirtySummary 2nd-level bitmap"
                );
            }
        }
        Err(why) => {
            tracing::warn!(
                why,
                "VICTORY_FED_HEAP refused on host GPU: falling back to regular buffer shadows"
            );
        }
    }
}

impl FedHeapGpu {
    fn acquire_cmd_slot(
        &self,
        device: &ID3D12Device,
        st: &mut FedCopyState,
    ) -> Result<CopyCmdSlot, String> {
        // SAFETY: plain fence query.
        let completed = unsafe { self.copy_fence.GetCompletedValue() };
        if let Some(front) = st.cmd_pool.front()
            && front.fence_val <= completed
        {
            let slot = st.cmd_pool.pop_front().expect("checked front");
            // SAFETY: GPU completed `slot.fence_val <= completed`.
            unsafe {
                slot.allocator
                    .Reset()
                    .map_err(|e| format!("Reset(COPY allocator) failed: {e}"))?;
                slot.list
                    .Reset(&slot.allocator, None)
                    .map_err(|e| format!("Reset(COPY list) failed: {e}"))?;
            }
            return Ok(slot);
        }
        let slot = create_copy_slot(device)?;
        // SAFETY: freshly created closed slot; open for recording.
        unsafe {
            slot.allocator
                .Reset()
                .map_err(|e| format!("Reset(new COPY allocator) failed: {e}"))?;
            slot.list
                .Reset(&slot.allocator, None)
                .map_err(|e| format!("Reset(new COPY list) failed: {e}"))?;
        }
        Ok(slot)
    }

    fn kick_cmd_slot(&self, st: &mut FedCopyState, mut slot: CopyCmdSlot) -> Result<u64, String> {
        // Strict GPU-timeline wait for prior Direct/Compute submission before `COPY` kick
        // (enforces legal D3D12 `COMMON` state decay and UAV/read-after-write ordering).
        if serialize_all_on_copy() || serialize_uav_on_copy() {
            for pending in &mut st.pending_uav_fences {
                if let Some((gpu_fence, gpu_val)) = pending.take() {
                    // SAFETY: cross-queue GPU wait on live `DIRECT`/`COMPUTE` fence before `COPY` kick.
                    let _ = unsafe { self.copy_queue.Wait(&gpu_fence, gpu_val) };
                }
            }
        } else {
            st.pending_uav_fences = [None, None];
        }

        // SAFETY: close recorded `COPY` list, execute on `copy_queue`, and signal monotonic `copy_fence`.
        let val = unsafe {
            slot.list
                .Close()
                .map_err(|e| format!("Close(COPY list) failed: {e}"))?;
            crate::host::before_send(&self.copy_queue);
            let cmd: ID3D12CommandList = slot
                .list
                .cast()
                .map_err(|e| format!("cast(ID3D12CommandList) failed: {e}"))?;
            self.copy_queue.ExecuteCommandLists(&[Some(cmd)]);
            st.next_fence += 1;
            let val = st.next_fence;
            self.copy_queue
                .Signal(&self.copy_fence, val)
                .map_err(|e| format!("Signal(copy_fence, {val}) failed: {e}"))?;
            val
        };
        slot.fence_val = val;
        st.last_signalled = val;
        let ring_used = st.ring.used_bytes() as u64;
        STAT_RING_PEAK_BYTES.fetch_max(ring_used, Ordering::Relaxed);
        st.ring.commit_batch(val);
        st.cmd_pool.push_back(slot);
        STAT_COPY_BATCHES.fetch_add(1, Ordering::Relaxed);
        Ok(val)
    }

    fn wait_copy_fence(&self, target_val: u64) {
        // SAFETY: `copy_fence` and `copy_event` belong to `self` and `target_val <= st.last_signalled`.
        unsafe {
            if self.copy_fence.GetCompletedValue() >= target_val {
                return;
            }
            if self
                .copy_fence
                .SetEventOnCompletion(target_val, self.copy_event)
                .is_ok()
            {
                let _ = WaitForSingleObject(self.copy_event, INFINITE);
            }
        }
    }

    fn ensure_target_queue_waits(&self, st: &mut FedCopyState, target_queue: &ID3D12CommandQueue) {
        let sig = st.last_signalled;
        if sig == 0 {
            return;
        }
        // SAFETY: plain fence query.
        if unsafe { self.copy_fence.GetCompletedValue() } >= sig {
            return;
        }
        let q_key = target_queue.as_raw() as usize;
        if let Some((_, last_w)) = st.waited_queues.iter_mut().find(|(k, _)| *k == q_key) {
            if *last_w >= sig {
                return;
            }
            // SAFETY: GPU-side fence wait ordering `target_queue` after `copy_queue` batch `sig`.
            let _ = unsafe { target_queue.Wait(&self.copy_fence, sig) };
            *last_w = sig;
            return;
        }
        // SAFETY: GPU-side fence wait ordering `target_queue` after `copy_queue` batch `sig`.
        let _ = unsafe { target_queue.Wait(&self.copy_fence, sig) };
        st.waited_queues.push((q_key, sig));
    }

    /// Stages `spans` (offsets relative to `self.start`, reading source bytes from `src_base + offset`)
    /// through the `UPLOAD` ring onto `self.copy_queue`, then orders `target_queue` behind `copy_fence`.
    fn upload_spans_and_wait(
        &self,
        device: &ID3D12Device,
        st: &mut FedCopyState,
        src_base: usize,
        spans: &[FedSpan],
        target_queue: Option<&ID3D12CommandQueue>,
    ) -> Result<(), String> {
        let pre_staged = std::mem::take(&mut st.pre_staged);
        if spans.is_empty() && pre_staged.is_empty() {
            st.pre_staged = pre_staged;
            if let Some(tq) = target_queue {
                let t_k = std::time::Instant::now();
                self.ensure_target_queue_waits(st, tq);
                STAT_SYNC_KICK_NS.fetch_add(t_k.elapsed().as_nanos() as u64, Ordering::Relaxed);
            }
            return Ok(());
        }

        // SAFETY: plain fence query.
        let completed = unsafe { self.copy_fence.GetCompletedValue() };
        st.ring.reclaim(completed);

        let max_chunk = st.ring.max_chunk();
        let heap_len = self.end - self.start;
        let mut slot: Option<CopyCmdSlot> = None;
        let mut recorded_in_slot = 0usize;
        let mut total_bytes = 0u64;
        let mut total_spans = 0u64;

        // First emit already-copied producer-staged spans (ZERO `memcpy` on sending thread!).
        if !pre_staged.is_empty() {
            let t_m = std::time::Instant::now();
            if slot.is_none() {
                slot = Some(self.acquire_cmd_slot(device, st)?);
            }
            let active_slot = slot.as_ref().expect("acquired above");
            for &(dst_off, ring_off, chunk_len) in &pre_staged {
                // SAFETY: `ring_off..ring_off+chunk_len` was already copied lock-free on producer thread.
                unsafe {
                    active_slot.list.CopyBufferRegion(
                        &self.buffer,
                        dst_off as u64,
                        &self.ring_buffer,
                        ring_off as u64,
                        chunk_len as u64,
                    );
                }
                recorded_in_slot += 1;
                total_spans += 1;
                total_bytes += chunk_len as u64;
            }
            STAT_SYNC_MEMCPY_NS.fetch_add(t_m.elapsed().as_nanos() as u64, Ordering::Relaxed);
        }
        let mut pre_staged_reuse = pre_staged;
        pre_staged_reuse.clear();
        st.pre_staged = pre_staged_reuse;

        for span in spans {
            let mut dst_off = span.offset as usize;
            let end_off = dst_off.saturating_add(span.len as usize).min(heap_len);
            while dst_off < end_off {
                let chunk_len = (end_off - dst_off).min(max_chunk);
                let ring_off = loop {
                    match st.ring.try_alloc(chunk_len) {
                        Ok(off) => break off,
                        Err(conflict) => {
                            let flushed_val = if recorded_in_slot > 0
                                && let Some(open_slot) = slot.take()
                            {
                                recorded_in_slot = 0;
                                let t_k = std::time::Instant::now();
                                let v = self.kick_cmd_slot(st, open_slot)?;
                                STAT_SYNC_KICK_NS.fetch_add(t_k.elapsed().as_nanos() as u64, Ordering::Relaxed);
                                Some(v)
                            } else {
                                None
                            };
                            let wait_target = match (conflict, flushed_val) {
                                (Some(v), _) => v,
                                (None, Some(v)) => v,
                                (None, None) => st.last_signalled,
                            };
                            if wait_target > 0 {
                                STAT_RING_WAITS.fetch_add(1, Ordering::Relaxed);
                                let t_w = std::time::Instant::now();
                                self.wait_copy_fence(wait_target);
                                STAT_SYNC_WAIT_NS.fetch_add(t_w.elapsed().as_nanos() as u64, Ordering::Relaxed);
                            }
                            // SAFETY: plain fence query after completion wait.
                            let done_now = unsafe { self.copy_fence.GetCompletedValue() };
                            st.ring.reclaim(done_now);
                        }
                    }
                };

                let t_m = std::time::Instant::now();
                if slot.is_none() {
                    slot = Some(self.acquire_cmd_slot(device, st)?);
                }
                let active_slot = slot.as_ref().expect("acquired above");

                // SAFETY: `src_base + dst_off` lies within `[src_base, src_base + heap_len)`,
                // and `ring_ptr + ring_off` is an exclusive in-bounds slice of `ring_buffer`.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        (src_base + dst_off) as *const u8,
                        self.ring_ptr.add(ring_off),
                        chunk_len,
                    );
                    active_slot.list.CopyBufferRegion(
                        &self.buffer,
                        dst_off as u64,
                        &self.ring_buffer,
                        ring_off as u64,
                        chunk_len as u64,
                    );
                }
                STAT_SYNC_MEMCPY_NS.fetch_add(t_m.elapsed().as_nanos() as u64, Ordering::Relaxed);

                recorded_in_slot += 1;
                total_spans += 1;
                total_bytes += chunk_len as u64;
                dst_off += chunk_len;
            }
        }

        let t_k = std::time::Instant::now();
        if recorded_in_slot > 0
            && let Some(open_slot) = slot.take()
        {
            let _ = self.kick_cmd_slot(st, open_slot)?;
        } else if let Some(unused_slot) = slot.take() {
            // Close unused slot and return to pool cleanly.
            // SAFETY: open empty list returned to closed state.
            unsafe {
                let _ = unused_slot.list.Close();
            }
            st.cmd_pool.push_front(unused_slot);
        }

        STAT_COPY_SPANS.fetch_add(total_spans, Ordering::Relaxed);
        STAT_COPY_BYTES.fetch_add(total_bytes, Ordering::Relaxed);
        if let Some(tq) = target_queue {
            self.ensure_target_queue_waits(st, tq);
        }
        STAT_SYNC_KICK_NS.fetch_add(t_k.elapsed().as_nanos() as u64, Ordering::Relaxed);
        Ok(())
    }
}

/// Wakes `fed-copy-worker` right BEFORE `drop(h.heaps)` on the sending thread so harvesting,
/// upload-ring `memcpy`, and `COPY` queue submission overlap in parallel with recording workers.
#[inline]
pub(crate) fn begin_async_sync() {
    if !active() || !async_worker_enabled() {
        return;
    }
    let Some(sync) = ASYNC_WORKER.get() else {
        return;
    };
    let mut g = sync.mu.lock().unwrap_or_else(|e| e.into_inner());
    g.0 = g.0.wrapping_add(1);
    sync.cv_req.notify_one();
}

fn producer_stage_min_bytes() -> usize {
    static MIN_B: OnceLock<usize> = OnceLock::new();
    *MIN_B.get_or_init(|| {
        std::env::var("VICTORY_FED_PSTAGE_MIN_KB")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(4)
            .saturating_mul(1024)
    })
}

trait ProducerRingHost {
    fn ring_and_prestaged(&mut self) -> (&mut RingRing, &mut Vec<(usize, usize, usize)>);
}

impl ProducerRingHost for FedCopyState {
    #[inline]
    fn ring_and_prestaged(&mut self) -> (&mut RingRing, &mut Vec<(usize, usize, usize)>) {
        (&mut self.ring, &mut self.pre_staged)
    }
}

struct DrainHoldGuard<'a>(&'a AtomicUsize);

impl Drop for DrainHoldGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Acquires `mu` only after raising `hold > 0` and verifying `in_flight == 0` **inside** `mu`.
/// Closes the TOCTOU window between `RingRing::try_alloc` and `pre_staged.push` without risking
/// deadlock (drops `mu` whenever `in_flight != 0` so finishing producers can push and release).
fn acquire_drain_locked<'a, T>(
    hold: &'a AtomicUsize,
    in_flight: &AtomicUsize,
    mu: &'a Mutex<T>,
) -> (DrainHoldGuard<'a>, std::sync::MutexGuard<'a, T>) {
    hold.fetch_add(1, Ordering::AcqRel);
    let guard = DrainHoldGuard(hold);
    let st = loop {
        while in_flight.load(Ordering::Acquire) != 0 {
            std::hint::spin_loop();
        }
        let st = mu.lock().unwrap_or_else(|e| e.into_inner());
        if in_flight.load(Ordering::Acquire) == 0 {
            break st;
        }
        drop(st);
        std::hint::spin_loop();
    };
    (guard, st)
}

#[allow(clippy::too_many_arguments)]
fn try_stage_single_fragment_core<S, FCompleted, FMark>(
    state_mu: &Mutex<S>,
    ring_ptr: *mut u8,
    heap_start: usize,
    lo: usize,
    hi: usize,
    min_bytes: usize,
    pstage_on: bool,
    drain_hold: &AtomicUsize,
    in_flight: &AtomicUsize,
    in_harvest: bool,
    completed_fence: FCompleted,
    mut mark_dirty: FMark,
) -> bool
where
    S: ProducerRingHost,
    FCompleted: FnOnce() -> u64,
    FMark: FnMut(usize, usize),
{
    let copy_len = hi.saturating_sub(lo);
    if copy_len == 0 {
        return true;
    }
    if !pstage_on
        || copy_len < min_bytes
        || drain_hold.load(Ordering::Acquire) != 0
        || in_harvest
    {
        mark_dirty(lo, copy_len);
        if pstage_on {
            STAT_PSTAGE_FALLBACK_BYTES.fetch_add(copy_len as u64, Ordering::Relaxed);
        }
        return false;
    }
    let dst_off = lo - heap_start;

    // Step 1: lock `state_mu` only long enough to re-check `drain_hold`, guard `cap_limit`,
    // reserve `ring_off`, and bump `in_flight` BEFORE releasing the lock.
    let ring_off = {
        let mut st = state_mu.lock().unwrap_or_else(|e| e.into_inner());
        let (ring, _) = st.ring_and_prestaged();
        let cap_limit = (8 << 20).min(ring.max_chunk());
        if drain_hold.load(Ordering::Acquire) != 0 || copy_len > cap_limit {
            drop(st);
            mark_dirty(lo, copy_len);
            STAT_PSTAGE_FALLBACK_BYTES.fetch_add(copy_len as u64, Ordering::Relaxed);
            return false;
        }
        let completed = completed_fence();
        ring.reclaim(completed);
        match ring.try_alloc(copy_len) {
            Ok(off) => {
                in_flight.fetch_add(1, Ordering::AcqRel);
                off
            }
            Err(_) => {
                // Ring busy: fall back to `DIRTY_WORDS` without stalling title worker threads.
                drop(st);
                mark_dirty(lo, copy_len);
                STAT_PSTAGE_FALLBACK_BYTES.fetch_add(copy_len as u64, Ordering::Relaxed);
                return false;
            }
        }
    };

    // Step 2: lock-free `memcpy` on the title worker thread (ZERO sending-thread CPU cost!).
    // SAFETY: `[lo, hi)` lies inside committed guest heap RAM and `ring_off..ring_off+copy_len`
    // is an exclusive in-bounds staged slice of the mapped `UPLOAD` ring.
    unsafe {
        std::ptr::copy_nonoverlapping(lo as *const u8, ring_ptr.add(ring_off), copy_len);
    }

    // Step 3: publish `(dst_off, ring_off, copy_len)` and decrement `in_flight` while holding
    // `state_mu` so `acquire_drain_locked` immediately observes a consistent `(staged, pre_staged)`.
    {
        let mut st = state_mu.lock().unwrap_or_else(|e| e.into_inner());
        let (_, pre_staged) = st.ring_and_prestaged();
        pre_staged.push((dst_off, ring_off, copy_len));
        in_flight.fetch_sub(1, Ordering::Release);
    }
    STAT_PRODUCER_STAGED_BYTES.fetch_add(copy_len as u64, Ordering::Relaxed);
    STAT_PSTAGE_SPANS.fetch_add(1, Ordering::Relaxed);
    true
}

#[allow(clippy::too_many_arguments)]
fn stage_or_mark_range_core<S, FCompleted, FMark>(
    state_mu: &Mutex<S>,
    ring_ptr: *mut u8,
    heap_start: usize,
    dma_end: usize,
    addr: usize,
    len: usize,
    band_table: &victory_core::fed_heap::BandExclusionTable,
    min_bytes: usize,
    pstage_on: bool,
    drain_hold: &AtomicUsize,
    in_flight: &AtomicUsize,
    in_harvest: bool,
    mut completed_fence: FCompleted,
    mut mark_dirty: FMark,
) -> usize
where
    S: ProducerRingHost,
    FCompleted: FnMut() -> u64,
    FMark: FnMut(usize, usize),
{
    let end = addr.saturating_add(len);
    if end <= heap_start || addr >= dma_end {
        return 0;
    }
    let lo = addr.max(heap_start);
    let hi = end.min(dma_end);
    if lo >= hi {
        return 0;
    }
    let mut stack = [FedBand::default(); FED_MAX_BANDS];
    if let Some((n, excluded)) = band_table.subtract_into(lo, hi, &mut stack) {
        for f in &stack[..n] {
            let _ = try_stage_single_fragment_core(
                state_mu,
                ring_ptr,
                heap_start,
                f.lo,
                f.hi,
                min_bytes,
                pstage_on,
                drain_hold,
                in_flight,
                in_harvest,
                &mut completed_fence,
                &mut mark_dirty,
            );
        }
        excluded
    } else {
        let mut spill = Vec::with_capacity(FED_MAX_BANDS * 2);
        let excluded = band_table.subtract_vec(lo, hi, &mut spill);
        for f in &spill {
            let _ = try_stage_single_fragment_core(
                state_mu,
                ring_ptr,
                heap_start,
                f.lo,
                f.hi,
                min_bytes,
                pstage_on,
                drain_hold,
                in_flight,
                in_harvest,
                &mut completed_fence,
                &mut mark_dirty,
            );
        }
        excluded
    }
}

fn on_producer_buf_write(addr: usize, len: usize, _kind: u8) -> bool {
    if !active() {
        return false;
    }
    let pstage_on = producer_stage_enabled();
    let band_excl_on = victory_core::fed_heap::band_exclusion_enabled();
    if !pstage_on && !band_excl_on {
        return false;
    }
    let Some(fed) = FED.get() else {
        return false;
    };
    let dma_end = fed
        .start
        .saturating_add(victory_core::fed_heap::dma_limit_bytes().min(fed.end - fed.start));
    let min_bytes = producer_stage_min_bytes();
    let in_harvest = victory_core::larp_bus::in_submit_harvest();
    let excluded = stage_or_mark_range_core(
        &fed.state,
        fed.ring_ptr,
        fed.start,
        dma_end,
        addr,
        len,
        victory_core::fed_heap::tracker().band_table(),
        min_bytes,
        pstage_on,
        &PRODUCER_DRAIN_HOLD,
        &IN_FLIGHT_PRODUCER_COPIES,
        in_harvest,
        // SAFETY: `fed.copy_fence` lives in static `FED` for process lifetime.
        || unsafe { fed.copy_fence.GetCompletedValue() },
        |sub_lo, sub_len| victory_core::fed_heap::mark_range(sub_lo, sub_len),
    );
    if excluded > 0 {
        STAT_BAND_EXCLUDED_BYTES.fetch_add(excluded as u64, Ordering::Relaxed);
    }
    true
}

fn on_gbuf_release_disarm(addr: usize, len: usize) {
    disarm_gbuf_veh(addr, len);
}

fn run_copy_drain_internal(run_harvester: bool, target_queue: Option<&ID3D12CommandQueue>) {
    let (Some(fed), Some(host)) = (FED.get(), crate::host::host()) else {
        return;
    };
    // `_drain_hold` drops AFTER `st` (reverse tuple binding drop order), keeping new producers
    // routed to `DIRTY_WORDS` for the entire locked drain + `upload_spans_and_wait` window.
    let (_drain_hold, mut st) = acquire_drain_locked(
        &PRODUCER_DRAIN_HOLD,
        &IN_FLIGHT_PRODUCER_COPIES,
        &fed.state,
    );
    let FedCopyState {
        drained_spans,
        refined_spans,
        watch_mirror,
        watch_seeded,
        ..
    } = &mut *st;

    let t_h = std::time::Instant::now();
    if run_harvester {
        let _ = victory_core::fed_heap::drain_dirty_spans_for_submit(
            FED_DEFAULT_COALESCE_GAP_BLOCKS,
            drained_spans,
        );
    } else {
        let _ = victory_core::fed_heap::drain_dirty_spans_no_harvest(
            FED_DEFAULT_COALESCE_GAP_BLOCKS,
            drained_spans,
        );
    }
    STAT_SYNC_HARVEST_NS.fetch_add(t_h.elapsed().as_nanos() as u64, Ordering::Relaxed);

    let use_watch_diff = mode() == FedHeapMode::Watch;
    let heap_len = fed.end - fed.start;
    if use_watch_diff && !drained_spans.is_empty() {
        refined_spans.clear();
        if !*watch_seeded {
            watch_mirror.resize(heap_len, 0);
            for sp in drained_spans.iter() {
                let off = sp.offset as usize;
                let end = off.saturating_add(sp.len as usize).min(heap_len);
                if off < end {
                    // SAFETY: `[fed.start + off, fed.start + end)` is committed guest private RAM.
                    let src = unsafe {
                        std::slice::from_raw_parts((fed.start + off) as *const u8, end - off)
                    };
                    watch_mirror[off..end].copy_from_slice(src);
                    refined_spans.push(FedSpan {
                        offset: off as u32,
                        len: (end - off) as u32,
                    });
                }
            }
            *watch_seeded = true;
        } else {
            let mut local_runs = Vec::new();
            for sp in drained_spans.iter() {
                let off = sp.offset as usize;
                let end = off.saturating_add(sp.len as usize).min(heap_len);
                if off >= end {
                    continue;
                }
                // SAFETY: `[fed.start + off, fed.start + end)` is committed guest private RAM.
                let src = unsafe {
                    std::slice::from_raw_parts((fed.start + off) as *const u8, end - off)
                };
                local_runs.clear();
                diff_and_update_64b(src, &mut watch_mirror[off..end], &mut local_runs);
                for &(rel_off, run_len) in &local_runs {
                    refined_spans.push(FedSpan {
                        offset: (off + rel_off) as u32,
                        len: run_len as u32,
                    });
                }
            }
        }
    }

    let mut upload_list: Vec<FedSpan> = if use_watch_diff {
        std::mem::take(refined_spans)
    } else {
        std::mem::take(drained_spans)
    };

    if let Err(e) = fed.upload_spans_and_wait(&host.device, &mut st, fed.start, &upload_list, target_queue) {
        tracing::warn!(error = %e, "VICTORY_FED_HEAP: COPY queue sync failed");
    }

    upload_list.clear();
    if use_watch_diff {
        st.refined_spans = upload_list;
    } else {
        st.drained_spans = upload_list;
    }
}

/// Ensures the dedicated `D3D12_COMMAND_LIST_TYPE_COPY` queue has uploaded all dirty spans for
/// this submission and queues a GPU-side `target_queue.Wait(&copy_fence, val)` before
/// `target_queue.ExecuteCommandLists`.
pub(crate) fn sync_before_execute(target_queue: &ID3D12CommandQueue) {
    if !active() {
        return;
    }
    let t_send = std::time::Instant::now();
    if async_worker_enabled()
        && let Some(sync) = ASYNC_WORKER.get()
    {
        // Wait for the async batch kicked at `begin_async_sync()` (typically already complete).
        {
            let mut g = sync.mu.lock().unwrap_or_else(|e| e.into_inner());
            while g.1 < g.0 {
                g = sync.cv_done.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
        let has_late_work = victory_core::fed_heap::has_dirty_blocks()
            || IN_FLIGHT_PRODUCER_COPIES.load(Ordering::Acquire) != 0
            || FED.get().is_some_and(|fed| {
                !fed.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pre_staged
                    .is_empty()
            });
        if has_late_work {
            // Drain only late `wrote_through` / producer marks that arrived during `drop(h.heaps)`.
            run_copy_drain_internal(false, Some(target_queue));
        } else if let Some(fed) = FED.get() {
            let mut st = fed.state.lock().unwrap_or_else(|e| e.into_inner());
            fed.ensure_target_queue_waits(&mut st, target_queue);
        }
    } else {
        run_copy_drain_internal(true, Some(target_queue));
    }
    STAT_SYNC_SENDING_NS.fetch_add(t_send.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Emits a `D3D12_RESOURCE_BARRIER_TYPE_UAV` barrier on the `174 MiB` `DEFAULT` fed buffer
/// before `HostList::close()` so compute/shader UAV stores flush cleanly before common-state
/// decay at the end of `ExecuteCommandLists`.
pub(crate) fn emit_uav_barrier(list: &ID3D12GraphicsCommandList) {
    let Some(fed) = FED.get() else {
        return;
    };
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: borrowed unowned `ID3D12Resource` handle inside `ManuallyDrop`; `fed.buffer`
                // lives in `'static OnceLock` for the entire lifetime of the process.
                pResource: std::mem::ManuallyDrop::new(Some(unsafe {
                    std::mem::transmute_copy(&fed.buffer)
                })),
            }),
        },
    };
    // SAFETY: `list` is open for recording and `fed.buffer` lives for the lifetime of the process.
    unsafe {
        crate::barstat::rb(list, &[barrier]);
    }
}

/// Records the fence value of a `Direct` (`0`) or `Compute` (`1`) submission that read or wrote
/// `fed.buffer` (`VICTORY_FED_SERIALIZE_ALL=1` / `VICTORY_FED_SERIALIZE_UAV=1`).
pub(crate) fn note_gpu_executed(
    engine_idx: usize,
    fence: &ID3D12Fence,
    val: u64,
    wrote_uav: bool,
) {
    if !active() {
        return;
    }
    if wrote_uav {
        STAT_UAV_SUBMITS.fetch_add(1, Ordering::Relaxed);
    }
    if !serialize_all_on_copy() && !(wrote_uav && serialize_uav_on_copy()) {
        return;
    }
    let Some(fed) = FED.get() else {
        return;
    };
    let mut st = fed.state.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &mut st.pending_uav_fences[engine_idx.min(1)];
    match slot {
        Some((_, prev)) if *prev >= val => {}
        _ => *slot = Some((fence.clone(), val)),
    }
}

/// Whether VEH demand-copyback guard pages are armed for `VICTORY_FED_WC_NO_BACK=gbuf`
/// (`VICTORY_FED_GBUF_VEH`, default ON `1` whenever `gbuf` no-back is active; set `=0` to disable).
/// Automatically disabled when any S2 flag (`VICTORY_LS_FINALS`, `VICTORY_LS_BUFOBJ`,
/// `VICTORY_LS_WCDEMAND`) is enabled.
pub(crate) fn gbuf_veh_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if victory_core::larp_bus::check_s2_legacy_conflicts_once()
        || victory_core::larp_bus::check_copyback_legacy_conflicts_once()
    {
        return false;
    }
    wc_no_back_gbuf_mode() != 0
        && *ON.get_or_init(|| std::env::var_os("VICTORY_FED_GBUF_VEH").is_none_or(|v| v != "0"))
}

struct GbufVehEntry {
    /// Base VA of the armed `Shadow` / `gbuf` range.
    start: usize,
    /// `(page_number, old_protect)` for every interior page made `PAGE_NOACCESS`.
    pages: Vec<(usize, u32)>,
}

struct GbufVehState {
    /// `start_va -> entry`
    by_start: BTreeMap<usize, GbufVehEntry>,
    /// `page_number -> start_va` (O(log N) lookup inside VEH fault handler)
    page_owner: BTreeMap<usize, usize>,
}

static GBUF_VEH: OnceLock<Mutex<GbufVehState>> = OnceLock::new();

fn gbuf_veh_state() -> &'static Mutex<GbufVehState> {
    GBUF_VEH.get_or_init(|| {
        Mutex::new(GbufVehState {
            by_start: BTreeMap::new(),
            page_owner: BTreeMap::new(),
        })
    })
}

/// Address range `[from, to)` of our own module (matches `crate::land::reads::ours()`),
/// used inside `on_gbuf_veh_fault` to separate `by_us` vs `by_title` faults.
fn gbuf_veh_ours() -> (usize, usize) {
    static OURS: OnceLock<(usize, usize)> = OnceLock::new();
    *OURS.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            GetModuleHandleExW,
        };
        const FLAGS: u32 =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        let mut module = std::ptr::null_mut();
        // SAFETY: an address of ours, and room for the answer.
        if unsafe { GetModuleHandleExW(FLAGS, gbuf_veh_ours as *const u16, &mut module) } == 0 {
            return (0, 0);
        }
        let base = module as usize;
        // SAFETY: loaded PE image headers: `e_lfanew` at 0x3c, `SizeOfImage` at +24+56.
        let size = unsafe {
            let nt = base + std::ptr::read_unaligned((base + 0x3c) as *const u32) as usize;
            std::ptr::read_unaligned((nt + 24 + 56) as *const u32) as usize
        };
        (base, base + size)
    })
}

#[inline]
pub(crate) fn veh_disarm_epoch() -> u64 {
    VEH_DISARM_EPOCH.load(Ordering::Acquire)
}

pub(crate) fn check_gbuf_veh_armed(start: usize) -> (bool, u64) {
    let Some(mu) = GBUF_VEH.get() else {
        return (false, 0);
    };
    let st = mu.lock().unwrap_or_else(|e| e.into_inner());
    (st.by_start.contains_key(&start), VEH_DISARM_EPOCH.load(Ordering::Acquire))
}

fn install_gbuf_veh() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        gbuf_veh_ours();
        victory_core::larp_bus::register_gpu_mem_callbacks(
            on_producer_buf_write,
            on_gbuf_release_disarm,
            |_addr, _len| {},
        );
        use windows_sys::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler;
        // SAFETY: VEH handler only unprotects pages owned by `GBUF_VEH` and promotes them to `rb`.
        unsafe {
            AddVectoredExceptionHandler(1, Some(on_gbuf_veh_fault));
        }
    });
}

fn veh_query_prot(at: usize) -> Option<(u32, usize)> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let got = unsafe { VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)) };
    if got == 0 || info.State != MEM_COMMIT {
        return None;
    }
    Some((info.Protect, info.BaseAddress as usize + info.RegionSize - at))
}

/// Arms `PAGE_NOACCESS` VEH trap on interior 4 KiB pages of a `GpuOnly` buffer `[start, start+len)`
/// skipped by `VICTORY_FED_WC_NO_BACK=gbuf`. Idempotent: runs `VirtualProtect` once per buffer.
/// Returns `(armed_now_or_already, disarm_epoch)`.
pub(crate) fn arm_gbuf_veh(start: u64, len: u64) -> (bool, u64) {
    if !gbuf_veh_enabled() || len < 4096 {
        return (false, 0);
    }
    let start_u = start as usize;
    let end_u = start_u.saturating_add(len as usize);
    const PAGE: usize = 4096;
    let first_p = start_u.div_ceil(PAGE);
    let last_p = end_u / PAGE;
    if last_p <= first_p {
        return (false, 0);
    }
    install_gbuf_veh();
    let mut st = gbuf_veh_state().lock().unwrap_or_else(|e| e.into_inner());
    if st.by_start.contains_key(&start_u) {
        return (true, VEH_DISARM_EPOCH.load(Ordering::Acquire));
    }

    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, VirtualProtect};
    let mut armed_pages = Vec::new();
    for p in first_p..last_p {
        // Keep 64 KiB block-header pages (`p % 16 == 0`) and `crate::watch` guarded pages untouched,
        // matching `crate::land::reads`'s exact safety invariant.
        if (p & 15) == 0 || st.page_owner.contains_key(&p) || crate::watch::guarded(p * PAGE, p * PAGE + PAGE) {
            continue;
        }
        let at = p * PAGE;
        let Some((old, _)) = veh_query_prot(at) else {
            continue;
        };
        if old == PAGE_NOACCESS {
            continue;
        }
        let mut was = 0u32;
        // SAFETY: committed interior page of title memory; restored on first CPU touch or release.
        if unsafe { VirtualProtect(at as *const c_void, PAGE, PAGE_NOACCESS, &mut was) } != 0 {
            armed_pages.push((p, old));
            st.page_owner.insert(p, start_u);
        }
    }
    if !armed_pages.is_empty() {
        STAT_VEH_ARMED.fetch_add(1, Ordering::Relaxed);
        st.by_start.insert(
            start_u,
            GbufVehEntry {
                start: start_u,
                pages: armed_pages,
            },
        );
        (true, VEH_DISARM_EPOCH.load(Ordering::Acquire))
    } else {
        (false, 0)
    }
}

/// Restores original protection on any armed `gbuf` VEH pages belonging to `start` (or `[start, start+len)`).
pub(crate) fn disarm_gbuf_veh(start: usize, len: usize) {
    let Some(mu) = GBUF_VEH.get() else {
        return;
    };
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, VirtualProtect};
    const PAGE: usize = 4096;
    let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
    let mut keys = Vec::new();
    if st.by_start.contains_key(&start) {
        keys.push(start);
    } else if len > 0 {
        let end = start.saturating_add(len);
        for (&k, _) in st.by_start.range(start..end) {
            keys.push(k);
        }
    }
    for k in keys {
        if let Some(entry) = st.by_start.remove(&k) {
            VEH_DISARM_EPOCH.fetch_add(1, Ordering::AcqRel);
            for (p, old) in entry.pages {
                st.page_owner.remove(&p);
                let at = p * PAGE;
                if veh_query_prot(at).is_some_and(|q| q.0 == PAGE_NOACCESS) {
                    let mut was = 0u32;
                    let _ = unsafe { VirtualProtect(at as *const c_void, PAGE, old, &mut was) };
                }
            }
            STAT_VEH_ARMED.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

unsafe extern "system" fn on_gbuf_veh_fault(
    info: *mut windows_sys::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS,
) -> i32 {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
    };
    use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, VirtualProtect};

    let r = unsafe { &*(*info).ExceptionRecord };
    if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    let at = r.ExceptionInformation[1];
    let Some(mu) = GBUF_VEH.get() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    let t0 = std::time::Instant::now();
    const PAGE: usize = 4096;
    let page = at / PAGE;
    let entry_start = {
        let mut st = mu.lock().unwrap_or_else(|e| e.into_inner());
        let Some(&owner_start) = st.page_owner.get(&page) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let Some(entry) = st.by_start.remove(&owner_start) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        VEH_DISARM_EPOCH.fetch_add(1, Ordering::AcqRel);
        for &(p, _) in &entry.pages {
            st.page_owner.remove(&p);
        }
        // Hold `GBUF_VEH` across `VirtualProtect` so concurrent faults on another page
        // of the same buffer never observe `page_owner == None` before protection restores.
        for &(p, old) in &entry.pages {
            let p_at = p * PAGE;
            if veh_query_prot(p_at).is_some_and(|q| q.0 == PAGE_NOACCESS) {
                let mut was = 0u32;
                let _ = unsafe { VirtualProtect(p_at as *const c_void, PAGE, old, &mut was) };
            }
        }
        entry.start
    };
    STAT_VEH_ARMED.fetch_sub(1, Ordering::Relaxed);
    let _ = victory_core::larp_bus::promote_gbuf_to_readback(entry_start as u64);
    let _ = victory_core::larp_bus::promote_gbuf_to_readback(at as u64);
    let (from, to) = gbuf_veh_ours();
    let by_us = (from..to).contains(&(r.ExceptionAddress as usize));
    if by_us {
        let n = STAT_VEH_FAULTS_US.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 8 {
            tracing::warn!(
                hit = n,
                addr = format_args!("{at:#x}"),
                rip_rva = format_args!("{:#x}", (r.ExceptionAddress as usize).saturating_sub(from)),
                "[NIGHT:FED] gbuf VEH fault by our own code"
            );
        }
    } else {
        STAT_VEH_FAULTS_TITLE.fetch_add(1, Ordering::Relaxed);
    }
    STAT_VEH_NS.fetch_add(t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
    EXCEPTION_CONTINUE_EXECUTION
}

// ============================================================================
// Part B: `VICTORY_FED_WC_NO_BACK` & `VICTORY_FED_REBAR_SMALL` (<= 960 KiB)
// ============================================================================

/// Selective `gbuf_create_resource` non-readback WC no-back mode:
/// - `0`: off
/// - `1` (`VICTORY_FED_WC_NO_BACK=gbuf`): skip only non-readback `gbuf` with zero overlapping shadows
/// - `2` (`VICTORY_FED_WC_NO_BACK=gbuf_nowin`): skip non-readback `gbuf` with zero overlapping non-window `BUFFERS`
/// Automatically disabled (`0`) when any S2 flag (`VICTORY_LS_FINALS`, `VICTORY_LS_BUFOBJ`,
/// `VICTORY_LS_WCDEMAND`) is enabled.
pub(crate) fn wc_no_back_gbuf_mode() -> u8 {
    static MODE: OnceLock<u8> = OnceLock::new();
    if victory_core::larp_bus::check_s2_legacy_conflicts_once()
        || victory_core::larp_bus::check_copyback_legacy_conflicts_once()
    {
        return 0;
    }
    if !enabled() && !victory_core::larp_bus::bufobj_on() {
        return 0;
    }
    *MODE.get_or_init(|| match std::env::var("VICTORY_FED_WC_NO_BACK").ok().as_deref().map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("gbuf") => 1,
        Some(s) if s.eq_ignore_ascii_case("gbuf_nowin") => 2,
        _ => 0,
    })
}

/// Minimum buffer size in bytes for `VICTORY_FED_WC_NO_BACK=gbuf|gbuf_nowin`
/// (`VICTORY_FED_GBUF_MIN_KB`, default `16` KiB so tiny occlusion/LOD/exposure readback
/// buffers stay copied back while `>= 16 KiB` GPU-only compute buffers stay on the card).
pub(crate) fn wc_no_back_gbuf_min_bytes() -> u64 {
    static MIN_B: OnceLock<u64> = OnceLock::new();
    *MIN_B.get_or_init(|| {
        std::env::var("VICTORY_FED_GBUF_MIN_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(16)
            .saturating_mul(1024)
    })
}

/// Active cutoff in bytes for leaving write-combined GPU shader writes on the card when
/// `VICTORY_FED_HEAP` is enabled. Default OFF (`VICTORY_FED_WC_NO_BACK=1` to opt in) so
/// `-next`'s proven `VICTORY_WC_NO_BACK_MIN_KB=1024` stays intact and `16..1024 KiB`
/// auto-exposure / indirect-dispatch buffers are never left un-readback'd.
/// When `VICTORY_FED_WC_NO_BACK=gbuf`, returns `None` so selective `gbuf` mode is used instead.
pub(crate) fn wc_no_back_cutoff() -> Option<u64> {
    static CFG: OnceLock<Option<u64>> = OnceLock::new();
    if !enabled() {
        return None;
    }
    *CFG.get_or_init(|| {
        let on = std::env::var_os("VICTORY_FED_WC_NO_BACK").is_some_and(|v| v == "1");
        if !on {
            return None;
        }
        let min_kb = std::env::var("VICTORY_FED_WC_NO_BACK_MIN_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1024);
        Some(min_kb.saturating_mul(1024))
    })
}

#[inline]
pub(crate) fn note_wc_no_back_bytes(bytes: u64) {
    if (enabled() || wc_no_back_gbuf_mode() != 0) && bytes > 0 {
        STAT_WC_NO_BACK_BYTES.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Whether selective `<= 960 KiB` ReBAR / cached-L0 promotion is active
/// (`VICTORY_FED_REBAR_SMALL`, default OFF `0`; set `=1` to opt in).
pub(crate) fn rebar_small_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    enabled()
        && *ON.get_or_init(|| std::env::var_os("VICTORY_FED_REBAR_SMALL").is_some_and(|v| v == "1"))
}

pub(crate) fn rebar_max_bytes() -> u64 {
    static MAX_B: OnceLock<u64> = OnceLock::new();
    *MAX_B.get_or_init(|| {
        let kb = std::env::var("VICTORY_FED_REBAR_MAX_KB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(960)
            .clamp(4, 16_384);
        kb * 1024
    })
}

fn rebar_budget_bytes() -> u64 {
    static BUDGET: OnceLock<u64> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let mb = std::env::var("VICTORY_FED_REBAR_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(128)
            .clamp(16, 1024);
        mb << 20
    })
}

#[derive(Clone, Copy, Debug)]
struct CandidateStreak {
    last_frame: u64,
    streak: u32,
    queued: bool,
}

#[derive(Default)]
struct RebarCandidateTracker {
    streaks: HashMap<(u64, u64), CandidateStreak>,
    ready: Vec<(u64, u64)>,
}

static REBAR_CANDIDATES: Mutex<Option<RebarCandidateTracker>> = Mutex::new(None);
static REBAR_READY_PENDING: AtomicBool = AtomicBool::new(false);

/// Records a CPU refresh write to a standalone non-UAV title buffer outside `fed_heap` and
/// outside the `0xfb0c00000` physical page pool; queues `(start, len)` once written across
/// `>= 4` distinct frames.
pub(crate) fn note_cpu_write(start: u64, len: u64, gpu_written: bool, guarded_view: bool) {
    if !rebar_small_on()
        || gpu_written
        || guarded_view
        || len == 0
        || len > rebar_max_bytes()
        || start >= STATIC_VIEW_POOL_FLOOR
        || contains(start, len)
    {
        return;
    }
    let frame = crate::frame::current();
    let mut guard = REBAR_CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    let tracker = guard.get_or_insert_with(RebarCandidateTracker::default);
    if tracker.streaks.len() > 8192 && !tracker.streaks.contains_key(&(start, len)) {
        return;
    }
    let entry = tracker.streaks.entry((start, len)).or_insert(CandidateStreak {
        last_frame: frame,
        streak: 0,
        queued: false,
    });
    if entry.queued {
        return;
    }
    if entry.streak == 0 {
        entry.last_frame = frame;
        entry.streak = 1;
        return;
    }
    if frame == entry.last_frame {
        return;
    }
    if frame <= entry.last_frame.saturating_add(4) {
        entry.streak += 1;
    } else {
        entry.streak = 1;
    }
    entry.last_frame = frame;
    if entry.streak >= 4 {
        entry.queued = true;
        tracker.ready.push((start, len));
        REBAR_READY_PENDING.store(true, Ordering::Release);
    }
}

pub(crate) fn take_rebar_candidates() -> Vec<(u64, u64)> {
    if !REBAR_READY_PENDING.swap(false, Ordering::Acquire) {
        return Vec::new();
    }
    let mut guard = REBAR_CANDIDATES.lock().unwrap_or_else(|e| e.into_inner());
    let Some(tracker) = guard.as_mut() else {
        return Vec::new();
    };
    std::mem::take(&mut tracker.ready)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SmallBackingTier {
    GpuUploadBar1,
    NvapiBar1(crate::nvapi_vram::NvapiHeapPropsMode),
    CustomL0Wb,
}

impl SmallBackingTier {
    pub(crate) fn is_bar1_wc(self) -> bool {
        matches!(self, Self::GpuUploadBar1 | Self::NvapiBar1(_))
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::GpuUploadBar1 => "Tier1(GPU_UPLOAD_BAR1)",
            Self::NvapiBar1(_) => "Tier2(NVAPI_BAR1_VRAM)",
            Self::CustomL0Wb => "Tier3(CUSTOM_L0_WB)",
        }
    }
}

struct RebarSlab {
    heap: ID3D12Heap,
    tier: SmallBackingTier,
    capacity: u64,
    next_offset: u64,
}

struct RebarSlabPool {
    chosen_tier: Option<Option<SmallBackingTier>>,
    slabs: Vec<RebarSlab>,
    allocated_slab_bytes: u64,
}

// SAFETY: `ID3D12Heap` is free-threaded and `RebarSlabPool` is protected by `Mutex`.
unsafe impl Send for RebarSlabPool {}

static REBAR_POOL: Mutex<RebarSlabPool> = Mutex::new(RebarSlabPool {
    chosen_tier: None,
    slabs: Vec::new(),
    allocated_slab_bytes: 0,
});

fn custom_l0_wb_props() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_CUSTOM,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
        CreationNodeMask: 0,
        VisibleNodeMask: 0,
    }
}

fn gpu_upload_supported(device: &ID3D12Device) -> bool {
    let mut opts16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    // SAFETY: writes `opts16` of exact struct size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS16,
                (&raw mut opts16).cast(),
                std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS16>() as u32,
            )
            .is_ok()
    };
    ok && opts16.GPUUploadHeapSupported.as_bool()
}

fn probe_small_tier(device: &ID3D12Device) -> Option<SmallBackingTier> {
    if gpu_upload_supported(device) {
        return Some(SmallBackingTier::GpuUploadBar1);
    }
    if let Ok(nv) = crate::nvapi_vram::probe_device(device, REBAR_SLAB_BYTES) {
        return Some(SmallBackingTier::NvapiBar1(nv.props_mode));
    }
    // Probe 64 KiB `CUSTOM WRITE_BACK L0` heap + placed UAV buffer + `Map`.
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: K64,
        Properties: custom_l0_wb_props(),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: 64 KiB probe heap creation.
    if unsafe { device.CreateHeap(&desc, &mut heap) }.is_ok()
        && let Some(h) = heap
    {
        let bdesc = buffer_resource_desc(K64, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut buf: Option<ID3D12Resource> = None;
        // SAFETY: probe buffer placement + Map/Unmap check.
        if unsafe {
            device.CreatePlacedResource(&h, 0, &bdesc, D3D12_RESOURCE_STATE_COMMON, None, &mut buf)
        }
        .is_ok()
            && let Some(b) = buf
        {
            let mut ptr: *mut c_void = std::ptr::null_mut();
            let none = D3D12_RANGE { Begin: 0, End: 0 };
            if unsafe { b.Map(0, Some(&none), Some(&mut ptr)) }.is_ok() && !ptr.is_null() {
                unsafe {
                    b.Unmap(0, Some(&none));
                }
                return Some(SmallBackingTier::CustomL0Wb);
            }
        }
    }
    None
}

fn create_slab(device: &ID3D12Device, tier: SmallBackingTier, bytes: u64) -> Option<RebarSlab> {
    let heap = match tier {
        SmallBackingTier::GpuUploadBar1 => {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: bytes,
                Properties: D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                    ..Default::default()
                },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            };
            let mut h: Option<ID3D12Heap> = None;
            // SAFETY: GPU_UPLOAD heap creation.
            unsafe { device.CreateHeap(&desc, &mut h) }.ok()?;
            h?
        }
        SmallBackingTier::NvapiBar1(mode) => {
            crate::nvapi_vram::create_cpu_visible_heap(device, bytes, mode).ok()?
        }
        SmallBackingTier::CustomL0Wb => {
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: bytes,
                Properties: custom_l0_wb_props(),
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            };
            let mut h: Option<ID3D12Heap> = None;
            // SAFETY: CUSTOM WRITE_BACK L0 heap creation.
            unsafe { device.CreateHeap(&desc, &mut h) }.ok()?;
            h?
        }
    };
    Some(RebarSlab {
        heap,
        tier,
        capacity: bytes,
        next_offset: 0,
    })
}

/// Sub-allocates a persistently mapped `64 KiB`-aligned buffer (`<= 960 KiB`) from `32 MiB`
/// BAR1 VRAM (`GPU_UPLOAD` / `NVAPI`) or `CUSTOM WRITE_BACK L0` slabs.
pub(crate) fn alloc_rebar_small(
    device: &ID3D12Device,
    size: u64,
) -> Option<(ID3D12Resource, *mut u8, u64, SmallBackingTier)> {
    if !rebar_small_on() {
        return None;
    }
    let aligned = size.max(1).next_multiple_of(K64);
    if aligned > REBAR_SLAB_BYTES {
        return None;
    }
    let mut pool = REBAR_POOL.lock().unwrap_or_else(|e| e.into_inner());
    let tier = match pool.chosen_tier {
        Some(t) => t?,
        None => {
            let detected = probe_small_tier(device);
            pool.chosen_tier = Some(detected);
            if let Some(t) = detected {
                tracing::info!(
                    tier = t.label(),
                    max_kb = rebar_max_bytes() >> 10,
                    budget_mb = rebar_budget_bytes() >> 20,
                    "VICTORY_FED_REBAR_SMALL selected backing tier"
                );
            }
            detected?
        }
    };

    let slab_idx = match pool
        .slabs
        .iter()
        .position(|s| s.next_offset + aligned <= s.capacity)
    {
        Some(idx) => idx,
        None => {
            if pool.allocated_slab_bytes + REBAR_SLAB_BYTES > rebar_budget_bytes() {
                return None;
            }
            let slab = match create_slab(device, tier, REBAR_SLAB_BYTES) {
                Some(s) => s,
                None if tier != SmallBackingTier::CustomL0Wb => {
                    create_slab(device, SmallBackingTier::CustomL0Wb, REBAR_SLAB_BYTES)?
                }
                None => return None,
            };
            pool.allocated_slab_bytes += REBAR_SLAB_BYTES;
            pool.slabs.push(slab);
            pool.slabs.len() - 1
        }
    };

    let slab = &mut pool.slabs[slab_idx];
    let offset = slab.next_offset;
    let bdesc = buffer_resource_desc(aligned, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let mut buf: Option<ID3D12Resource> = None;
    // SAFETY: placed at 64 KiB-aligned `offset` inside `slab.heap`.
    unsafe {
        device
            .CreatePlacedResource(
                &slab.heap,
                offset,
                &bdesc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buf,
            )
            .ok()?;
    }
    let buf = buf?;
    let mut ptr: *mut c_void = std::ptr::null_mut();
    let no_read = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: persistent CPU mapping of sub-allocated buffer.
    if unsafe { buf.Map(0, Some(&no_read), Some(&mut ptr)) }.is_err() || ptr.is_null() {
        return None;
    }
    // SAFETY: live D3D12 buffer.
    let gpu = unsafe { buf.GetGPUVirtualAddress() };
    let used_tier = slab.tier;
    slab.next_offset += aligned;

    STAT_REBAR_BUFS.fetch_add(1, Ordering::Relaxed);
    STAT_REBAR_BYTES.fetch_add(aligned, Ordering::Relaxed);
    Some((buf, ptr.cast::<u8>(), gpu, used_tier))
}

/// Allocates a persistently mapped CPU-cached (`D3D12_CPU_PAGE_PROPERTY_WRITE_BACK`, `L0`)
/// buffer for descriptor stride/remap tables where the CPU also reads back entries (`get()`),
/// avoiding uncached PCIe/WC reads while keeping zero-copy GPU shader reads.
pub(crate) fn alloc_cached_l0(
    device: &ID3D12Device,
    bytes: u64,
) -> Option<(ID3D12Resource, *mut u8)> {
    if !rebar_small_on() || bytes == 0 {
        return None;
    }
    let props = custom_l0_wb_props();
    let desc = buffer_resource_desc(bytes.next_multiple_of(256), D3D12_RESOURCE_FLAG_NONE);
    let mut buf: Option<ID3D12Resource> = None;
    // SAFETY: committed `CUSTOM WRITE_BACK L0` buffer creation + persistent `Map`.
    unsafe {
        device
            .CreateCommittedResource(
                &props,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buf,
            )
            .ok()?;
    }
    let buf = buf?;
    let mut ptr: *mut c_void = std::ptr::null_mut();
    // Empty `pReadRange` is omitted (`None`) because CPU both reads and writes `WRITE_BACK` L0.
    // SAFETY: live CPU-visible committed buffer.
    if unsafe { buf.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
        return None;
    }
    Some((buf, ptr.cast::<u8>()))
}

// ============================================================================
// Dynamic NVML PCIe Throughput Reader + 1 Hz `[NIGHT:FED]` Telemetry
// ============================================================================

struct NvmlPcie {
    device: *mut c_void,
    get_throughput: unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32,
}

// SAFETY: NVML device handle and function pointer are thread-safe read-only after init.
unsafe impl Send for NvmlPcie {}
// SAFETY: As above.
unsafe impl Sync for NvmlPcie {}

fn nvml_pcie_mb_s() -> (f64, f64) {
    static NVML: OnceLock<Option<NvmlPcie>> = OnceLock::new();
    let Some(nvml) = NVML.get_or_init(|| {
        let name: Vec<u16> = "nvml.dll\0".encode_utf16().collect();
        // SAFETY: loads `nvml.dll` from `System32` only; never unloaded during process lifetime.
        unsafe {
            let module = LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            type InitFn = unsafe extern "C" fn() -> i32;
            type GetDevFn = unsafe extern "C" fn(u32, *mut *mut c_void) -> i32;
            type GetPcieFn = unsafe extern "C" fn(*mut c_void, u32, *mut u32) -> i32;

            let init_proc = GetProcAddress(module, c"nvmlInit_v2".as_ptr().cast())?;
            let dev_proc = GetProcAddress(module, c"nvmlDeviceGetHandleByIndex_v2".as_ptr().cast())?;
            let pcie_proc = GetProcAddress(module, c"nvmlDeviceGetPcieThroughput".as_ptr().cast())?;

            let init: InitFn = std::mem::transmute(init_proc);
            let get_dev: GetDevFn = std::mem::transmute(dev_proc);
            let get_throughput: GetPcieFn = std::mem::transmute(pcie_proc);

            if init() != 0 {
                return None;
            }
            let mut dev: *mut c_void = std::ptr::null_mut();
            if get_dev(0, &mut dev) != 0 || dev.is_null() {
                return None;
            }
            Some(NvmlPcie {
                device: dev,
                get_throughput,
            })
        }
    }) else {
        return (-1.0, -1.0);
    };

    const NVML_PCIE_UTIL_TX_BYTES: u32 = 0;
    const NVML_PCIE_UTIL_RX_BYTES: u32 = 1;
    let mut tx_kb = 0u32;
    let mut rx_kb = 0u32;
    // SAFETY: `nvml.device` was returned by `nvmlDeviceGetHandleByIndex_v2(0, ...)`.
    unsafe {
        let tx_ok = (nvml.get_throughput)(nvml.device, NVML_PCIE_UTIL_TX_BYTES, &mut tx_kb) == 0;
        let rx_ok = (nvml.get_throughput)(nvml.device, NVML_PCIE_UTIL_RX_BYTES, &mut rx_kb) == 0;
        (
            if rx_ok { f64::from(rx_kb) / 1024.0 } else { -1.0 },
            if tx_ok { f64::from(tx_kb) / 1024.0 } else { -1.0 },
        )
    }
}

/// Emits the 1 Hz `[NIGHT:FED]` telemetry line when `VICTORY_FED_HEAP` is enabled, returning
/// the formatted payload for `diag_log::raw_line("FED", ...)`.
pub(crate) fn log_1s(
    frames: f64,
    fps: f64,
    cpu_prep_ms: f64,
    gpu_wait_ms: f64,
    copy_back_ms: f64,
) -> Option<String> {
    if (!enabled() && wc_no_back_gbuf_mode() == 0) || frames <= 0.0 {
        return None;
    }
    let batches = STAT_COPY_BATCHES.swap(0, Ordering::Relaxed);
    let spans = STAT_COPY_SPANS.swap(0, Ordering::Relaxed);
    let copy_bytes = STAT_COPY_BYTES.swap(0, Ordering::Relaxed);
    let ring_peak = STAT_RING_PEAK_BYTES.swap(0, Ordering::Relaxed);
    let ring_waits = STAT_RING_WAITS.load(Ordering::Relaxed);
    let wc_no_back_b = STAT_WC_NO_BACK_BYTES.swap(0, Ordering::Relaxed);
    let rebar_bufs = STAT_REBAR_BUFS.load(Ordering::Relaxed);
    let rebar_bytes = STAT_REBAR_BYTES.load(Ordering::Relaxed);
    let uav_submits = STAT_UAV_SUBMITS.swap(0, Ordering::Relaxed);
    let bypass_ref = STAT_OLD_BYPASS_REFRESHES.swap(0, Ordering::Relaxed);
    let bypass_uav = STAT_OLD_BYPASS_UAVS.swap(0, Ordering::Relaxed);
    let sync_h_ms = STAT_SYNC_HARVEST_NS.swap(0, Ordering::Relaxed) as f64 / 1_000_000.0 / frames;
    let sync_m_ms = STAT_SYNC_MEMCPY_NS.swap(0, Ordering::Relaxed) as f64 / 1_000_000.0 / frames;
    let sync_k_ms = STAT_SYNC_KICK_NS.swap(0, Ordering::Relaxed) as f64 / 1_000_000.0 / frames;
    let sync_w_ms = STAT_SYNC_WAIT_NS.swap(0, Ordering::Relaxed) as f64 / 1_000_000.0 / frames;
    let sync_send_ms = STAT_SYNC_SENDING_NS.swap(0, Ordering::Relaxed) as f64 / 1_000_000.0 / frames;
    let cb_h: [u64; 7] = std::array::from_fn(|i| STAT_CB_HIST[i].swap(0, Ordering::Relaxed));

    let core = victory_core::fed_heap::stats_snapshot();
    let d_marks = core.marks.saturating_sub(PREV_CORE_MARKS.swap(core.marks, Ordering::Relaxed));
    let d_harvests = core
        .cursor_harvests
        .saturating_sub(PREV_CORE_HARVESTS.swap(core.cursor_harvests, Ordering::Relaxed));
    let d_mat_pages = core
        .mat_watch_pages
        .saturating_sub(PREV_CORE_MAT_PAGES.swap(core.mat_watch_pages, Ordering::Relaxed));
    let d_ann = core
        .verify_announced_pages
        .saturating_sub(PREV_CORE_ANNOUNCED.swap(core.verify_announced_pages, Ordering::Relaxed));
    let d_miss = core
        .verify_missed_pages
        .saturating_sub(PREV_CORE_MISSED.swap(core.verify_missed_pages, Ordering::Relaxed));

    let (pcie_rx_mb_s, pcie_tx_mb_s) = nvml_pcie_mb_s();
    crate::panel_stats::set_pcie_mb_s(pcie_rx_mb_s, pcie_tx_mb_s);
    crate::panel_stats::set_fed_heap_mb_f(copy_bytes as f64 / 1e6 / frames);
    let active_mode = mode();
    let mode_str = match active_mode {
        FedHeapMode::Off => "off",
        FedHeapMode::On => "on",
        FedHeapMode::Verify => "verify",
        FedHeapMode::Watch => "watch",
        FedHeapMode::Live => "live",
    };

    let coverage_pct = match active_mode {
        FedHeapMode::Verify => {
            let total_dirty = d_ann.saturating_add(d_mat_pages).saturating_add(d_miss);
            if total_dirty == 0 {
                100.0
            } else {
                100.0 * (d_ann.saturating_add(d_mat_pages) as f64) / (total_dirty as f64)
            }
        }
        FedHeapMode::Live | FedHeapMode::On => 100.0,
        _ => 0.0,
    };

    let top_miss = victory_core::fed_heap::drain_verify_miss_top(8);
    let miss_mb_str = if top_miss.is_empty() {
        String::from("none")
    } else {
        top_miss
            .iter()
            .map(|(mb, cnt)| format!("{mb}M:{cnt}"))
            .collect::<Vec<_>>()
            .join(",")
    };

    let g20_suffix = if victory_core::larp_bus::heap_events_on() {
        let kb = victory_core::larp_bus::take_g20_kind_bytes();
        let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
        format!(
            " g20_mb=[k0:{:.1},k1:{:.1},k2:{:.1},k3:{:.1},k4:{:.1},k5:{:.1},k6:{:.1},k7:{:.1}]",
            mb(kb[0]), mb(kb[1]), mb(kb[2]), mb(kb[3]),
            mb(kb[4]), mb(kb[5]), mb(kb[6]), mb(kb[7]),
        )
    } else {
        String::new()
    };
    let gbuf_suffix = if victory_core::larp_bus::bufobj_on() {
        let gs = victory_core::larp_bus::take_gbuf_stats();
        let v_armed = STAT_VEH_ARMED.load(Ordering::Relaxed);
        let v_title_f = STAT_VEH_FAULTS_TITLE.swap(0, Ordering::Relaxed);
        let v_us_f = STAT_VEH_FAULTS_US.swap(0, Ordering::Relaxed);
        let v_ms = STAT_VEH_NS.swap(0, Ordering::Relaxed) as f64 / 1_000_000.0;
        format!(
            " gbuf=[gpu:{},rb:{},skip:{},k_rb:{},k_ovl:{},k_unk:{}] veh=[armed:{},title_f:{},us_f:{},ms:{:.2}]",
            gs[0], gs[1], gs[2], gs[3], gs[4], gs[5], v_armed, v_title_f, v_us_f, v_ms,
        )
    } else {
        String::new()
    };
    let ps_mb = STAT_PRODUCER_STAGED_BYTES.swap(0, Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    let ps_spans = STAT_PSTAGE_SPANS.swap(0, Ordering::Relaxed);
    let ps_fb_mb = STAT_PSTAGE_FALLBACK_BYTES.swap(0, Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    let band_excl_mb = STAT_BAND_EXCLUDED_BYTES.swap(0, Ordering::Relaxed) as f64 / (1024.0 * 1024.0);
    let pstage_suffix = format!(
        " pstage_mb={ps_mb:.1} pstage_spans={ps_spans} pstage_fb_mb={ps_fb_mb:.1} band_excl_mb={band_excl_mb:.1}"
    );

    let body = format!(
        "mode={mode_str} active={} coverage_pct={coverage_pct:.2}% fps={fps:.1} prep_ms={cpu_prep_ms:.2} gpu_ms={gpu_wait_ms:.2} copy_back_ms={copy_back_ms:.2} \
         sync_ms=[h:{sync_h_ms:.2},m:{sync_m_ms:.2},k:{sync_k_ms:.2},w:{sync_w_ms:.2},send:{sync_send_ms:.2}] \
         copy_q_batches={batches} ({:.1}/f) copy_q_spans={spans} ({:.1}/f) copy_q_mb={:.2} ({:.2}MB/f) \
         ring_peak_mb={:.2} ring_waits={ring_waits} hooks_marks={d_marks} cursor_harvests={d_harvests} \
         subslice_pages={d_mat_pages} unannounced_s={d_miss} verify_unannounced={} last_miss_off={:#x} miss_mb=[{miss_mb_str}] \
         uav_submits={uav_submits} old_bypass_ref={bypass_ref} old_bypass_uav={bypass_uav} \
         cb_hist=[<=16K:{},16-64K:{},64-256K:{},256-1024K:{},>1M:{},wc:{},nonwc:{}] \
         rebar_small_bufs={rebar_bufs} rebar_small_mb={:.2} wc_no_back_mb={:.2} cbv_align={} \
         pcie_rx_mb_s={pcie_rx_mb_s:.1} pcie_tx_mb_s={pcie_tx_mb_s:.1}{g20_suffix}{gbuf_suffix}{pstage_suffix}",
        u8::from(active()),
        batches as f64 / frames,
        spans as f64 / frames,
        copy_bytes as f64 / (1024.0 * 1024.0),
        copy_bytes as f64 / (1024.0 * 1024.0) / frames,
        ring_peak as f64 / (1024.0 * 1024.0),
        core.verify_missed_pages,
        core.last_missed_offset,
        cb_h[0],
        cb_h[1],
        cb_h[2],
        cb_h[3],
        cb_h[4],
        cb_h[5],
        cb_h[6],
        rebar_bytes as f64 / (1024.0 * 1024.0),
        wc_no_back_b as f64 / (1024.0 * 1024.0),
        cbv_align_level(),
    );
    tracing::info!("[NIGHT:FED] {body}");
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that read or override process-global `MODE_OVERRIDE` / `BAND_EXCLUSION_OVERRIDE`.
    static TEST_OVERRIDE_LOCK: Mutex<()> = Mutex::new(());

    struct OverrideResetGuard;
    impl Drop for OverrideResetGuard {
        fn drop(&mut self) {
            victory_core::fed_heap::set_band_exclusion_override_for_test(None);
            victory_core::fed_heap::set_mode_override_for_test(None);
        }
    }

    #[test]
    fn default_off_and_cbv_align_parsing() {
        let _lock = TEST_OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if std::env::var_os("VICTORY_FED_HEAP").is_none() {
            assert!(!enabled());
            assert!(!active());
            assert!(!contains(0x2000_0000, 256));
        }
        assert_eq!(parse_cbv_align_env(None, false), 1);
        assert_eq!(parse_cbv_align_env(Some(""), false), 1);
        assert_eq!(parse_cbv_align_env(Some("0"), false), 0);
        assert_eq!(parse_cbv_align_env(Some("1"), false), 1);
        assert_eq!(parse_cbv_align_env(Some("2"), false), 1);
        assert_eq!(parse_cbv_align_env(Some("2"), true), 2);
    }

    #[test]
    fn ring_allocator_wraps_reclaims_and_detects_backpressure() {
        let mut ring = RingRing::new(4096);
        assert_eq!(ring.max_chunk(), 2048);

        // Two 1536B allocations -> first at 0..1536, second at 1536..3072.
        assert_eq!(ring.try_alloc(1500), Ok(0));
        assert_eq!(ring.try_alloc(1500), Ok(1536));
        ring.commit_batch(1);

        // Third 1536B wraps past 4096 -> tries 0..1536, conflicts with fence 1!
        assert_eq!(ring.try_alloc(1500), Err(Some(1)));

        // Reclaiming fence 1 frees 0..3072 and resets write_pos to 0.
        ring.reclaim(1);
        assert_eq!(ring.used_bytes(), 0);
        assert_eq!(ring.try_alloc(2048), Ok(0));
        assert_eq!(ring.try_alloc(2048), Ok(2048));
        // Full within the same uncommitted batch -> `Err(None)` signals immediate flush.
        assert_eq!(ring.try_alloc(256), Err(None));
        ring.commit_batch(2);
        assert_eq!(ring.try_alloc(256), Err(Some(2)));
        ring.reclaim(2);
        assert_eq!(ring.try_alloc(256), Ok(0));
    }

    #[test]
    fn watch_64b_diff_coalesces_nearby_cache_lines_and_skips_clean() {
        let mut mirror = vec![0x11u8; 4096];
        let mut src = mirror.clone();
        let mut runs = Vec::new();

        // Identical page -> zero runs.
        diff_and_update_64b(&src, &mut mirror, &mut runs);
        assert!(runs.is_empty());

        // Dirty line 1 (`64..128`) and line 4 (`256..320`) have a 128B gap (`<= 256B`) -> coalesced to `64..320`.
        // Dirty line 20 (`1280..1344`) is > 256B away -> separate run.
        src[70] = 0xAA;
        src[260] = 0xBB;
        src[1300] = 0xCC;
        diff_and_update_64b(&src, &mut mirror, &mut runs);
        assert_eq!(runs, vec![(64, 256), (1280, 64)]);
        assert_eq!(mirror, src);

        // Repeat without further writes -> zero runs.
        runs.clear();
        diff_and_update_64b(&src, &mut mirror, &mut runs);
        assert!(runs.is_empty());
    }

    #[test]
    fn d3d12_default_fed_heap_copy_queue_and_direct_fence_roundtrip() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let heap_bytes = 2 << 20; // 2 MiB DEFAULT buffer
        let ring_bytes = 4 << 20; // 4 MiB UPLOAD ring
        let guest_ram = vec![0u8; heap_bytes];
        let guest_base = guest_ram.as_ptr() as usize;

        let fed = make_fed_heap_on_device(&host.device, guest_base, heap_bytes, ring_bytes)
            .expect("make_fed_heap_on_device");

        // Isolated DIRECT queue + readback buffer to verify GPU visibility of COPY queue uploads.
        // SAFETY: isolated test queue, command list, fence, event, and 4 KiB READBACK buffer.
        unsafe {
            let direct_q: ID3D12CommandQueue = host
                .device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .expect("CreateCommandQueue(DIRECT)");
            let alloc: ID3D12CommandAllocator = host
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .expect("CreateCommandAllocator(DIRECT)");
            let list: ID3D12GraphicsCommandList = host
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .expect("CreateCommandList(DIRECT)");
            list.Close().expect("initial Close");
            let fence: ID3D12Fence = host
                .device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .expect("CreateFence(DIRECT)");
            let ev = CreateEventW(None, false, false, None).expect("CreateEventW");

            let rb_props = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let rb_desc = buffer_resource_desc(4096, D3D12_RESOURCE_FLAG_NONE);
            let mut readback: Option<ID3D12Resource> = None;
            host.device
                .CreateCommittedResource(
                    &rb_props,
                    D3D12_HEAP_FLAG_NONE,
                    &rb_desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut readback,
                )
                .expect("CreateCommittedResource(READBACK)");
            let readback = readback.unwrap();

            // Write two distinct 1 KiB blocks in guest RAM and upload via `COPY` queue -> `DIRECT` Wait.
            let guest_mut = guest_base as *mut u8;
            for i in 0..1024usize {
                *guest_mut.add(0x1000 + i) = (i as u8).wrapping_mul(3).wrapping_add(7);
                *guest_mut.add(0x1800 + i) = (i as u8).wrapping_mul(5).wrapping_add(11);
            }
            let spans = [
                FedSpan {
                    offset: 0x1000,
                    len: 1024,
                },
                FedSpan {
                    offset: 0x1800,
                    len: 1024,
                },
            ];
            {
                let mut st = fed.state.lock().unwrap();
                fed.upload_spans_and_wait(&host.device, &mut st, guest_base, &spans, Some(&direct_q))
                    .expect("upload_spans_and_wait #1");
            }

            // On DIRECT queue (which just queued `Wait(&fed.copy_fence, 1)`), copy `[0x1000..0x2000)` to `readback`.
            alloc.Reset().unwrap();
            list.Reset(&alloc, None).unwrap();
            list.CopyBufferRegion(&readback, 0, &fed.buffer, 0x1000, 4096);
            list.Close().unwrap();
            crate::host::before_send(&direct_q);
            let cmd: ID3D12CommandList = list.cast().unwrap();
            direct_q.ExecuteCommandLists(&[Some(cmd)]);
            direct_q.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, ev).unwrap();
            assert_eq!(WaitForSingleObject(ev, 10_000).0, 0);

            let mut rb_ptr: *mut c_void = std::ptr::null_mut();
            let full = D3D12_RANGE { Begin: 0, End: 4096 };
            readback.Map(0, Some(&full), Some(&mut rb_ptr)).unwrap();
            let got = std::slice::from_raw_parts(rb_ptr.cast::<u8>(), 4096);
            for i in 0..1024usize {
                assert_eq!(got[i], (i as u8).wrapping_mul(3).wrapping_add(7));
                assert_eq!(got[0x400 + i], 0);
                assert_eq!(got[0x800 + i], (i as u8).wrapping_mul(5).wrapping_add(11));
            }
            let no_write = D3D12_RANGE { Begin: 0, End: 0 };
            readback.Unmap(0, Some(&no_write));

            // Second round after `DEFAULT` buffer decayed back to `COMMON` after `DIRECT` execution!
            for i in 0..1024usize {
                *guest_mut.add(0x1400 + i) = 0x5A;
            }
            let spans2 = [FedSpan {
                offset: 0x1400,
                len: 1024,
            }];
            {
                let mut st = fed.state.lock().unwrap();
                st.pending_uav_fences[0] = Some((fence.clone(), 1));
                fed.upload_spans_and_wait(&host.device, &mut st, guest_base, &spans2, Some(&direct_q))
                    .expect("upload_spans_and_wait #2");
            }
            alloc.Reset().unwrap();
            list.Reset(&alloc, None).unwrap();
            list.CopyBufferRegion(&readback, 0, &fed.buffer, 0x1000, 4096);
            list.Close().unwrap();
            crate::host::before_send(&direct_q);
            let cmd2: ID3D12CommandList = list.cast().unwrap();
            direct_q.ExecuteCommandLists(&[Some(cmd2)]);
            direct_q.Signal(&fence, 2).unwrap();
            fence.SetEventOnCompletion(2, ev).unwrap();
            assert_eq!(WaitForSingleObject(ev, 10_000).0, 0);

            readback.Map(0, Some(&full), Some(&mut rb_ptr)).unwrap();
            let got2 = std::slice::from_raw_parts(rb_ptr.cast::<u8>(), 4096);
            assert_eq!(got2[0], 7);
            assert!(got2[0x400..0x800].iter().all(|&b| b == 0x5A));
            assert_eq!(got2[0x800], 11);
            readback.Unmap(0, Some(&no_write));

            let _ = CloseHandle(ev);
        }
    }

    struct MockStageState {
        ring: RingRing,
        pre_staged: Vec<(usize, usize, usize)>,
    }

    impl ProducerRingHost for MockStageState {
        fn ring_and_prestaged(&mut self) -> (&mut RingRing, &mut Vec<(usize, usize, usize)>) {
            (&mut self.ring, &mut self.pre_staged)
        }
    }

    #[test]
    fn producer_stage_band_exclusion_splits_partial_hits_without_dropping_small_tails() {
        use victory_core::fed_heap::{
            BandExclusionTable, FED_HEAP_PREFIX_BYTES, FED_HEAP_TOTAL_BYTES, FedHeapMode,
            FedHeapTracker, set_band_exclusion_override_for_test, set_mode_override_for_test,
        };
        let _lock = TEST_OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _reset = OverrideResetGuard;
        set_mode_override_for_test(Some(FedHeapMode::Live));
        set_band_exclusion_override_for_test(Some(true));

        let mut guest = vec![0u8; 0x10000];
        for (i, b) in guest.iter_mut().enumerate() {
            *b = (i.wrapping_mul(13).wrapping_add(5) & 0xFF) as u8;
        }
        let mut ring_buf = vec![0u8; 1 << 20];
        let heap_start = guest.as_ptr() as usize;
        let dma_end = heap_start + guest.len();

        let tracker = FedHeapTracker::new();
        tracker.register_region(heap_start.wrapping_sub(FED_HEAP_PREFIX_BYTES), FED_HEAP_TOTAL_BYTES);
        let mut init_spans = Vec::new();
        let _ = tracker.drain_dirty_spans_no_harvest(0, &mut init_spans);

        let bands = BandExclusionTable::new();
        bands.register(&[(heap_start + 0x8000, heap_start + 0xA000)]);

        let st_mu = Mutex::new(MockStageState {
            ring: RingRing::new(ring_buf.len()),
            pre_staged: Vec::new(),
        });
        let hold = AtomicUsize::new(0);
        let in_flight = AtomicUsize::new(0);

        // Case 1: `[0x0000, 0xA800)` with band `[0x8000, 0xA000)` and `min_bytes = 4096`:
        // - `[0x0000, 0x8000)` (`32 KiB >= 4 KiB`) -> producer-staged in `pre_staged`
        // - `[0x8000, 0xA000)` (`8 KiB`) -> excluded (neither `pre_staged` nor `DIRTY_WORDS`)
        // - `[0xA000, 0xA800)` (`2 KiB < 4 KiB`) -> marked in `DIRTY_WORDS`, never dropped or doubled!
        let excluded = stage_or_mark_range_core(
            &st_mu,
            ring_buf.as_mut_ptr(),
            heap_start,
            dma_end,
            heap_start,
            0xA800,
            &bands,
            4096,
            true,
            &hold,
            &in_flight,
            false,
            || 0,
            |lo, len| tracker.mark_range(lo, len),
        );
        assert_eq!(excluded, 0x2000);
        {
            let st = st_mu.lock().unwrap();
            assert_eq!(st.pre_staged.len(), 1);
            let (dst_off, ring_off, len) = st.pre_staged[0];
            assert_eq!((dst_off, len), (0x0000, 0x8000));
            assert_eq!(&ring_buf[ring_off..ring_off + len], &guest[0x0000..0x8000]);
        }
        let mut dirty = Vec::new();
        let _ = tracker.drain_dirty_spans_no_harvest(0, &mut dirty);
        assert_eq!(
            dirty,
            vec![FedSpan {
                offset: 0xA000,
                len: 0x0800
            }]
        );

        // Case 2: `[0x0000, 0xB000)` with `min_bytes = 4096` -> BOTH `[0x0000, 0x8000)` and
        // `[0xA000, 0xB000)` (`4 KiB >= 4 KiB`) are producer-staged; band `[0x8000, 0xA000)` excluded;
        // `DIRTY_WORDS` remains completely empty!
        st_mu.lock().unwrap().pre_staged.clear();
        let excluded2 = stage_or_mark_range_core(
            &st_mu,
            ring_buf.as_mut_ptr(),
            heap_start,
            dma_end,
            heap_start,
            0xB000,
            &bands,
            4096,
            true,
            &hold,
            &in_flight,
            false,
            || 0,
            |lo, len| tracker.mark_range(lo, len),
        );
        assert_eq!(excluded2, 0x2000);
        {
            let st = st_mu.lock().unwrap();
            assert_eq!(st.pre_staged.len(), 2);
            assert_eq!((st.pre_staged[0].0, st.pre_staged[0].2), (0x0000, 0x8000));
            assert_eq!((st.pre_staged[1].0, st.pre_staged[1].2), (0xA000, 0x1000));
            let r1 = st.pre_staged[1].1;
            assert_eq!(&ring_buf[r1..r1 + 0x1000], &guest[0xA000..0xB000]);
        }
        let _ = tracker.drain_dirty_spans_no_harvest(0, &mut dirty);
        assert!(dirty.is_empty());

        set_band_exclusion_override_for_test(None);
        set_mode_override_for_test(None);
    }

    #[test]
    fn producer_stage_drain_hold_prevents_toctou_and_preserves_order() {
        use std::sync::Arc;
        use victory_core::fed_heap::{
            BandExclusionTable, FED_HEAP_PREFIX_BYTES, FED_HEAP_TOTAL_BYTES, FedHeapMode,
            FedHeapTracker, set_band_exclusion_override_for_test, set_mode_override_for_test,
        };
        let _lock = TEST_OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _reset = OverrideResetGuard;
        set_mode_override_for_test(Some(FedHeapMode::Live));
        set_band_exclusion_override_for_test(Some(false));

        const NUM_THREADS: usize = 4;
        const ITERS_PER_THREAD: usize = 200;
        const SLOT_LEN: usize = 4096;
        const HEAP_BYTES: usize = NUM_THREADS * SLOT_LEN * 2; // 32 KiB guest buffer
        const RING_BYTES: usize = 256 << 10; // 256 KiB upload ring (forces frequent wraps & reclaims!)

        // Leak-free backing arrays accessed via raw addresses while threads are scoped.
        let guest = vec![0u8; HEAP_BYTES];
        let mut ring_buf = vec![0u8; RING_BYTES];
        let guest_base = guest.as_ptr() as usize;
        let ring_ptr_addr = ring_buf.as_mut_ptr() as usize;

        let tracker = Arc::new(FedHeapTracker::new());
        tracker.register_region(
            guest_base.wrapping_sub(FED_HEAP_PREFIX_BYTES),
            FED_HEAP_TOTAL_BYTES,
        );
        let mut init_spans = Vec::new();
        let _ = tracker.drain_dirty_spans_no_harvest(0, &mut init_spans);

        let st_mu = Arc::new(Mutex::new(MockStageState {
            ring: RingRing::new(RING_BYTES),
            pre_staged: Vec::with_capacity(64),
        }));
        let hold = Arc::new(AtomicUsize::new(0));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let completed_fence = Arc::new(AtomicU64::new(0));
        let done_producers = Arc::new(AtomicUsize::new(0));

        // Simulated GPU DEFAULT heap mirror verifying zero lost writes and chronological order.
        let mut gpu_mirror = vec![0u8; HEAP_BYTES];
        let mut next_fence = 0u64;

        let drain_step = |gpu_mirror: &mut [u8], next_fence: &mut u64| {
            let (_hold_guard, mut st) = acquire_drain_locked(&hold, &in_flight, &st_mu);
            assert_eq!(in_flight.load(Ordering::Acquire), 0);

            // Invariant 1: ZERO orphan `ring.staged` allocations! Every byte reserved in `ring.staged`
            // MUST be accounted for by `st.pre_staged` (with exact aligned sum match).
            let staged_bytes: usize = st.ring.staged.iter().map(|&(s, e)| e - s).sum();
            let prestaged_aligned: usize = st
                .pre_staged
                .iter()
                .map(|&(_, _, len)| len.max(1).next_multiple_of(RING_ALIGN))
                .sum();
            assert_eq!(
                staged_bytes, prestaged_aligned,
                "TOCTOU violation: ring.staged ({staged_bytes}) != pre_staged ({prestaged_aligned})"
            );

            // Apply `pre_staged` FIRST in FIFO order (matching `upload_spans_and_wait`).
            let ring_slice = unsafe { std::slice::from_raw_parts(ring_ptr_addr as *const u8, RING_BYTES) };
            for &(dst_off, ring_off, len) in &st.pre_staged {
                gpu_mirror[dst_off..dst_off + len]
                    .copy_from_slice(&ring_slice[ring_off..ring_off + len]);
            }
            if !st.pre_staged.is_empty() {
                *next_fence += 1;
                st.ring.commit_batch(*next_fence);
                st.pre_staged.clear();
                completed_fence.store(*next_fence, Ordering::Release);
            }

            // Apply `DIRTY_WORDS` SECOND (live guest bytes strictly newer than `pre_staged`).
            let mut spans = Vec::new();
            let _ = tracker.drain_dirty_spans_no_harvest(0, &mut spans);
            let guest_slice = unsafe { std::slice::from_raw_parts(guest_base as *const u8, HEAP_BYTES) };
            for sp in &spans {
                let off = sp.offset as usize;
                let end = (off + sp.len as usize).min(HEAP_BYTES);
                if off < end {
                    gpu_mirror[off..end].copy_from_slice(&guest_slice[off..end]);
                }
            }
        };

        std::thread::scope(|s| {
            for tid in 0..NUM_THREADS {
                let tracker = Arc::clone(&tracker);
                let st_mu = Arc::clone(&st_mu);
                let hold = Arc::clone(&hold);
                let in_flight = Arc::clone(&in_flight);
                let completed_fence = Arc::clone(&completed_fence);
                let done_producers = Arc::clone(&done_producers);
                s.spawn(move || {
                    let bands = BandExclusionTable::new();
                    let slot_off = tid * SLOT_LEN;
                    for iter in 1..=ITERS_PER_THREAD {
                        let tag = ((tid as u8) << 4) | ((iter & 0x0F) as u8) | 0x80;
                        // SAFETY: each thread exclusively owns `[slot_off, slot_off + SLOT_LEN)`
                        // during its write + stage; final value is verified after join + drain.
                        unsafe {
                            let dst = (guest_base + slot_off) as *mut u8;
                            std::ptr::write_bytes(dst, tag, SLOT_LEN);
                        }
                        let _ = stage_or_mark_range_core(
                            &st_mu,
                            ring_ptr_addr as *mut u8,
                            guest_base,
                            guest_base + HEAP_BYTES,
                            guest_base + slot_off,
                            SLOT_LEN,
                            &bands,
                            4096,
                            true,
                            &hold,
                            &in_flight,
                            false,
                            || completed_fence.load(Ordering::Acquire),
                            |lo, len| tracker.mark_range(lo, len),
                        );
                    }
                    done_producers.fetch_add(1, Ordering::Release);
                });
            }

            // Drain concurrently while all 4 producers hammer the ring!
            while done_producers.load(Ordering::Acquire) < NUM_THREADS {
                drain_step(&mut gpu_mirror, &mut next_fence);
                std::thread::yield_now();
            }
            // One final drain after all producers finish.
            drain_step(&mut gpu_mirror, &mut next_fence);
        });

        // Invariant 2: Every thread's final written byte pattern is present in `gpu_mirror`!
        for tid in 0..NUM_THREADS {
            let expected_tag = ((tid as u8) << 4) | ((ITERS_PER_THREAD & 0x0F) as u8) | 0x80;
            let slot_off = tid * SLOT_LEN;
            assert!(
                gpu_mirror[slot_off..slot_off + SLOT_LEN]
                    .iter()
                    .all(|&b| b == expected_tag),
                "thread {tid} final pattern lost or reordered in gpu_mirror"
            );
        }

        set_band_exclusion_override_for_test(None);
        set_mode_override_for_test(None);
    }
}
