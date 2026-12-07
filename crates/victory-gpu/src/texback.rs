//! Textures shaders write that the title's own code then reads on the CPU,
//! and the persistently mapped pool of `D3D12_HEAP_TYPE_READBACK` buffers
//! shared with `VICTORY_READ_BACK`.
//!
//! On the console the CPU and the GPU share memory, so what a compute pass
//! stores into a texture is in title memory for the CPU to read. Here it stays
//! in the texture's host copy. The title's ocean is one: its wave passes write
//! a 256x256 height map (R32_FLOAT) and a displacement map (R32G32_FLOAT), and
//! its CPU code samples both, which is what boats float on; it read memory
//! nothing had written (run rw1, `VICTORY_READ_WATCH=1`: about 30 places in
//! the title read those two kinds), and boats sank.
//!
//! For textures of the kinds in `VICTORY_TEXTURE_BACK` (comma-separated
//! `<width>x<height>f<format>`; unset or `1`: the four water formats found by
//! the upstream trace; `0`: none), a list in which shaders write one copies it
//! into a read-back buffer of ours when it closes, and once the list has run
//! the texels are tiled into the texture's title memory in the console's
//! layout, as the console's GPU would have left them.
//!
//! shortcut: by kind, not by texture: textures of those kinds the title never
//! reads are copied back too (about a megabyte per such list). The copy shows
//! what the list's last write left; a title read in between sees the frame
//! before, as it would before the console's GPU has run.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::object::This;

/// Minimum bucket capacity for pooled read-back buffers.
const POOL_MIN: u64 = 4096;
/// Idle byte cap for pooled read-back buffers (64 MiB).
const POOL_CAP: u64 = 64 << 20;
/// Idle byte cap on systems with limited host RAM (32 MiB).
const POOL_CAP_LIMITED: u64 = 32 << 20;
/// Maximum retained capacity of a thread's tiling scratch buffer (4 MiB).
const TILED_CAP_MOST: usize = 4 << 20;
/// Textures up to 4 KiB (such as exposure / luminance metering LUTs) never skip
/// across frames even when `VICTORY_W2_TEXBACK_CADENCE` is `>= 2`.
const SMALL_EXPOSURE_MAX_BYTES: usize = 4096;

#[cfg(test)]
static TEST_POOL_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
#[cfg(test)]
static TEST_CADENCE_OVERRIDE: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(test)]
static TEST_W6_OVERRIDE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

static CADENCE_SKIPPED: AtomicU64 = AtomicU64::new(0);
static CADENCE_USED: AtomicBool = AtomicBool::new(false);
#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
static CADENCE_AB_WAS_ON: AtomicBool = AtomicBool::new(false);
static CADENCE_LAST: Mutex<Option<HashMap<(usize, usize, usize), u64>>> = Mutex::new(None);

static W6_FILTERED_GPU_ONLY: AtomicU64 = AtomicU64::new(0);
static W6_DEDUP_SKIPPED: AtomicU64 = AtomicU64::new(0);
static MEM_KIND_CACHE_USED: AtomicBool = AtomicBool::new(false);
/// Frame-stamped `(frame, Vec<(region_start, region_end, cpu_readable)>)` cache over
/// `VirtualQuery` results for committed guest ranges; auto-invalidated on frame advance
/// and on `replaced` / `remapped`.
static MEM_KIND_CACHE: RwLock<(u64, Vec<(usize, usize, bool)>)> = RwLock::new((u64::MAX, Vec::new()));

/// Optional W6 water/ocean readback filter & intra-frame coalescing
/// (`VICTORY_W6_WATER_READBACK`, default `0` = OFF; live-toggleable via `VICTORY_AB`):
/// - Restricts `texback` capture to CPU-readable `MEM_PRIVATE | MEM_COMMIT` guest memory
///   (e.g. RAGE 9 `+0x193e1f9` `flags=0x283, prot=0x2004` allocations), filtering out
///   `MEM_MAPPED` GPU-only RT aliasing / streaming pool ping-pong targets and `aliased_rt`.
/// - Keeps all active-frame lists recording in submission-safe manner (for `THIN` out-of-order
///   `Close()`), and deduplicates overwritten same-owner/range passes at landing in exact
///   submission (`flight.order`) order via `keep_latest_valid_by_key`.
pub(crate) fn w6_water_readback() -> bool {
    #[cfg(test)]
    match TEST_W6_OVERRIDE.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    if victory_core::larp_bus::ls_copyback_on() {
        return false;
    }
    crate::asked_for!("VICTORY_W6_WATER_READBACK")
}

/// Classifies a `VirtualQuery` `MEMORY_BASIC_INFORMATION` tuple for `texback` eligibility:
/// - Accepts `MEM_PRIVATE | MEM_COMMIT` pages with a CPU-readable base access (`PAGE_READONLY`,
///   `PAGE_READWRITE`, `PAGE_WRITECOPY`, `PAGE_EXECUTE_READ`, `PAGE_EXECUTE_READWRITE`,
///   `PAGE_EXECUTE_WRITECOPY`), including pages carrying `PAGE_GUARD` (`0x100`, preserved by
///   `xmem.rs` `HOST_PROTECTION = 0x1ff`) or `PAGE_READONLY` (`watch.rs` / `heap_hooks.rs`).
/// - Checks `PAGE_NOACCESS` / base readability on active `protect` only, never on `alloc_protect`,
///   because Windows keeps `AllocationProtect == PAGE_NOACCESS` forever on two-step
///   `VirtualAlloc(MEM_RESERVE, PAGE_NOACCESS)` -> `VirtualAlloc(MEM_COMMIT, PAGE_READWRITE)`
///   allocations.
/// - Rejects `MEM_MAPPED` (`XMemMapPhysicalPages` `MapViewOfFile3` views in the `0xfb1a00000`
///   GPU-only RT/UAV aliasing pool and `0xe22600000` physical streaming pool), `MEM_IMAGE`,
///   uncommitted `MEM_RESERVE`/`MEM_FREE` placeholders, `PAGE_NOACCESS`/`PAGE_EXECUTE`, and
///   hardware uncached/write-combined (`PAGE_NOCACHE` / `PAGE_WRITECOMBINE`) pages.
fn is_cpu_readable_mbi(state: u32, mem_type: u32, protect: u32, alloc_protect: u32) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_EXECUTE_WRITECOPY, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE,
        PAGE_WRITECOMBINE, PAGE_WRITECOPY,
    };
    const READABLE_ACCESS: u32 = PAGE_READONLY
        | PAGE_READWRITE
        | PAGE_WRITECOPY
        | PAGE_EXECUTE_READ
        | PAGE_EXECUTE_READWRITE
        | PAGE_EXECUTE_WRITECOPY;
    const NON_CACHED_MODIFIERS: u32 = PAGE_NOCACHE | PAGE_WRITECOMBINE;
    let access = protect & 0xff;
    state == MEM_COMMIT
        && mem_type == MEM_PRIVATE
        && access != 0
        && (access & !READABLE_ACCESS) == 0
        && (protect & NON_CACHED_MODIFIERS) == 0
        && (alloc_protect & NON_CACHED_MODIFIERS) == 0
}

fn virtual_query_cpu_readable(at: usize, len: usize) -> Option<(usize, usize, bool)> {
    use std::ffi::c_void;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_NOCACHE, PAGE_WRITECOMBINE,
        VirtualQuery,
    };
    const NON_CACHED_MODIFIERS: u32 = PAGE_NOCACHE | PAGE_WRITECOMBINE;
    if at == 0 || len == 0 {
        return None;
    }
    let end = at.checked_add(len)?;
    let mut cur = at;
    let mut span_start = usize::MAX;
    for _ in 0..256 {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: read-only `VirtualQuery` over process VA `cur` with sized `MEMORY_BASIC_INFORMATION`.
        let n = unsafe { VirtualQuery(cur as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if n == 0 || mbi.RegionSize == 0 {
            return None;
        }
        let reg_start = mbi.BaseAddress as usize;
        let reg_end = reg_start.saturating_add(mbi.RegionSize);
        if reg_start > cur || reg_end <= cur {
            return None;
        }
        if !is_cpu_readable_mbi(mbi.State, mbi.Type, mbi.Protect, mbi.AllocationProtect) {
            // Cache committed non-private (`MEM_MAPPED`/`MEM_IMAGE`) and hardware uncached /
            // write-combined regions for the current frame (evicted on `replaced`/`remapped`).
            // Leave uncommitted (`MEM_RESERVE`/`MEM_FREE`) and transient `MEM_PRIVATE`
            // `PAGE_NOACCESS` pages uncached so a subsequent `VirtualAlloc(MEM_COMMIT)` or
            // `VirtualProtect` in the same frame is observed immediately.
            let cacheable_negative = mbi.State == MEM_COMMIT
                && (mbi.Type != MEM_PRIVATE
                    || ((mbi.Protect | mbi.AllocationProtect) & NON_CACHED_MODIFIERS) != 0);
            return if cacheable_negative {
                Some((reg_start, reg_end, false))
            } else {
                None
            };
        }
        span_start = span_start.min(reg_start);
        cur = reg_end;
        if cur >= end {
            return Some((span_start, reg_end, true));
        }
    }
    None
}

fn is_cpu_readable_guest_range(at: usize, len: usize) -> bool {
    let Some(end) = at.checked_add(len).filter(|&e| at != 0 && e > at) else {
        return false;
    };
    let frame = crate::frame::current();
    if MEM_KIND_CACHE_USED.load(Ordering::Relaxed) {
        let cache = MEM_KIND_CACHE.read().unwrap_or_else(|e| e.into_inner());
        if cache.0 == frame
            && let Some(hit) = cache.1.iter().find_map(|&(s, e, readable)| {
                if readable {
                    (s <= at && end <= e).then_some(true)
                } else {
                    // Any overlap with a verified non-CPU-readable committed region (such as a
                    // 64 KiB `MEM_MAPPED` view inside a scatter-mapped 512 KiB transient target)
                    // proves `[at, end)` is not wholly CPU-readable.
                    (s < end && at < e).then_some(false)
                }
            })
        {
            return hit;
        }
    }
    let Some((reg_start, reg_end, readable)) = virtual_query_cpu_readable(at, len) else {
        return false;
    };
    if reg_start < reg_end {
        let mut cache = MEM_KIND_CACHE.write().unwrap_or_else(|e| e.into_inner());
        if cache.0 != frame {
            cache.0 = frame;
            cache.1.clear();
        } else {
            cache.1.retain(|&(s, e, _)| !(reg_start < e && s < reg_end));
            if cache.1.len() >= 1024 {
                cache.1.clear();
            }
        }
        cache.1.push((reg_start, reg_end, readable));
        MEM_KIND_CACHE_USED.store(true, Ordering::Relaxed);
    }
    readable
}

fn evict_mem_kind_cache(mut matches: impl FnMut(usize, usize) -> bool) {
    if !MEM_KIND_CACHE_USED.load(Ordering::Relaxed) {
        return;
    }
    let mut cache = MEM_KIND_CACHE.write().unwrap_or_else(|e| e.into_inner());
    if cache.0 != crate::frame::current() {
        cache.1.clear();
    } else if !cache.1.is_empty() {
        cache.1.retain(|&(s, e, _)| !matches(s, e));
    }
    if cache.1.is_empty() {
        MEM_KIND_CACHE_USED.store(false, Ordering::Relaxed);
    }
}

fn evict_mem_kind_cache_range(at: usize, len: usize) {
    let end = at.saturating_add(len.max(1));
    evict_mem_kind_cache(|s, e| at < e && s < end);
}

fn resource_is_cpu_readable(resource: This) -> bool {
    if crate::resource::made_copy(resource).is_some_and(|copy| copy.aliased_rt.is_some()) {
        return false;
    }
    let Some((ptr, _)) = crate::resource::texture_memory(resource) else {
        return false;
    };
    let at = ptr as usize;
    if at == 0 {
        return false;
    }
    let len = crate::resource::texture_bytes(resource).unwrap_or(1).max(1) as usize;
    let Some(end) = at.checked_add(len) else {
        return false;
    };
    !crate::watch::gpu_only(at, end) && is_cpu_readable_guest_range(at, len)
}

fn parse_w2_texback_cadence(spec: Option<&str>) -> u64 {
    let Some(raw) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    if raw == "0" || raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("false") {
        return 0;
    }
    raw.parse::<u64>().ok().map_or(0, |n| n.min(64))
}

/// Optional W2 texture-readback cadence (`VICTORY_W2_TEXBACK_CADENCE`, default `0` = OFF;
/// also live-toggleable via `VICTORY_AB=<sec>,VICTORY_W2_TEXBACK_CADENCE`):
/// - `0` / unset: every list writing a `VICTORY_TEXTURE_BACK` texture records a readback (stock).
/// - `1`: records all lists as normal and deduplicates overwritten same-allocation readbacks at
///   flight landing in submission (`flight.order`) order, keeping the final pass's output.
/// - `N >= 2`: records all lists belonging to each active frame (`0`, `N`, `2N`, ...) so the final
///   pass within an active frame is never dropped regardless of `THIN` worker completion order,
///   reuses the last landed tiled bytes on intermediate frames for textures `> 4 KiB`, and clamps
///   `<= 4 KiB` exposure/LUT textures to `1` (never skipping across frames), plus deduplicates
///   earlier overwritten passes of the same flight at landing.
pub(crate) fn w2_texback_cadence() -> u64 {
    #[cfg(test)]
    {
        let ov = TEST_CADENCE_OVERRIDE.load(Ordering::Relaxed);
        if ov != u64::MAX {
            return ov;
        }
    }
    if victory_core::larp_bus::ls_copyback_on() {
        return 0;
    }
    static ENV_CADENCE: OnceLock<u64> = OnceLock::new();
    let env_n = *ENV_CADENCE.get_or_init(|| {
        let n = parse_w2_texback_cadence(std::env::var("VICTORY_W2_TEXBACK_CADENCE").ok().as_deref());
        if n > 0 {
            tracing::info!(
                cadence = n,
                small_floor_bytes = SMALL_EXPOSURE_MAX_BYTES,
                "texture readback cadence enabled (VICTORY_W2_TEXBACK_CADENCE)"
            );
        }
        n
    });
    #[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
    if let Some(ab_on) = crate::ab::pick("VICTORY_W2_TEXBACK_CADENCE") {
        let was_on = CADENCE_AB_WAS_ON.swap(ab_on, Ordering::AcqRel);
        if ab_on
            && !was_on
            && let Some(map) = CADENCE_LAST.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
        {
            map.clear();
        }
        return if ab_on {
            if env_n > 0 { env_n } else { 2 }
        } else {
            0
        };
    }
    env_n
}

/// Pure cadence schedule: maps `frame` to a non-zero monotonic stamp (`frame + 1`)
/// so `prev_stamp == 0` uniquely identifies the first readback of an allocation, and
/// `stamp == prev_stamp` allows every command list of an active frame to record so
/// parallel `THIN` translation never drops a later pass in the same frame.
fn should_record_with_cadence(cadence: u64, frame: u64, prev_stamp: u64, byte_size: usize) -> (bool, u64) {
    let stamp = frame.saturating_add(1);
    if cadence <= 1 || prev_stamp == 0 || stamp == prev_stamp {
        return (true, stamp);
    }
    let eff = if byte_size <= SMALL_EXPOSURE_MAX_BYTES { 1 } else { cadence };
    (stamp >= prev_stamp.saturating_add(eff), stamp)
}

fn evict_cadence(mut matches: impl FnMut(&(usize, usize, usize)) -> bool) {
    if !CADENCE_USED.load(Ordering::Relaxed) {
        return;
    }
    let mut guard = CADENCE_LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = guard.as_mut() {
        map.retain(|k, _| !matches(k));
    }
}

/// Whether read-back buffers are pooled and kept persistently mapped
/// (`VICTORY_READBACK_POOL`, on by default; `0` disables pooling for A/B
/// benchmarking).
pub(crate) fn readback_pool() -> bool {
    #[cfg(test)]
    match TEST_POOL_OVERRIDE.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_READBACK_POOL").is_none_or(|v| v != "0"))
}

struct RawReadBack {
    buffer: ID3D12Resource,
    data: *mut u8,
    capacity: u64,
}

// SAFETY: `ID3D12Resource` is free-threaded COM, and `data` is the persistent
// CPU mapping of its `D3D12_HEAP_TYPE_READBACK` memory (`WRITE_BACK` coherent
// on x86-64). Only one `ReadBack` owns a `RawReadBack` at a time, and CPU reads
// happen after the GPU submission writing into it has signalled its fence.
unsafe impl Send for RawReadBack {}
// SAFETY: Shared references to `ReadBack` expose read-only access after fence
// completion and the free-threaded `ID3D12Resource`.
unsafe impl Sync for RawReadBack {}

impl Drop for RawReadBack {
    fn drop(&mut self) {
        // SAFETY: mapped once when created in `take_read_back`, never unmapped while pooled.
        unsafe { self.buffer.Unmap(0, None) };
    }
}

/// Idle persistently mapped read-back buffers, bucketed by power-of-two
/// capacity and ordered oldest-first so watermark trims evict untouched buffers.
struct ReadBackPool {
    kept: Vec<RawReadBack>,
    bytes: u64,
    low: u64,
}

impl ReadBackPool {
    const fn new() -> Self {
        Self { kept: Vec::new(), bytes: 0, low: 0 }
    }

    fn take(&mut self, capacity: u64) -> Option<RawReadBack> {
        let at = self.kept.iter().rposition(|b| b.capacity == capacity)?;
        self.bytes -= capacity;
        self.low = self.low.min(self.bytes);
        Some(self.kept.remove(at))
    }

    fn give(&mut self, raw: RawReadBack, most: u64) -> Option<RawReadBack> {
        if self.bytes.saturating_add(raw.capacity) > most {
            return Some(raw);
        }
        self.bytes += raw.capacity;
        self.kept.push(raw);
        None
    }

    fn trim_window(&mut self) -> Vec<RawReadBack> {
        let mut out = Vec::new();
        let mut left = self.low;
        while let Some(at) = self.kept.iter().position(|b| b.capacity <= left) {
            let raw = self.kept.remove(at);
            left -= raw.capacity;
            self.bytes -= raw.capacity;
            out.push(raw);
        }
        self.low = self.bytes;
        out
    }

    fn clear(&mut self) -> Vec<RawReadBack> {
        self.bytes = 0;
        self.low = 0;
        std::mem::take(&mut self.kept)
    }
}

static READBACK_POOL: Mutex<ReadBackPool> = Mutex::new(ReadBackPool::new());
static POOL_HITS: AtomicU64 = AtomicU64::new(0);
static POOL_MADE: AtomicU64 = AtomicU64::new(0);

fn bucket_capacity(size: u64) -> Option<u64> {
    size.max(POOL_MIN).checked_next_power_of_two()
}

fn pool_cap(pooled: bool, pressured: bool, limited_ram: bool) -> u64 {
    if !pooled || pressured {
        0
    } else if limited_ram {
        POOL_CAP_LIMITED
    } else {
        POOL_CAP
    }
}

/// A persistently mapped `D3D12_HEAP_TYPE_READBACK` buffer.
///
/// Recycled straight to [`READBACK_POOL`] in `HostList::reset()` once the
/// submission's fence has completed; if dropped directly (such as on an
/// aborted or unreset list), retired through `crate::host::retire` so an
/// in-flight GPU copy can never race with subsequent pool reuse or release.
pub(crate) struct ReadBack(Option<RawReadBack>);

struct RetiredReadBack(Option<RawReadBack>);

impl Drop for RetiredReadBack {
    fn drop(&mut self) {
        if let Some(raw) = self.0.take() {
            give_read_back(raw);
        }
    }
}

impl ReadBack {
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.0.as_ref().expect("live ReadBack").buffer
    }

    pub(crate) fn data(&self) -> *const u8 {
        self.0.as_ref().expect("live ReadBack").data.cast_const()
    }

    pub(crate) fn capacity(&self) -> u64 {
        self.0.as_ref().expect("live ReadBack").capacity
    }

    /// Returns this buffer directly to the pool. Call ONLY after every GPU
    /// command list that recorded a copy into it has finished executing (or if
    /// no command list naming it was ever submitted).
    pub(crate) fn recycle(mut self) {
        if let Some(raw) = self.0.take() {
            give_read_back(raw);
        }
    }
}

impl Drop for ReadBack {
    fn drop(&mut self) {
        if let Some(raw) = self.0.take() {
            crate::host::retire(RetiredReadBack(Some(raw)));
        }
    }
}

pub(crate) fn take_read_back(host: &crate::host::Host, size: u64) -> Option<ReadBack> {
    let pooled = readback_pool();
    let capacity = if pooled { bucket_capacity(size)? } else { size.max(1) };
    if pooled
        && !crate::residency::pressured()
        && let Some(raw) = READBACK_POOL.lock().unwrap_or_else(|e| e.into_inner()).take(capacity)
    {
        POOL_HITS.fetch_add(1, Ordering::Relaxed);
        return Some(ReadBack(Some(raw)));
    }
    let buffer = host.read_back_buffer(capacity)?;
    let mut data = std::ptr::null_mut();
    // SAFETY: a fresh `D3D12_HEAP_TYPE_READBACK` buffer of `capacity` bytes,
    // mapped once for its lifetime.
    if unsafe { buffer.Map(0, None, Some(&mut data)) }.is_err() || data.is_null() {
        tracing::warn!(capacity, "a read-back buffer could not be mapped");
        return None;
    }
    POOL_MADE.fetch_add(1, Ordering::Relaxed);
    Some(ReadBack(Some(RawReadBack { buffer, data: data.cast(), capacity })))
}

fn give_read_back(raw: RawReadBack) {
    let most = pool_cap(
        readback_pool(),
        crate::residency::pressured(),
        crate::residency::limited_host_ram(),
    );
    let mut freed = Vec::new();
    if let Some(rejected) = READBACK_POOL.lock().unwrap_or_else(|e| e.into_inner()).give(raw, most) {
        freed.push(rejected);
    }
    if crate::host::allocator_trim().is_some() {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let now = crate::host::now_ms();
        let last = LAST.load(Ordering::Relaxed);
        if now >= last + 10_000 && LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            freed.extend(READBACK_POOL.lock().unwrap_or_else(|e| e.into_inner()).trim_window());
        }
    }
    // Dropped outside the pool lock (`D3DKMTDestroyAllocation2`).
    drop(freed);
}

/// Frees all idle read-back buffers when host memory is pressured.
pub(crate) fn trim_read_backs() {
    let freed = READBACK_POOL.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if crate::host::sweeper::b2_stall_fix() {
        if !freed.is_empty() {
            crate::host::release::dispatch_one(freed);
        }
    } else {
        drop(freed);
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_KINDS: std::cell::Cell<Option<&'static [(u64, u32, u32)]>> =
        const { std::cell::Cell::new(None) };
}

/// The kinds copied back: (width, height, format).
fn kinds() -> &'static [(u64, u32, u32)] {
    #[cfg(test)]
    if let Some(kinds) = TEST_KINDS.get() {
        return kinds;
    }
    static KINDS: OnceLock<Vec<(u64, u32, u32)>> = OnceLock::new();
    KINDS.get_or_init(|| {
        const DEFAULT: &str = "256x256f41,256x256f16,64x64f16,128x128f36";
        let list = match std::env::var("VICTORY_TEXTURE_BACK").as_deref() {
            Ok("1") | Err(_) => DEFAULT.to_owned(),
            Ok(spec) => spec.to_owned(),
        };
        let kinds: Vec<(u64, u32, u32)> = list
            .split(',')
            .filter_map(|k| {
                let (size, format) = k.trim().split_once('f')?;
                let (w, h) = size.split_once('x')?;
                Some((w.parse().ok()?, h.parse().ok()?, format.parse().ok()?))
            })
            .collect();
        if !kinds.is_empty() {
            tracing::info!(?kinds, "textures of these kinds that shaders write are copied back into title memory (VICTORY_TEXTURE_BACK)");
        }
        kinds
    })
}

/// Whether title texture `resource` is of a kind copied back.
pub(crate) fn wanted(resource: This) -> bool {
    let kinds = kinds();
    if kinds.is_empty() || !crate::resource::texture_kind(resource).is_some_and(|k| kinds.contains(&k)) {
        return false;
    }
    if w6_water_readback() && !resource_is_cpu_readable(resource) {
        W6_FILTERED_GPU_ONLY.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    true
}

/// An outstanding write to a specific allocation. Mapping and resource
/// changes invalidate only the writes that could touch the replaced memory.
struct Ticket {
    owner: usize,
    at: usize,
    end: usize,
    valid: AtomicBool,
}

static TICKETS: std::sync::RwLock<Vec<Weak<Ticket>>> = std::sync::RwLock::new(Vec::new());
static TRACKING: AtomicBool = AtomicBool::new(false);

fn track(owner: usize, at: usize, end: usize) -> Arc<Ticket> {
    let ticket = Arc::new(Ticket { owner, at, end, valid: AtomicBool::new(true) });
    let mut tickets = TICKETS.write().unwrap_or_else(|e| e.into_inner());
    tickets.retain(|weak| weak.strong_count() != 0);
    tickets.push(Arc::downgrade(&ticket));
    TRACKING.store(true, Ordering::Relaxed);
    ticket
}

fn invalidate(matches: impl Fn(&Ticket) -> bool) {
    if !TRACKING.load(Ordering::Relaxed) {
        return;
    }
    let dead = {
        let tickets = TICKETS.read().unwrap_or_else(|e| e.into_inner());
        let mut dead = 0usize;
        for weak in tickets.iter() {
            match weak.upgrade() {
                Some(ticket) => {
                    if matches(&ticket) {
                        ticket.valid.store(false, Ordering::Release);
                    }
                }
                None => dead += 1,
            }
        }
        dead
    };
    if dead >= 64
        && let Ok(mut tickets) = TICKETS.try_write()
    {
        tickets.retain(|weak| weak.strong_count() != 0);
    }
}

pub(crate) fn released(owner: usize) {
    invalidate(|ticket| ticket.owner == owner);
    evict_cadence(|&(o, _, _)| o == owner);
}

pub(crate) fn replaced(at: usize) {
    invalidate(|ticket| ticket.at == at);
    evict_cadence(|&(_, a, _)| a == at);
    evict_mem_kind_cache(|s, e| s <= at && at < e);
}

pub(crate) fn remapped(at: usize, len: usize) {
    let end = at.saturating_add(len);
    invalidate(|ticket| at < ticket.end && ticket.at < end);
    evict_cadence(|&(_, a, e)| at < e && a < end);
    evict_mem_kind_cache_range(at, len);
}

fn claim_cadence_key(cadence: u64, frame: u64, key: (usize, usize, usize)) -> bool {
    if cadence <= 1 {
        return true;
    }
    let byte_size = key.2.saturating_sub(key.1);
    let mut guard = CADENCE_LAST.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let prev = map.get(&key).copied().unwrap_or(0);
    let (due, stamp) = should_record_with_cadence(cadence, frame, prev, byte_size);
    if due && stamp != prev {
        if map.len() >= 4096 && !map.contains_key(&key) {
            map.clear();
        }
        map.insert(key, stamp);
        CADENCE_USED.store(true, Ordering::Relaxed);
    }
    due
}

/// Checks whether `target` should emit a `COPY_SOURCE` barrier and record a GPU
/// readback on this command list (`true` unconditionally when `VICTORY_W2_TEXBACK_CADENCE` is `0` or `1`
/// and `VICTORY_W6_WATER_READBACK` is `0`).
pub(crate) fn should_record(target: &Target) -> bool {
    if w6_water_readback() {
        if !target.fresh() {
            return false;
        }
        let len = target.ticket.end.saturating_sub(target.ticket.at);
        if target.copy.aliased_rt.is_some()
            || crate::watch::gpu_only(target.ticket.at, target.ticket.end)
            || !is_cpu_readable_guest_range(target.ticket.at, len)
        {
            W6_FILTERED_GPU_ONLY.fetch_add(1, Ordering::Relaxed);
            return false;
        }
    }
    let cadence = w2_texback_cadence();
    if cadence <= 1 {
        return true;
    }
    if !target.fresh() {
        return false;
    }
    let key = (target.ticket.owner, target.ticket.at, target.ticket.end);
    if claim_cadence_key(cadence, crate::frame::current(), key) {
        true
    } else {
        CADENCE_SKIPPED.fetch_add(1, Ordering::Relaxed);
        false
    }
}

pub(crate) struct Target {
    pub(crate) copy: Arc<crate::resource::HostTexture>,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Target {
    pub(crate) fn new(resource: This) -> Option<Self> {
        // Keep the host copy independently of the title's resource lifetime.
        let copy = crate::resource::host_copy(resource)?;
        let _mapping = crate::watch::title_memory_reading();
        let (layout, at, size) = crate::resource::title_texture(resource)?;
        let end = at.checked_add(size).filter(|&end| at != 0 && end > at)?;
        let ticket = track(resource as usize, at, end);
        Some(Self { copy, layout, ticket })
    }

    pub(crate) fn owner(&self) -> usize { self.ticket.owner }

    /// Whether the ticket is still valid: the texture's memory has not been
    /// reused or remapped since it was registered. A stale target is
    /// re-registered so the read-back tracks the memory the texture is in
    /// now, not where it was when it was last written.
    pub(crate) fn fresh(&self) -> bool { self.ticket.valid.load(Ordering::Acquire) }
}

type FootprintKey = (u64, u32, u16, u16, i32);

struct Footprints {
    subresources: Vec<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32)>,
    mips: u32,
    total: u64,
}

fn footprints_cache() -> &'static RwLock<HashMap<FootprintKey, Arc<Footprints>>> {
    static CACHE: OnceLock<RwLock<HashMap<FootprintKey, Arc<Footprints>>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn footprints_of(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Option<Arc<Footprints>> {
    let key: FootprintKey = (desc.Width, desc.Height, desc.DepthOrArraySize, desc.MipLevels, desc.Format.0);
    if let Some(found) = footprints_cache().read().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return Some(found.clone());
    }
    let mips = u32::from(desc.MipLevels.max(1));
    let count = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        mips
    } else {
        mips * u32::from(desc.DepthOrArraySize.max(1))
    };
    let n = count as usize;
    let mut footprints = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); n];
    let mut rows = vec![0u32; n];
    let mut total = 0u64;
    // SAFETY: out arrays of `n` entries.
    unsafe {
        device.GetCopyableFootprints(
            desc,
            0,
            count,
            0,
            Some(footprints.as_mut_ptr()),
            Some(rows.as_mut_ptr()),
            None,
            Some(&mut total),
        );
    }
    // The last footprint's advertised extent can omit row-end padding.
    // The tiler reads a pitched slice, so the mapped buffer must include it.
    let mut subresources = Vec::with_capacity(n);
    for (footprint, row_count) in footprints.into_iter().zip(rows) {
        let format = footprint.Footprint;
        let pitched = u64::from(format.RowPitch)
            .checked_mul(u64::from(row_count))?
            .checked_mul(u64::from(format.Depth))?;
        total = total.max(footprint.Offset.checked_add(pitched)?);
        subresources.push((footprint, row_count));
    }
    let built = Arc::new(Footprints { subresources, mips, total });
    let mut cache = footprints_cache().write().unwrap_or_else(|e| e.into_inner());
    Some(cache.entry(key).or_insert_with(|| built).clone())
}

/// The readback resources and the allocation the pixels belong to.
pub(crate) struct Back {
    buffer: ReadBack,
    footprints: Arc<Footprints>,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
}

impl Back {
    pub(crate) fn range(&self) -> (usize, usize) {
        (self.ticket.at, self.ticket.end)
    }

    pub(crate) fn dedup_key(&self) -> (usize, usize, usize) {
        (self.ticket.owner, self.ticket.at, self.ticket.end)
    }

    pub(crate) fn is_valid(&self) -> bool {
        self.ticket.valid.load(Ordering::Acquire)
    }

    pub(crate) fn recycle(self) {
        self.buffer.recycle();
    }

    #[cfg(test)]
    pub(crate) fn test_range(at: usize, end: usize) -> Self {
        Self::test_owner_range(0, at, end)
    }

    #[cfg(test)]
    pub(crate) fn test_owner_range(owner: usize, at: usize, end: usize) -> Self {
        use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
        let tex = Texture::new(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: 1,
            height: 1,
            depth_or_array: 1,
            mips: 1,
            format: 41,
            samples: 1,
            swizzle: Swizzle::LINEAR,
        })
        .expect("1x1 test layout");
        Self {
            buffer: ReadBack(None),
            footprints: Arc::new(Footprints { subresources: Vec::new(), mips: 1, total: 0 }),
            layout: tex.planes.into_iter().next().expect("single plane").layout,
            ticket: track(owner, at, end),
        }
    }
}

fn record_texture(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    layout: victory_formats::texture::Layout,
    ticket: Arc<Ticket>,
) -> Option<Back> {
    // SAFETY: a live texture kept through the command list's state tracking.
    let desc = unsafe { texture.GetDesc() };
    let footprints = footprints_of(&host.device, &desc)?;
    let buffer = host.read_back(footprints.total)?;
    let raw_dst = buffer.resource();
    for (i, (footprint, _)) in footprints.subresources.iter().enumerate() {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(raw_dst) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: *footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: i as u32 },
        };
        // SAFETY: an open list; the texture is in the copy-source state.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
    Some(Back { buffer, footprints, layout, ticket })
}

/// Records a host copy from a texture already in COPY_SOURCE.
pub(crate) fn record(list: &ID3D12GraphicsCommandList, target: Target) -> Option<Back> {
    if !target.ticket.valid.load(Ordering::Acquire) {
        return None;
    }
    let host = crate::host::host()?;
    record_texture(host, list, &target.copy.texture, target.layout, target.ticket)
}

std::thread_local! {
    static TILED: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    static TITLE_COPY: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn with_tiled_scratch<R>(size: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
    TILED.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            if scratch.len() < size {
                scratch.resize(size, 0);
            }
            let out = f(&mut scratch[..size]);
            if scratch.capacity() > TILED_CAP_MOST {
                *scratch = Vec::new();
            }
            out
        } else {
            let mut fallback = vec![0u8; size];
            f(&mut fallback)
        }
    })
}

fn with_title_scratch<R>(size: usize, f: impl FnOnce(&mut [u8]) -> R) -> R {
    TITLE_COPY.with(|cell| {
        if let Ok(mut scratch) = cell.try_borrow_mut() {
            if scratch.len() < size {
                scratch.resize(size, 0);
            }
            let out = f(&mut scratch[..size]);
            if scratch.capacity() > TILED_CAP_MOST {
                *scratch = Vec::new();
            }
            out
        } else {
            let mut fallback = vec![0u8; size];
            f(&mut fallback)
        }
    })
}

/// Returns `(from, to)` spanning the first to last byte where `a` and `b`
/// differ, or `(0, 0)` when identical. Scans 8 bytes per step (`u64`) from
/// both ends before narrowing to exact byte offsets.
pub(crate) fn diff_range(a: &[u8], b: &[u8]) -> (usize, usize) {
    debug_assert_eq!(a.len(), b.len());
    let len = a.len();
    if len == 0 {
        return (0, 0);
    }
    let words = len / 8;
    let mut first_word = None;
    for w in 0..words {
        let off = w * 8;
        let wa = u64::from_ne_bytes(a[off..off + 8].try_into().unwrap());
        let wb = u64::from_ne_bytes(b[off..off + 8].try_into().unwrap());
        if wa != wb {
            first_word = Some(off);
            break;
        }
    }
    let first = match first_word {
        Some(off) => off + a[off..off + 8].iter().zip(&b[off..off + 8]).position(|(x, y)| x != y).unwrap_or(0),
        None => {
            let tail = words * 8;
            match a[tail..].iter().zip(&b[tail..]).position(|(x, y)| x != y) {
                Some(i) => tail + i,
                None => return (0, 0),
            }
        }
    };
    // Scan from the end: tail bytes first, then u64 words down to `first / 8`.
    let tail = words * 8;
    if let Some(rev) = a[tail..].iter().zip(&b[tail..]).rev().position(|(x, y)| x != y) {
        return (first, len - rev);
    }
    let min_w = first / 8;
    for w in (min_w..words).rev() {
        let off = w * 8;
        let wa = u64::from_ne_bytes(a[off..off + 8].try_into().unwrap());
        let wb = u64::from_ne_bytes(b[off..off + 8].try_into().unwrap());
        if wa != wb {
            let rev = a[off..off + 8].iter().zip(&b[off..off + 8]).rev().position(|(x, y)| x != y).unwrap_or(0);
            return (first, off + 8 - rev);
        }
    }
    (first, first + 1)
}

/// Once the list has run, tile its texels back into the same title allocation.
/// Splits `MAPPING.read()` and `TICKETS.read()` around the CPU `layout.tile`
/// loop so texture tiling never blocks concurrent `xmem` remaps.
pub(crate) fn land(back: &Back) {
    static COPIED: AtomicU64 = AtomicU64::new(0);
    static STALE: AtomicU64 = AtomicU64::new(0);
    if !back.ticket.valid.load(Ordering::Acquire) {
        let skipped = STALE.fetch_add(1, Ordering::Relaxed) + 1;
        if skipped.is_power_of_two() {
            tracing::info!(skipped, "skipping texture readbacks whose title allocation changed");
        }
        return;
    }
    let (at, end) = back.range();
    let size = end - at;
    let data = back.buffer.data();
    let capacity = back.buffer.capacity() as usize;
    let landed = with_tiled_scratch(size, |tiled| {
        // Keep title bytes the subresources do not cover (read under mapping lock only).
        {
            let _mapping = crate::watch::title_memory_reading();
            let _ticket_guard = TICKETS.read().unwrap_or_else(|e| e.into_inner());
            if !back.ticket.valid.load(Ordering::Acquire) {
                return false;
            }
            if !crate::host::read_into(at as *const u8, tiled) {
                return false;
            }
        }
        let use_same = same();
        let mut tile_and_write = |title: Option<&mut [u8]>| -> bool {
            if let Some(prev) = title {
                prev.copy_from_slice(tiled);
                // Tile outside `MAPPING.read()` / `TICKETS.read()` so xmem remaps proceed freely.
                for (i, (footprint, rows)) in back.footprints.subresources.iter().enumerate() {
                    let mips = back.footprints.mips;
                    let (mip, slice) = (i as u32 % mips, i as u32 / mips);
                    let f = footprint.Footprint;
                    let pitch = f.RowPitch as usize;
                    let len = pitch * (*rows as usize) * (f.Depth as usize);
                    let offset = footprint.Offset as usize;
                    if offset.saturating_add(len) > capacity {
                        return false;
                    }
                    // SAFETY: persistently mapped `D3D12_HEAP_TYPE_READBACK` buffer of
                    // `capacity` bytes, written by the GPU list whose fence has completed.
                    let linear = unsafe { std::slice::from_raw_parts(data.add(offset), len) };
                    if let Err(e) = back.layout.tile(tiled, mip, slice, linear, pitch, pitch * (*rows as usize)) {
                        static ONCE: std::sync::Once = std::sync::Once::new();
                        ONCE.call_once(|| tracing::warn!(?e, mip, slice, "a texture copied back could not be tiled"));
                        return false;
                    }
                }
                let (from, to) = diff_range(tiled, prev);
                if to > from {
                    let _mapping = crate::watch::title_memory_reading();
                    let _ticket_guard = TICKETS.read().unwrap_or_else(|e| e.into_inner());
                    if !back.ticket.valid.load(Ordering::Acquire) {
                        return false;
                    }
                    crate::host::copy_mapped((at + from) as *mut u8, tiled[from..].as_ptr(), to - from, true);
                }
                PUT.fetch_add((to - from) as u64, Ordering::Relaxed);
                if to == from {
                    SAME.fetch_add(1, Ordering::Relaxed);
                }
                true
            } else {
                // Tile outside `MAPPING.read()` / `TICKETS.read()` so xmem remaps proceed freely.
                for (i, (footprint, rows)) in back.footprints.subresources.iter().enumerate() {
                    let mips = back.footprints.mips;
                    let (mip, slice) = (i as u32 % mips, i as u32 / mips);
                    let f = footprint.Footprint;
                    let pitch = f.RowPitch as usize;
                    let len = pitch * (*rows as usize) * (f.Depth as usize);
                    let offset = footprint.Offset as usize;
                    if offset.saturating_add(len) > capacity {
                        return false;
                    }
                    // SAFETY: persistently mapped `D3D12_HEAP_TYPE_READBACK` buffer of
                    // `capacity` bytes, written by the GPU list whose fence has completed.
                    let linear = unsafe { std::slice::from_raw_parts(data.add(offset), len) };
                    if let Err(e) = back.layout.tile(tiled, mip, slice, linear, pitch, pitch * (*rows as usize)) {
                        static ONCE: std::sync::Once = std::sync::Once::new();
                        ONCE.call_once(|| tracing::warn!(?e, mip, slice, "a texture copied back could not be tiled"));
                        return false;
                    }
                }
                if size > 0 {
                    let _mapping = crate::watch::title_memory_reading();
                    let _ticket_guard = TICKETS.read().unwrap_or_else(|e| e.into_inner());
                    if !back.ticket.valid.load(Ordering::Acquire) {
                        return false;
                    }
                    crate::host::copy_mapped(at as *mut u8, tiled.as_ptr(), size, true);
                }
                PUT.fetch_add(size as u64, Ordering::Relaxed);
                true
            }
        };
        if use_same {
            with_title_scratch(size, |prev| tile_and_write(Some(prev)))
        } else {
            tile_and_write(None)
        }
    });
    if !landed {
        return;
    }
    let copied = COPIED.fetch_add(1, Ordering::Relaxed) + 1;
    if copied == 1 || copied.is_multiple_of(128) {
        let cadence = w2_texback_cadence();
        let cadence_skipped = CADENCE_SKIPPED.load(Ordering::Relaxed);
        let w6 = w6_water_readback();
        let w6_filtered = W6_FILTERED_GPU_ONLY.load(Ordering::Relaxed);
        let w6_dedup = W6_DEDUP_SKIPPED.load(Ordering::Relaxed);
        if same() {
            let (put, unchanged) = (PUT.load(Ordering::Relaxed), SAME.load(Ordering::Relaxed));
            tracing::info!(
                copied,
                bytes = size,
                unchanged,
                cadence,
                cadence_skipped,
                w6,
                w6_filtered,
                w6_dedup,
                put_mb = put as f64 / 1e6,
                "texture readback landed (VICTORY_TEXBACK_SAME=1)"
            );
        } else if w6 {
            tracing::info!(
                copied,
                bytes = size,
                w6_filtered,
                w6_dedup,
                cadence,
                cadence_skipped,
                "texture readback landed (VICTORY_W6_WATER_READBACK=1)"
            );
        } else if cadence > 0 {
            tracing::info!(
                copied,
                bytes = size,
                cadence,
                cadence_skipped,
                "texture readback landed (VICTORY_W2_TEXBACK_CADENCE)"
            );
        } else {
            tracing::info!(copied, bytes = size, "texture readback landed");
        }
    }
}

/// Lands a slice of texture readbacks in parallel on the `victory-land` pool
/// when more than one texture is queued.
pub(crate) fn land_many(backs: &[Back]) {
    if backs.is_empty() {
        return;
    }
    if backs.len() == 1 {
        land(&backs[0]);
        return;
    }
    if w6_water_readback() {
        let refs: Vec<&Back> = backs.iter().collect();
        land_many_refs(&refs);
        return;
    }
    crate::land::each(backs.len(), &|i| land(&backs[i]));
}

/// Given `(owner, at, end)` keys in submission (`flight.order`) order, returns the indices
/// of the **last** entry for each identical key so earlier overwritten passes in the same
/// flight are skipped safely while preserving exact submission order.
#[cfg(test)]
fn keep_latest_by_key(keys: &[(usize, usize, usize)]) -> Vec<usize> {
    let mut seen = std::collections::HashSet::with_capacity(keys.len());
    let mut kept_rev = Vec::with_capacity(keys.len());
    for (idx, &k) in keys.iter().enumerate().rev() {
        if seen.insert(k) {
            kept_rev.push(idx);
        }
    }
    kept_rev.reverse();
    kept_rev
}

/// Given `((owner, at, end), valid)` entries in submission (`flight.order`) order, returns the
/// indices of the **last valid** entry for each non-empty `(owner, at, end)` key so earlier
/// overwritten passes in the same flight are skipped safely while an invalidated ticket (`!valid`)
/// never causes an earlier valid entry to be dropped.
fn keep_latest_valid_by_key(entries: &[((usize, usize, usize), bool)]) -> Vec<usize> {
    let mut seen = std::collections::HashSet::with_capacity(entries.len());
    let mut kept_rev = Vec::with_capacity(entries.len());
    for (idx, &(k @ (_, at, end), valid)) in entries.iter().enumerate().rev() {
        if !valid {
            continue;
        }
        if at == 0 || end <= at || seen.insert(k) {
            kept_rev.push(idx);
        }
    }
    kept_rev.reverse();
    kept_rev
}

/// Lands texture readbacks gathered across multiple command lists of one flight.
/// Uses the parallel `victory-land` pool whenever all target title ranges are
/// pairwise disjoint; falls back to sequential order if any two overlap.
pub(crate) fn land_many_refs(backs: &[&Back]) {
    if backs.is_empty() {
        return;
    }
    if backs.len() == 1 {
        land(backs[0]);
        return;
    }
    let w6 = w6_water_readback();
    let cadence = w2_texback_cadence();
    let deduped: Vec<&Back>;
    let active: &[&Back] = if cadence >= 1 || w6 {
        let entries: Vec<((usize, usize, usize), bool)> =
            backs.iter().map(|b| (b.dedup_key(), b.is_valid())).collect();
        let valid_count = entries.iter().filter(|&&(_, valid)| valid).count();
        let kept = keep_latest_valid_by_key(&entries);
        if kept.len() < backs.len() {
            if kept.len() < valid_count {
                let skipped = (valid_count - kept.len()) as u64;
                if w6 {
                    W6_DEDUP_SKIPPED.fetch_add(skipped, Ordering::Relaxed);
                }
                if cadence >= 1 {
                    CADENCE_SKIPPED.fetch_add(skipped, Ordering::Relaxed);
                }
            }
            deduped = kept.into_iter().map(|i| backs[i]).collect();
            &deduped
        } else {
            backs
        }
    } else {
        backs
    };
    if active.is_empty() {
        return;
    }
    if active.len() == 1 {
        land(active[0]);
        return;
    }
    let mut ranges: Vec<(usize, usize)> = active.iter().map(|b| b.range()).collect();
    ranges.sort_unstable_by_key(|r| r.0);
    let disjoint = ranges.windows(2).all(|w| w[0].1 <= w[1].0);
    if disjoint {
        crate::land::each(active.len(), &|i| land(active[i]));
    } else {
        for &b in active {
            land(b);
        }
    }
}

/// Bytes put into title memory, and landings that put none.
static PUT: AtomicU64 = AtomicU64::new(0);
static SAME: AtomicU64 = AtomicU64::new(0);

/// Whether a landing puts only the bytes that differ from title memory
/// (`VICTORY_TEXBACK_SAME=1`; off by default). Each landing is tiled and
/// written before the title is told its submission ran.
fn same() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_TEXBACK_SAME"))
}


#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::Interface;

    /// Serializes tests that toggle `TEST_POOL_OVERRIDE` or inspect `READBACK_POOL`.
    static POOL_TEST_LOCK: Mutex<()> = Mutex::new(());

    struct PoolModeGuard(u8);

    impl PoolModeGuard {
        fn set(pooled: bool) -> Self {
            let prev = TEST_POOL_OVERRIDE.swap(if pooled { 2 } else { 1 }, Ordering::SeqCst);
            Self(prev)
        }
    }

    impl Drop for PoolModeGuard {
        fn drop(&mut self) {
            TEST_POOL_OVERRIDE.store(self.0, Ordering::SeqCst);
        }
    }

    fn adapter_label(host: &crate::host::Host) -> String {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};
        // SAFETY: queries the DXGI adapter matching `host.device`'s LUID.
        unsafe {
            let luid = host.device.GetAdapterLuid();
            let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) else {
                return "unknown D3D12 adapter".into();
            };
            let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(luid) else {
                return "unknown D3D12 adapter".into();
            };
            let Ok(desc) = adapter.GetDesc1() else {
                return "unknown D3D12 adapter".into();
            };
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            String::from_utf16_lossy(&desc.Description[..end])
        }
    }

    #[test]
    fn diff_range_matches_byte_scan_across_alignments() {
        assert_eq!(diff_range(&[], &[]), (0, 0));
        let same = vec![0x5Au8; 131];
        assert_eq!(diff_range(&same, &same), (0, 0));

        // Single changed byte at every offset from 0..40 (unaligned start/end/tail).
        for len in [1, 7, 8, 9, 15, 16, 23, 64, 131] {
            let a = vec![0xAAu8; len];
            for pos in 0..len {
                let mut b = a.clone();
                b[pos] ^= 0x01;
                assert_eq!(diff_range(&a, &b), (pos, pos + 1), "len={len} pos={pos}");
            }
            if len >= 2 {
                let mut b = a.clone();
                b[1] ^= 0xFF;
                b[len - 2] ^= 0xFF;
                let expected = (1, len - 1);
                assert_eq!(diff_range(&a, &b), expected, "span len={len}");
            }
        }
    }

    #[test]
    fn only_readbacks_for_changed_allocations_are_invalidated() {
        let first = track(91, 0x1000, 0x2000);
        let next = track(92, 0x2000, 0x3000);
        let far = track(93, 0x4000, 0x5000);

        remapped(0x0f00, 0x200);
        assert!(!first.valid.load(Ordering::Acquire));
        assert!(next.valid.load(Ordering::Acquire));
        replaced(0x2000);
        assert!(!next.valid.load(Ordering::Acquire));
        assert!(far.valid.load(Ordering::Acquire));

        released(93);
        assert!(!far.valid.load(Ordering::Acquire));
        assert!(track(94, 0x2000, 0x3000).valid.load(Ordering::Acquire));
    }

    #[test]
    fn bucket_sizing_caps_and_tiled_scratch_bound_hold() {
        assert_eq!(bucket_capacity(0), Some(4096));
        assert_eq!(bucket_capacity(80), Some(4096));
        assert_eq!(bucket_capacity(4096), Some(4096));
        assert_eq!(bucket_capacity(4097), Some(8192));
        assert_eq!(bucket_capacity(512 << 10), Some(512 << 10));
        assert_eq!(bucket_capacity((512 << 10) + 256), Some(1 << 20));

        assert_eq!(pool_cap(true, false, false), 64 << 20);
        assert_eq!(pool_cap(true, false, true), 32 << 20);
        assert_eq!(pool_cap(true, true, false), 0);
        assert_eq!(pool_cap(false, false, false), 0);

        // Scratch <= 4 MiB stays retained across calls; > 4 MiB is released immediately after use.
        with_tiled_scratch(512 << 10, |s| assert_eq!(s.len(), 512 << 10));
        TILED.with(|c| assert!(c.borrow().capacity() >= 512 << 10 && c.borrow().capacity() <= TILED_CAP_MOST));
        with_tiled_scratch(TILED_CAP_MOST + 4096, |s| assert_eq!(s.len(), TILED_CAP_MOST + 4096));
        TILED.with(|c| assert_eq!(c.borrow().capacity(), 0, "oversized tiling scratch must not stay pinned"));
    }

    #[test]
    fn recycle_reuses_immediately_while_drop_retires_and_footprints_cache() {
        let _serial = POOL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = crate::host::host() else {
            return;
        };
        let _mode = PoolModeGuard::set(true);
        trim_read_backs();

        let rb = host.read_back(80).expect("4 KiB bucket read-back");
        assert_eq!(rb.capacity(), 4096);
        let ptr1 = rb.resource().as_raw();
        let map1 = rb.data();
        rb.recycle();

        let rb2 = host.read_back(2048).expect("reused 4 KiB bucket read-back");
        assert_eq!(rb2.resource().as_raw(), ptr1, "recycle() must return straight to the pool");
        assert_eq!(rb2.data(), map1, "persistent mapping must be preserved across pool reuse");

        // Dropping without `recycle()` routes through `host::retire` rather than immediately
        // re-entering the pool while `bury_lag` holds retired GPU objects.
        drop(rb2);
        let pooled_now = READBACK_POOL.lock().unwrap_or_else(|e| e.into_inner()).bytes;
        if std::env::var("VICTORY_BURY_LAG").ok().and_then(|v| v.parse::<u64>().ok()) != Some(0) {
            assert_eq!(pooled_now, 0, "unrecycled Drop must retire rather than race in-flight GPU work");
        }

        // `footprints_of` returns the exact same `Arc<Footprints>` on subsequent calls.
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32G32_FLOAT,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let fp1 = footprints_of(&host.device, &desc).expect("footprints 1");
        let fp2 = footprints_of(&host.device, &desc).expect("footprints 2");
        assert!(Arc::ptr_eq(&fp1, &fp2), "GetCopyableFootprints must hit the cache after first sight");
        assert_eq!(fp1.total, 512 << 10);
        trim_read_backs();
    }

    /// End-to-end GPU verification and 50-iteration A/B benchmark (`VICTORY_READBACK_POOL=0`
    /// vs `VICTORY_READBACK_POOL=1`) for both `texback` (`256x256` `R32G32_FLOAT` 512 KiB
    /// ocean displacement texture) and `read_backs` (`5x1` `R32G32B32A32_FLOAT` exposure
    /// metering rows).
    #[test]
    fn gpu_texback_and_read_backs_bit_exact_and_pool_benchmark() {
        use victory_formats::texture::{Dimension, Swizzle, Texture, TextureDesc};
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC,
        };
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

        let _serial = POOL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(host) = crate::host::host() else {
            return;
        };
        let adapter = adapter_label(host);

        // 1. Create 256x256 R32G32_FLOAT (512 KiB) displacement texture + 5x2 R32G32B32A32_FLOAT exposure texture on GPU.
        const W: u32 = 256;
        const H: u32 = 256;
        const DISP_PITCH: usize = (W as usize) * 8; // 2048 bytes/row (256-aligned)
        const DISP_BYTES: usize = DISP_PITCH * (H as usize); // 512 KiB
        const EXP_W: u32 = 5;
        const EXP_ROWS: usize = 2;
        const EXP_ROW_BYTES: usize = (EXP_W as usize) * 16; // 80 bytes/row
        const EXP_SRC_PITCH: usize = 256;
        const EXP_DST_PITCH: usize = 128;

        let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let make_tex = |width: u64, height: u32, format| -> ID3D12Resource {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: width,
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                ..Default::default()
            };
            let mut tex: Option<ID3D12Resource> = None;
            // SAFETY: committed GPU texture creation for test.
            unsafe {
                host.device
                    .CreateCommittedResource(&default_heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut tex)
                    .expect("test GPU texture");
            }
            tex.unwrap()
        };
        let disp_tex = make_tex(u64::from(W), H, DXGI_FORMAT_R32G32_FLOAT);
        let exp_tex = make_tex(u64::from(EXP_W), EXP_ROWS as u32, DXGI_FORMAT_R32G32B32A32_FLOAT);

        // Deterministic f32x2 displacement field + exposure metering floats.
        let mut expected_disp = vec![0u8; DISP_BYTES];
        for y in 0..H as usize {
            for x in 0..W as usize {
                let u = ((x as f32) * 0.125 - 16.0) + (y as f32) * 0.03125;
                let v = ((y as f32) * -0.25 + 8.5) - (x as f32) * 0.015625;
                let off = y * DISP_PITCH + x * 8;
                expected_disp[off..off + 4].copy_from_slice(&u.to_le_bytes());
                expected_disp[off + 4..off + 8].copy_from_slice(&v.to_le_bytes());
            }
        }
        let mut expected_exp = vec![0u8; EXP_SRC_PITCH * EXP_ROWS];
        for r in 0..EXP_ROWS {
            for c in 0..(EXP_ROW_BYTES / 4) {
                let val = (r as f32) * 10.0 + (c as f32) * 0.5 + 1.25;
                let off = r * EXP_SRC_PITCH + c * 4;
                expected_exp[off..off + 4].copy_from_slice(&val.to_le_bytes());
            }
        }

        // Upload both textures on the GPU and transition to COPY_SOURCE.
        {
            let init_list = host.new_list().expect("init list");
            let (up_disp, up_disp_ptr) = host.upload_buffer(DISP_BYTES as u64).expect("disp upload");
            let (up_exp, up_exp_ptr) = host.upload_buffer((EXP_SRC_PITCH * EXP_ROWS) as u64).expect("exp upload");
            // SAFETY: mapped upload buffers sized to exact slices; open command list.
            unsafe {
                std::ptr::copy_nonoverlapping(expected_disp.as_ptr(), up_disp_ptr, DISP_BYTES);
                std::ptr::copy_nonoverlapping(expected_exp.as_ptr(), up_exp_ptr, EXP_SRC_PITCH * EXP_ROWS);
                let disp_src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&up_disp),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R32G32_FLOAT,
                                Width: W,
                                Height: H,
                                Depth: 1,
                                RowPitch: DISP_PITCH as u32,
                            },
                        },
                    },
                };
                let disp_dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&disp_tex),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                init_list.list.CopyTextureRegion(&disp_dst, 0, 0, 0, &disp_src, None);

                let exp_src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&up_exp),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: 0,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                                Width: EXP_W,
                                Height: EXP_ROWS as u32,
                                Depth: 1,
                                RowPitch: EXP_SRC_PITCH as u32,
                            },
                        },
                    },
                };
                let exp_dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&exp_tex),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                init_list.list.CopyTextureRegion(&exp_dst, 0, 0, 0, &exp_src, None);

                let barriers = [
                    crate::host::transition(&disp_tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    crate::host::transition(&exp_tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ];
                init_list.list.ResourceBarrier(&barriers);
            }
            init_list.close();
            host.execute(&[&init_list]);
            init_list.reset();
        }

        let console_tex = Texture::new(&TextureDesc {
            dimension: Dimension::Tex2d,
            width: W,
            height: H,
            depth_or_array: 1,
            mips: 1,
            format: DXGI_FORMAT_R32G32_FLOAT.0 as u32,
            samples: 1,
            swizzle: Swizzle::SW_4KB_S,
        })
        .expect("console SW_4KB_S layout for 256x256 R32G32_FLOAT");
        let layout = console_tex.planes[0].layout.clone();
        let tiled_size = console_tex.size as usize;
        assert_eq!(tiled_size, DISP_BYTES);

        let exp_title_size = EXP_DST_PITCH * EXP_ROWS;
        let alloc_bytes = tiled_size + 4096 + exp_title_size;
        // SAFETY: committed readable/writable title memory for the duration of the test.
        let title_mem = unsafe { VirtualAlloc(std::ptr::null(), alloc_bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) }.cast::<u8>();
        assert!(!title_mem.is_null());

        const ITERS: usize = 50;
        let run_mode = |pooled: bool| -> (Vec<f64>, Vec<f64>, u64, u64) {
            let _guard = PoolModeGuard::set(pooled);
            trim_read_backs();
            let list = host.new_list().expect("bench list");
            let disp_at = title_mem as usize;
            let disp_end = disp_at + tiled_size;
            // SAFETY: within `alloc_bytes`.
            let exp_dst = unsafe { title_mem.add(tiled_size + 4096) };

            let record_once = |host_list: &crate::host::HostList| {
                let ticket = track(0xdead_beef, disp_at, disp_end);
                let back = record_texture(host, &host_list.list, &disp_tex, layout.clone(), ticket).expect("texback record");
                host_list.defer_texture_back(back);

                let exp_rb = host.read_back((EXP_SRC_PITCH * EXP_ROWS) as u64).expect("exp read_back");
                // SAFETY: open command list; `exp_tex` is in COPY_SOURCE and `exp_rb` in COPY_DEST.
                unsafe {
                    let to = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(exp_rb.resource()),
                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                                    Width: EXP_W,
                                    Height: EXP_ROWS as u32,
                                    Depth: 1,
                                    RowPitch: EXP_SRC_PITCH as u32,
                                },
                            },
                        },
                    };
                    let from = D3D12_TEXTURE_COPY_LOCATION {
                        pResource: std::mem::transmute_copy(&exp_tex),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    host_list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
                }
                host_list.defer_read_back(exp_rb, exp_dst, [EXP_ROW_BYTES, EXP_ROWS, EXP_DST_PITCH]);
            };

            // Warmup 3 iterations so steady-state pool/driver state is measured cleanly.
            for _ in 0..3 {
                record_once(&list);
                list.close();
                host.execute(&[&list]);
                list.reset();
            }

            let hits_before = POOL_HITS.load(Ordering::Relaxed);
            let made_before = POOL_MADE.load(Ordering::Relaxed);
            let mut total_samples_us = Vec::with_capacity(ITERS);
            let mut cpu_samples_us = Vec::with_capacity(ITERS);

            for iter in 0..ITERS {
                if iter == ITERS - 1 {
                    // Poison title memory before the final iteration to prove bit-exact overwrite.
                    // SAFETY: within `alloc_bytes`.
                    unsafe {
                        title_mem.write_bytes(0xcd, tiled_size);
                        exp_dst.write_bytes(0xfe, exp_title_size);
                    }
                }
                let t0 = std::time::Instant::now();
                record_once(&list);
                list.close();
                let t_rec = t0.elapsed();

                host.execute(&[&list]);

                let t_rst0 = std::time::Instant::now();
                list.reset();
                let t_rst = t_rst0.elapsed();

                total_samples_us.push(t0.elapsed().as_secs_f64() * 1e6);
                cpu_samples_us.push((t_rec + t_rst).as_secs_f64() * 1e6);
            }
            let hits = POOL_HITS.load(Ordering::Relaxed) - hits_before;
            let made = POOL_MADE.load(Ordering::Relaxed) - made_before;

            // Bit-exact verification of tiled 256x256 R32G32_FLOAT displacement map in title memory.
            // SAFETY: `tiled_size` bytes at `title_mem` were written by `texback::land`.
            let landed_tiled = unsafe { std::slice::from_raw_parts(title_mem, tiled_size) };
            let mut detiled = vec![0u8; DISP_BYTES];
            layout.detile(landed_tiled, 0, 0, &mut detiled, DISP_PITCH, DISP_BYTES).expect("detile landed output");
            assert_eq!(detiled, expected_disp, "bit-exact 256x256 R32G32_FLOAT texback mismatch (pooled={pooled})");

            // Bit-exact verification of pitched `read_backs` rows + untouched padding between rows.
            // SAFETY: `exp_title_size` bytes at `exp_dst`.
            let landed_exp = unsafe { std::slice::from_raw_parts(exp_dst, exp_title_size) };
            for r in 0..EXP_ROWS {
                let row_slice = &landed_exp[r * EXP_DST_PITCH..r * EXP_DST_PITCH + EXP_ROW_BYTES];
                assert_eq!(row_slice, &expected_exp[r * EXP_SRC_PITCH..r * EXP_SRC_PITCH + EXP_ROW_BYTES]);
                assert!(
                    landed_exp[r * EXP_DST_PITCH + EXP_ROW_BYTES..(r + 1) * EXP_DST_PITCH].iter().all(|&b| b == 0xfe),
                    "inter-row title padding must remain untouched"
                );
            }

            (total_samples_us, cpu_samples_us, hits, made)
        };

        let (mut unpooled_total, mut unpooled_cpu, unpooled_hits, unpooled_made) = run_mode(false);
        let (mut pooled_total, mut pooled_cpu, pooled_hits, pooled_made) = run_mode(true);
        trim_read_backs();

        // SAFETY: freeing test VirtualAlloc block after GPU & CPU work has settled.
        unsafe {
            assert_ne!(VirtualFree(title_mem.cast(), 0, MEM_RELEASE), 0);
        }

        assert_eq!((unpooled_hits, unpooled_made), (0, (ITERS * 2) as u64));
        assert_eq!((pooled_hits, pooled_made), ((ITERS * 2) as u64, 0));

        unpooled_total.sort_by(f64::total_cmp);
        pooled_total.sort_by(f64::total_cmp);
        unpooled_cpu.sort_by(f64::total_cmp);
        pooled_cpu.sort_by(f64::total_cmp);

        let sum_ms = |v: &[f64]| v.iter().sum::<f64>() / 1e3;
        let med_us = |v: &[f64]| v[v.len() / 2];
        let p95_us = |v: &[f64]| v[(v.len() * 95) / 100];

        println!(
            "[{adapter}] {ITERS} iterations (256x256 R32G32_FLOAT 512 KiB texback + 5x2 RGBA32F read_backs):\n  \
             VICTORY_READBACK_POOL=0: total {:.2} ms (median {:.1} us, p95 {:.1} us) | record+reset CPU total {:.2} ms (median {:.1} us)\n  \
             VICTORY_READBACK_POOL=1: total {:.2} ms (median {:.1} us, p95 {:.1} us) | record+reset CPU total {:.2} ms (median {:.1} us)\n  \
             Speedup: {:.2}x end-to-end ({:.2}x median), {:.2}x record+reset CPU ({:.2}x median)",
            sum_ms(&unpooled_total),
            med_us(&unpooled_total),
            p95_us(&unpooled_total),
            sum_ms(&unpooled_cpu),
            med_us(&unpooled_cpu),
            sum_ms(&pooled_total),
            med_us(&pooled_total),
            p95_us(&pooled_total),
            sum_ms(&pooled_cpu),
            med_us(&pooled_cpu),
            sum_ms(&unpooled_total) / sum_ms(&pooled_total),
            med_us(&unpooled_total) / med_us(&pooled_total),
            sum_ms(&unpooled_cpu) / sum_ms(&pooled_cpu),
            med_us(&unpooled_cpu) / med_us(&pooled_cpu),
        );
        assert_eq!(host.log_messages(), None);
    }

    struct CadenceOverrideGuard(u64);

    impl CadenceOverrideGuard {
        fn set(cadence: u64) -> Self {
            let prev = TEST_CADENCE_OVERRIDE.swap(cadence, Ordering::SeqCst);
            if let Some(map) = CADENCE_LAST.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                map.clear();
            }
            Self(prev)
        }
    }

    impl Drop for CadenceOverrideGuard {
        fn drop(&mut self) {
            if let Some(map) = CADENCE_LAST.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                map.clear();
            }
            TEST_CADENCE_OVERRIDE.store(self.0, Ordering::SeqCst);
        }
    }

    #[test]
    fn w2_texback_cadence_preserves_first_sight_exposure_floor_and_remap_invalidation() {
        let _serial = POOL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(parse_w2_texback_cadence(None), 0);
        assert_eq!(parse_w2_texback_cadence(Some("")), 0);
        assert_eq!(parse_w2_texback_cadence(Some("0")), 0);
        assert_eq!(parse_w2_texback_cadence(Some("off")), 0);
        assert_eq!(parse_w2_texback_cadence(Some("2")), 2);
        assert_eq!(parse_w2_texback_cadence(Some("4")), 4);
        assert_eq!(parse_w2_texback_cadence(Some("999")), 64);

        // Default `=0` and `=1` always record at `HostList::close`.
        assert_eq!(should_record_with_cadence(0, 0, 1, 512 << 10), (true, 1));
        assert_eq!(should_record_with_cadence(0, 5, 6, 512 << 10), (true, 6));
        assert_eq!(should_record_with_cadence(1, 5, 6, 512 << 10), (true, 6));

        // Submission-order landing dedupe (`keep_latest_by_key`) keeps the LAST pass per key!
        let flight_keys = vec![
            (0xA001, 0x10_0000, 0x18_0000), // idx 0: early clear/pass -> superseded by idx 2
            (0xB002, 0x20_0000, 0x24_0000), // idx 1: sole pass -> kept
            (0xA001, 0x10_0000, 0x18_0000), // idx 2: final pass in flight.order -> kept
        ];
        assert_eq!(keep_latest_by_key(&flight_keys), vec![1, 2]);

        // Cadence `=2` on a 512 KiB water map: ALL lists on active frame 0 (`stamp == prev_stamp`)
        // record (so THIN out-of-order close never drops the final pass!), frame 1 skips all lists,
        // frame 2 records all lists, frame 3 skips, frame 4 records.
        let _guard = CadenceOverrideGuard::set(2);
        let water_key = (0xA001, 0x10_0000, 0x18_0000);
        assert!(claim_cadence_key(2, 0, water_key), "first list on active frame 0 must record");
        assert!(claim_cadence_key(2, 0, water_key), "second list on active frame 0 must ALSO record");
        assert!(!claim_cadence_key(2, 1, water_key), "odd frame 1 list 1 must reuse landed bytes");
        assert!(!claim_cadence_key(2, 1, water_key), "odd frame 1 list 2 must also skip");
        assert!(claim_cadence_key(2, 2, water_key), "active frame 2 list 1 must record");
        assert!(claim_cadence_key(2, 2, water_key), "active frame 2 list 2 must ALSO record");
        assert!(!claim_cadence_key(2, 3, water_key), "frame 3 must skip");
        assert!(claim_cadence_key(2, 4, water_key), "frame 4 must record");

        // Cadence `=4` on a <= 4 KiB exposure/LUT texture records all lists on EVERY frame!
        let _guard4 = CadenceOverrideGuard::set(4);
        let exp_key = (0xB002, 0x20_0000, 0x20_1000); // exact 4096 B
        assert!(claim_cadence_key(4, 10, exp_key));
        assert!(claim_cadence_key(4, 10, exp_key), "second list on same frame must also record");
        assert!(claim_cadence_key(4, 11, exp_key), "small <= 4 KiB texture must record on next frame");
        assert!(claim_cadence_key(4, 12, exp_key), "small <= 4 KiB texture must record every frame");

        // `remapped`, `replaced`, and `released` evict the cadence stamp immediately.
        let probe_key = (0xC003, 0x30_0000, 0x31_0000); // 64 KiB
        assert!(claim_cadence_key(4, 20, probe_key));
        assert!(!claim_cadence_key(4, 21, probe_key));
        remapped(0x30_8000, 0x1000);
        assert!(claim_cadence_key(4, 21, probe_key), "remapped memory must re-record immediately");
        assert!(!claim_cadence_key(4, 22, probe_key));
        replaced(0x30_0000);
        assert!(claim_cadence_key(4, 22, probe_key), "replaced base must re-record immediately");
        assert!(!claim_cadence_key(4, 23, probe_key));
        released(0xC003);
        assert!(claim_cadence_key(4, 23, probe_key), "released owner must re-record immediately");

        // `Back::dedup_key`, `Back::is_valid`, and `keep_latest_valid_by_key` preserve
        // placed-resource owner separation and never let an invalidated ticket drop a valid one.
        let b_early = Back::test_owner_range(0x1111, 0x40_0000, 0x44_0000);
        let b_late_dead = Back::test_owner_range(0x1111, 0x40_0000, 0x44_0000);
        let b_other_owner = Back::test_owner_range(0x2222, 0x40_0000, 0x44_0000);
        assert_eq!(b_early.dedup_key(), (0x1111, 0x40_0000, 0x44_0000));
        assert_eq!(b_other_owner.dedup_key(), (0x2222, 0x40_0000, 0x44_0000));
        released(0x2222);
        assert!(b_early.is_valid());
        assert!(!b_other_owner.is_valid());
        b_late_dead.ticket.valid.store(false, Ordering::Release);
        let meta = [
            (b_early.dedup_key(), b_early.is_valid()),
            (b_late_dead.dedup_key(), b_late_dead.is_valid()),
            (b_other_owner.dedup_key(), b_other_owner.is_valid()),
        ];
        assert_eq!(keep_latest_valid_by_key(&meta), vec![0]);
    }

    struct W6OverrideGuard(u8);

    impl W6OverrideGuard {
        fn set(on: bool) -> Self {
            let prev = TEST_W6_OVERRIDE.swap(if on { 2 } else { 1 }, Ordering::SeqCst);
            Self(prev)
        }
    }

    impl Drop for W6OverrideGuard {
        fn drop(&mut self) {
            TEST_W6_OVERRIDE.store(self.0, Ordering::SeqCst);
        }
    }

    #[test]
    fn w6_mbi_classification_and_real_virtual_query_distinguish_private_from_mapped_wc_and_reserved() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE,
            MEM_RELEASE, MEM_RESERVE, MapViewOfFile, PAGE_EXECUTE, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS,
            PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOMBINE, PAGE_WRITECOPY,
            UnmapViewOfFile, VirtualAlloc, VirtualFree, VirtualProtect,
        };

        let _serial = POOL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // Pure MBI matrix grounded in `xmem.rs` (`HOST_PROTECTION = 0x1ff`) and `watch.rs`:
        // - RAGE 9 `flags=0x283, prot=0x2004` (`MEM_PRIVATE | MEM_COMMIT | PAGE_READWRITE`),
        //   two-step `MEM_RESERVE(PAGE_NOACCESS) -> MEM_COMMIT(PAGE_READWRITE)` where Windows
        //   retains `AllocationProtect == PAGE_NOACCESS` forever, `PAGE_READONLY` (`watch.rs`),
        //   and `PAGE_GUARD` (`0x100`, preserved by `xmem.rs`) MUST all be accepted.
        // - `MEM_MAPPED` (`XMemMapPhysicalPages` `MapViewOfFile3` into `0xfb1a00000` / `0xe22600000`),
        //   `MEM_IMAGE`, uncommitted `MEM_RESERVE`, `PAGE_NOACCESS`, execute-only `PAGE_EXECUTE`,
        //   and `PAGE_WRITECOMBINE` / `PAGE_NOCACHE` MUST all be rejected.
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE, PAGE_READWRITE));
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE, PAGE_NOACCESS));
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_READONLY, PAGE_READWRITE));
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_READONLY, PAGE_NOACCESS));
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE | PAGE_GUARD, PAGE_READWRITE));
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_READWRITE | PAGE_GUARD, PAGE_NOACCESS));
        assert!(is_cpu_readable_mbi(
            MEM_COMMIT,
            MEM_PRIVATE,
            PAGE_READONLY | PAGE_GUARD,
            PAGE_READWRITE | PAGE_GUARD,
        ));
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_WRITECOPY, PAGE_WRITECOPY));
        assert!(is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_EXECUTE_READ, PAGE_NOACCESS));
        assert!(is_cpu_readable_mbi(
            MEM_COMMIT,
            MEM_PRIVATE,
            PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY,
        ));
        assert!(!is_cpu_readable_mbi(MEM_COMMIT, MEM_MAPPED, PAGE_READWRITE, PAGE_READWRITE));
        assert!(!is_cpu_readable_mbi(MEM_COMMIT, MEM_IMAGE, PAGE_READONLY, PAGE_READONLY));
        assert!(!is_cpu_readable_mbi(MEM_RESERVE, MEM_PRIVATE, 0, PAGE_NOACCESS));
        assert!(!is_cpu_readable_mbi(MEM_RESERVE, MEM_PRIVATE, 0, PAGE_READWRITE));
        assert!(!is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, 0, PAGE_READWRITE));
        assert!(!is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_NOACCESS, PAGE_READWRITE));
        assert!(!is_cpu_readable_mbi(
            MEM_COMMIT,
            MEM_PRIVATE,
            PAGE_NOACCESS | PAGE_GUARD,
            PAGE_READWRITE,
        ));
        assert!(!is_cpu_readable_mbi(MEM_COMMIT, MEM_PRIVATE, PAGE_EXECUTE, PAGE_EXECUTE));
        assert!(!is_cpu_readable_mbi(
            MEM_COMMIT,
            MEM_PRIVATE,
            PAGE_READWRITE | PAGE_WRITECOMBINE,
            PAGE_READWRITE,
        ));
        assert!(!is_cpu_readable_mbi(
            MEM_COMMIT,
            MEM_PRIVATE,
            PAGE_READWRITE | PAGE_NOCACHE,
            PAGE_READWRITE,
        ));
        assert!(!is_cpu_readable_mbi(
            MEM_COMMIT,
            MEM_PRIVATE,
            PAGE_READWRITE,
            PAGE_READWRITE | PAGE_WRITECOMBINE,
        ));

        const PAGE: usize = 4096;

        // 1. Committed MEM_PRIVATE PAGE_READWRITE (mirrors `0xfa8200000`/`0xfafa00000` cached `0x283` pools).
        // SAFETY: self-contained 4 KiB process VirtualAlloc released before test exit.
        let priv_rw = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) };
        assert!(!priv_rw.is_null());
        assert!(is_cpu_readable_guest_range(priv_rw as usize, PAGE));
        assert!(MEM_KIND_CACHE_USED.load(Ordering::Relaxed));
        // Second call within same frame hits `MEM_KIND_CACHE`, and `remapped` + `frame::test_advance` evict cleanly.
        assert!(is_cpu_readable_guest_range(priv_rw as usize, PAGE));
        remapped(priv_rw as usize, PAGE);
        assert!(is_cpu_readable_guest_range(priv_rw as usize, PAGE));
        crate::frame::test_advance();
        assert!(is_cpu_readable_guest_range(priv_rw as usize, PAGE));

        // 2. Two-step `MEM_RESERVE(PAGE_NOACCESS) -> MEM_COMMIT(PAGE_READWRITE)` across 2 pages (`8 KiB`):
        //    Windows keeps `mbi.AllocationProtect == PAGE_NOACCESS` permanently after `MEM_COMMIT`,
        //    and subsequent `VirtualProtect` transitions (`PAGE_READONLY`, `PAGE_READWRITE | PAGE_GUARD`,
        //    `PAGE_NOACCESS`) verify both multi-region walking and non-sticky transient `PAGE_NOACCESS`.
        // SAFETY: self-contained 8 KiB VirtualAlloc reserve -> commit -> protect -> release.
        let reserved = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!reserved.is_null());
        assert!(!is_cpu_readable_guest_range(reserved as usize, 2 * PAGE));
        // SAFETY: committing the 8 KiB reservation we own.
        let committed = unsafe { VirtualAlloc(reserved, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE) };
        assert_eq!(committed, reserved);
        assert!(is_cpu_readable_guest_range(reserved as usize, 2 * PAGE));

        // SAFETY: `reserved` owns `2 * PAGE` committed bytes, so `+PAGE` is in-bounds.
        let second_page = unsafe { reserved.cast::<u8>().add(PAGE).cast() };
        let mut old_protect = 0u32;
        // Split into two distinct MBI regions: `[PAGE_READONLY]` + `[PAGE_READWRITE | PAGE_GUARD]`.
        // SAFETY: changing page protections on our own 8 KiB private allocation.
        unsafe {
            assert_ne!(VirtualProtect(reserved, PAGE, PAGE_READONLY, &mut old_protect), 0);
            assert_ne!(VirtualProtect(second_page, PAGE, PAGE_READWRITE | PAGE_GUARD, &mut old_protect), 0);
        }
        remapped(reserved as usize, 0);
        assert!(is_cpu_readable_guest_range(reserved as usize, PAGE));
        assert!(is_cpu_readable_guest_range(second_page as usize, PAGE));
        remapped(reserved as usize, 2 * PAGE);
        assert!(is_cpu_readable_guest_range(reserved as usize, 2 * PAGE));

        // Setting the second page to `PAGE_NOACCESS` must reject both that page and the 2-page span,
        // without caching `false` once `PAGE_READWRITE` is restored in the same frame.
        // SAFETY: toggling `PAGE_NOACCESS` -> `PAGE_READWRITE` on our own private allocation.
        unsafe {
            assert_ne!(VirtualProtect(second_page, PAGE, PAGE_NOACCESS, &mut old_protect), 0);
        }
        remapped(second_page as usize, 0);
        assert!(!is_cpu_readable_guest_range(second_page as usize, PAGE));
        assert!(!is_cpu_readable_guest_range(reserved as usize, 2 * PAGE));
        // SAFETY: restoring `PAGE_READWRITE` on both pages before release.
        unsafe {
            assert_ne!(VirtualProtect(second_page, PAGE, PAGE_READWRITE, &mut old_protect), 0);
            assert_ne!(VirtualProtect(reserved, PAGE, PAGE_READWRITE, &mut old_protect), 0);
        }
        assert!(is_cpu_readable_guest_range(second_page as usize, PAGE));
        assert!(is_cpu_readable_guest_range(reserved as usize, 2 * PAGE));

        // 3. Write-combined MEM_PRIVATE must be rejected when Windows retains `PAGE_WRITECOMBINE`.
        // SAFETY: self-contained 4 KiB VirtualAlloc released below.
        let wc_priv = unsafe {
            VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE | PAGE_WRITECOMBINE)
        };
        assert!(!wc_priv.is_null());
        assert!(!is_cpu_readable_guest_range(wc_priv as usize, PAGE));

        // 4. `MEM_MAPPED` view (mirrors `XMemMapPhysicalPages` into `0xfb1a00000` RT aliasing / `0xe22600000` pools),
        //    including multi-page span queries overlapping a smaller cached `MEM_MAPPED` view.
        // SAFETY: anonymous pagefile-backed section mapped and unmapped within test scope.
        let section = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, PAGE as u32, std::ptr::null())
        };
        assert!(!section.is_null());
        // SAFETY: mapping 1 page from our own `section`.
        let view = unsafe { MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGE) };
        assert!(!view.Value.is_null());
        assert!(!is_cpu_readable_guest_range(view.Value as usize, PAGE));
        assert!(!is_cpu_readable_guest_range(view.Value as usize, 2 * PAGE));

        // 5. `MEM_KIND_CACHE_USED == false` zero-overhead fast path + `len == 0` (`remapped(at, 0)`) eviction.
        {
            let mut cache = MEM_KIND_CACHE.write().unwrap_or_else(|e| e.into_inner());
            cache.0 = crate::frame::current();
            cache.1.clear();
            cache.1.push((0xDEAD_0000, 0xDEAD_2000, true));
        }
        MEM_KIND_CACHE_USED.store(false, Ordering::Relaxed);
        replaced(0xDEAD_0000);
        remapped(0xDEAD_0000, 0x2000);
        remapped(0xDEAD_0000, 0);
        assert_eq!(
            MEM_KIND_CACHE.read().unwrap_or_else(|e| e.into_inner()).1.len(),
            1,
            "evict_mem_kind_cache must short-circuit without locking when MEM_KIND_CACHE_USED is false"
        );

        {
            let mut cache = MEM_KIND_CACHE.write().unwrap_or_else(|e| e.into_inner());
            cache.0 = crate::frame::current();
            cache.1.clear();
            cache.1.push((0xBEEF_0000, 0xBEEF_1000, true));
            cache.1.push((0xCAFE_0000, 0xCAFE_1000, false));
        }
        MEM_KIND_CACHE_USED.store(true, Ordering::Relaxed);
        // `len == 0` at exact region start (`at == s`) and interior (`s < at < e`) must both evict.
        remapped(0xBEEF_0000, 0);
        assert_eq!(
            MEM_KIND_CACHE.read().unwrap_or_else(|e| e.into_inner()).1,
            vec![(0xCAFE_0000, 0xCAFE_1000, false)]
        );
        assert!(MEM_KIND_CACHE_USED.load(Ordering::Relaxed));
        remapped(0xCAFE_0800, 0);
        assert!(MEM_KIND_CACHE.read().unwrap_or_else(|e| e.into_inner()).1.is_empty());
        assert!(
            !MEM_KIND_CACHE_USED.load(Ordering::Relaxed),
            "emptying MEM_KIND_CACHE must reset MEM_KIND_CACHE_USED to false"
        );

        // SAFETY: freeing all test allocations in reverse order.
        unsafe {
            assert_ne!(UnmapViewOfFile(view), 0);
            assert_ne!(CloseHandle(section), 0);
            assert_ne!(VirtualFree(wc_priv, 0, MEM_RELEASE), 0);
            assert_ne!(VirtualFree(reserved, 0, MEM_RELEASE), 0);
            assert_ne!(VirtualFree(priv_rw, 0, MEM_RELEASE), 0);
        }
        assert!(!is_cpu_readable_guest_range(0, PAGE));
    }

    #[test]
    fn w6_water_readback_default_off_ab_toggle_and_intra_frame_dedup() {
        let _serial = POOL_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

        // Default `=0` when env var is unset (verified only when not overridden in runner env).
        if std::env::var_os("VICTORY_W6_WATER_READBACK").is_none() && std::env::var_os("VICTORY_AB").is_none() {
            assert!(!w6_water_readback(), "VICTORY_W6_WATER_READBACK must default to OFF (0)");
        }

        // `0 -> 1 -> 0` live toggle leaves zero stale state in `should_record` / `land_many_refs`.
        {
            let _off = W6OverrideGuard::set(false);
            assert!(!w6_water_readback());
            let _on = W6OverrideGuard::set(true);
            assert!(w6_water_readback());
        }
        {
            let _off = W6OverrideGuard::set(false);
            assert!(!w6_water_readback());
        }

        // Out-of-order `THIN` closes in the same frame never drop a later pass at `should_record`
        // when `VICTORY_W2_TEXBACK_CADENCE=0`, and landing in submission order (`flight.order`)
        // under `VICTORY_W6_WATER_READBACK=1` keeps ONLY the final valid write per `(owner, at, end)`
        // without letting an invalidated ticket drop an earlier valid write.
        let _cadence_off = CadenceOverrideGuard::set(0);
        let _w6_on = W6OverrideGuard::set(true);

        let b_early = Back::test_owner_range(0xA100, 0x10_0000, 0x14_0000);
        let b_mid = Back::test_owner_range(0xA100, 0x10_0000, 0x14_0000);
        let b_late_dead = Back::test_owner_range(0xA100, 0x10_0000, 0x14_0000);
        let b_alias_owner = Back::test_owner_range(0xB200, 0x10_0000, 0x14_0000);
        b_late_dead.ticket.valid.store(false, Ordering::Release);

        let meta = [
            (b_early.dedup_key(), b_early.is_valid()),
            (b_mid.dedup_key(), b_mid.is_valid()),
            (b_late_dead.dedup_key(), b_late_dead.is_valid()),
            (b_alias_owner.dedup_key(), b_alias_owner.is_valid()),
        ];
        // Keeps index 1 (`b_mid`, last valid for `0xA100`) and index 3 (`b_alias_owner`).
        assert_eq!(keep_latest_valid_by_key(&meta), vec![1, 3]);

        // Exercise `land_many_refs` with invalidated entries only (zero title memory touched).
        b_early.ticket.valid.store(false, Ordering::Release);
        b_mid.ticket.valid.store(false, Ordering::Release);
        b_alias_owner.ticket.valid.store(false, Ordering::Release);
        let dedup_before = W6_DEDUP_SKIPPED.load(Ordering::Relaxed);
        land_many_refs(&[&b_early, &b_mid, &b_late_dead, &b_alias_owner]);
        assert_eq!(
            W6_DEDUP_SKIPPED.load(Ordering::Relaxed),
            dedup_before,
            "all-invalid batch must skip without landing"
        );
    }
}
