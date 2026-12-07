//! What holds the process's memory, said in the log every five seconds, in
//! every build.
//!
//! `copystat`'s memory lines (diagnostics builds) sort the process's memory
//! by what the layer's own counters say. This looks at the address space
//! itself (a walk with `VirtualQuery`) and splits the committed pages by
//! what they are:
//!
//! - private pages and pages of sections at console addresses (below 1 TiB:
//!   the title's own heaps and its page views, as `copystat`'s memory map
//!   takes them);
//! - private and mapped pages at host addresses (the layer's heap, thread
//!   stacks, the card's driver, our mapped files, DirectStorage's views);
//! - images (the title's executable, its libraries, the system's).
//!
//! Beside them the counters of what the layer holds in its own memory that
//! need no lock to read (translated shaders, shader containers, the pipeline
//! library's file, host copies of title memory, texture staging, upload
//! buffers held by lists, `XMemAlloc` blocks), which only the code that makes
//! them can say.
//!
//! The line is `process memory:`. What the system counts as private and the
//! census does not find at console addresses or in our counters is "unnamed"
//! there; the process heaps' retained free blocks can be asked for with
//! `VICTORY_PROCESS_HEAPS=1` (it walks the process heaps, which takes their
//! locks: off by default). The walk runs on a thread of its own, so a slow
//! one holds up no frame; `VICTORY_PROCESS_MEMORY=0` leaves the line out.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// Console addresses lie below this; everything the host allocates, above.
const HOST: usize = 1 << 40;
/// The regions at host addresses named in the line, largest first.
const BIGGEST: usize = 4;

/// Blocks of the title's general allocator that are alive (`XMemAlloc`
/// without a hook of the title's own: the layer's heap), and their bytes.
static HEAP_BLOCKS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Physical-memory sections made (`XMemAllocatePhysicalPages`), and the
/// bytes they reserve; their committed part is in the census.
static SECTIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// An `XMemAlloc` block of `size` bytes was made (`made`) or freed.
pub fn heap_block(size: usize, made: bool) {
    if made {
        HEAP_BLOCKS[0].fetch_add(1, Relaxed);
        HEAP_BLOCKS[1].fetch_add(size as u64, Relaxed);
    } else {
        HEAP_BLOCKS[0].fetch_sub(1, Relaxed);
        HEAP_BLOCKS[1].fetch_sub(size as u64, Relaxed);
    }
}

/// Total live bytes allocated through the title's `XMemAlloc` heap path.
pub fn heap_bytes() -> u64 {
    HEAP_BLOCKS[1].load(Relaxed)
}

/// A section of physical pages of `bytes` bytes was made.
pub fn section_made(bytes: u64) {
    SECTIONS[0].fetch_add(1, Relaxed);
    SECTIONS[1].fetch_add(bytes, Relaxed);
}

/// What a committed region of the address space is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Private,
    Mapped,
    Image,
}

/// A committed region.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Region {
    pub(crate) base: usize,
    pub(crate) size: u64,
    pub(crate) kind: Kind,
}

/// The committed bytes of the address space by owner.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Census {
    pub(crate) regions: u64,
    /// Private pages at console addresses, and at host addresses.
    pub(crate) private: [u64; 2],
    /// Pages of sections (or files) at console addresses, and at host ones.
    pub(crate) mapped: [u64; 2],
    pub(crate) image: u64,
    /// The largest regions at host addresses: address, bytes, kind.
    pub(crate) biggest: Vec<(usize, u64, Kind)>,
    /// Histogram of host-address (`>= HOST`) `MEM_PRIVATE` regions:
    /// `[<64K, 64K..1M, 1M..16M, >=16M]` as `(count, bytes)`.
    pub(crate) host_private_buckets: [(u64, u64); 4],
}

/// Sorts committed `regions` by owner; `in_title` says whether an address
/// is the title's (a console address).
pub(crate) fn tally(regions: impl IntoIterator<Item = Region>, in_title: impl Fn(usize) -> bool) -> Census {
    let mut c = Census::default();
    for r in regions {
        c.regions += 1;
        let title = r.kind != Kind::Image && in_title(r.base);
        match (r.kind, title) {
            (Kind::Private, true) => c.private[0] += r.size,
            (Kind::Private, false) => {
                c.private[1] += r.size;
                let idx = if r.size < (64 << 10) {
                    0
                } else if r.size < (1 << 20) {
                    1
                } else if r.size < (16 << 20) {
                    2
                } else {
                    3
                };
                c.host_private_buckets[idx].0 += 1;
                c.host_private_buckets[idx].1 += r.size;
            }
            (Kind::Mapped, true) => c.mapped[0] += r.size,
            (Kind::Mapped, false) => c.mapped[1] += r.size,
            (Kind::Image, _) => c.image += r.size,
        }
        if !title && r.kind != Kind::Image {
            let at = c.biggest.partition_point(|&(_, b, _)| b >= r.size);
            if at < BIGGEST {
                c.biggest.insert(at, (r.base, r.size, r.kind));
                c.biggest.truncate(BIGGEST);
            }
        }
    }
    c
}

/// Pure throttle predicate for `procmem::line()` under `VICTORY_B2_STALL_FIX=1`:
/// stock runs every 5 s; when `b2_fix` is ON, throttles to 30 s (or 60 s after any walk > 50 ms).
pub(crate) fn procmem_should_walk(elapsed_ms: u64, prev_walk_ms: u64, b2_fix: bool) -> bool {
    if !b2_fix {
        return true;
    }
    let min_interval_ms = if prev_walk_ms > 50 { 60_000 } else { 30_000 };
    elapsed_ms >= min_interval_ms
}

/// The committed regions of this process, by a walk over the address space.
fn committed_regions() -> Vec<Region> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    let b2_fix = crate::host::sweeper::b2_stall_fix();
    let started = b2_fix.then(std::time::Instant::now);
    const MAX_QUERIES_B2: u32 = 16_384;
    const MAX_WALK_MS_B2: u128 = 250;
    let mut queries = 0u32;
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        if b2_fix {
            if queries >= MAX_QUERIES_B2
                || started.is_some_and(|t| t.elapsed().as_millis() >= MAX_WALK_MS_B2)
            {
                break;
            }
            if queries > 0 && queries.is_multiple_of(256) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            } else if queries > 0 && queries.is_multiple_of(64) {
                std::thread::yield_now();
            }
        }
        // SAFETY: plain data the call fills in; it reads the address space's
        // bookkeeping, not the memory at `at`.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let read = unsafe { VirtualQuery(at as *const _, &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        queries = queries.saturating_add(1);
        if read == 0 || info.RegionSize == 0 {
            break;
        }
        if info.State == MEM_COMMIT {
            let kind = match info.Type {
                MEM_PRIVATE => Some(Kind::Private),
                MEM_MAPPED => Some(Kind::Mapped),
                MEM_IMAGE => Some(Kind::Image),
                _ => None,
            };
            if let Some(kind) = kind {
                out.push(Region { base: info.BaseAddress as usize, size: info.RegionSize as u64, kind });
            }
        }
        match (info.BaseAddress as usize).checked_add(info.RegionSize) {
            Some(next) if next > at => at = next,
            _ => break,
        }
    }
    out
}

/// The process's memory in bytes: in physical memory, and committed
/// (private bytes).
pub(crate) fn process_memory() -> (u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    (c.WorkingSetSize as u64, c.PagefileUsage as u64)
}

/// The PC's memory in bytes: physical memory free, and what is left to
/// commit.
pub(crate) fn system_memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullAvailPageFile)
}

/// What the process heaps hold: bytes allocated and bytes committed
/// (the difference is free but kept), and how many heaps.
fn heaps() -> (u64, u64, usize) {
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HEAP_SUMMARY, HeapSummary};
    // SAFETY: plain queries; the handle array is sized by the first call
    // (and some room for heaps made since).
    unsafe {
        let n = GetProcessHeaps(0, std::ptr::null_mut()) as usize;
        let mut handles = vec![std::ptr::null_mut(); n + 8];
        let n = (GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) as usize).min(handles.len());
        let (mut allocated, mut committed) = (0u64, 0u64);
        for &h in &handles[..n] {
            let mut s: HEAP_SUMMARY = std::mem::zeroed();
            s.cb = size_of::<HEAP_SUMMARY>() as u32;
            if HeapSummary(h, 0, &mut s) != 0 {
                allocated += s.cbAllocated as u64;
                committed += s.cbCommitted as u64;
            }
        }
        (allocated, committed, n)
    }
}

/// Whether the line is made (`VICTORY_PROCESS_MEMORY=0`: not).
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PROCESS_MEMORY").is_none_or(|v| v != "0"))
}

/// `VICTORY_RAM_DIET=1` (off by default): reclaims idle read-only (>= 256 KiB)
/// `CardCpu::Private` mirrors after 5 s, skips unused FSR 3 interpolation swap chain
/// when `VICTORY_FRAMEGEN_X=0`, and compacts NT process heaps on the background memory
/// thread when free physical RAM drops below 6 GiB without flushing hot D3D12 L0/UPLOAD pages.
pub(crate) fn ram_diet() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_RAM_DIET").is_some_and(|v| v == "1");
        if on {
            tracing::info!("memory: RAM diet enabled (VICTORY_RAM_DIET=1: 5s >=256K mirror reclaim, idle FG skip, NT heap compact <6 GiB)");
        }
        on
    })
}

fn ram_audit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RAM_AUDIT").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
fn soft_trim_working_set_and_heaps() -> usize {
    use windows_sys::Win32::System::Memory::{GetProcessHeaps, HeapCompact};
    let mut compacted = 0usize;
    // SAFETY: compacting own process NT heaps only (coalescing free heap segments without
    // calling SetProcessWorkingSetSizeEx(MAX, MAX), which would evict D3D12 UPLOAD/L0 pages).
    unsafe {
        let n = GetProcessHeaps(0, std::ptr::null_mut()) as usize;
        let mut handles = vec![std::ptr::null_mut(); n + 8];
        let n = (GetProcessHeaps(handles.len() as u32, handles.as_mut_ptr()) as usize).min(handles.len());
        for &h in &handles[..n] {
            if !h.is_null() && HeapCompact(h, 0) != 0 {
                compacted += 1;
            }
        }
    }
    compacted
}

static LAST_WALK_MS: AtomicU64 = AtomicU64::new(0);
static LAST_WALK_DURATION_MS: AtomicU64 = AtomicU64::new(0);

/// Starts the line on a thread of its own; called with the frame-rate
/// line's five-second part. A walk still running when the next is due is
/// not doubled.
pub(crate) fn line() {
    static WALKING: AtomicBool = AtomicBool::new(false);
    if !on() {
        return;
    }
    let b2_fix = crate::host::sweeper::b2_stall_fix();
    if b2_fix {
        let now = crate::host::coarse_ms().max(1);
        let last = LAST_WALK_MS.load(Relaxed);
        let prev_dur = LAST_WALK_DURATION_MS.load(Relaxed);
        if last != 0 && !procmem_should_walk(now.saturating_sub(last), prev_dur, true) {
            return;
        }
    }
    if WALKING.swap(true, Relaxed) {
        return;
    }
    let started = std::thread::Builder::new().name("victory-process-memory".into()).spawn(move || {
        if b2_fix {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            };
            // SAFETY: lowers priority of this own diagnostic background thread.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        }
        let t0 = std::time::Instant::now();
        log();
        if b2_fix {
            LAST_WALK_DURATION_MS.store(t0.elapsed().as_millis() as u64, Relaxed);
            LAST_WALK_MS.store(crate::host::coarse_ms().max(1), Relaxed);
        }
        WALKING.store(false, Relaxed);
    });
    if started.is_err() {
        WALKING.store(false, Relaxed);
    }
}

fn log() {
    static N: AtomicU64 = AtomicU64::new(0);
    let started = std::time::Instant::now();
    let (working, private) = process_memory();
    let census = tally(committed_regions(), |at| at < HOST);
    let walked = started.elapsed();
    let mb = |b: u64| b >> 20;
    let (free, _) = system_memory();
    let [shaders, shader_bytes, translated, translated_bytes, library, saved, trimmed] = crate::pipeline::kept();
    let copies = crate::shadow::live_copies();
    let reclaimed_mirrors = (
        crate::shadow::RECLAIMED_MIRROR_COUNT.load(Relaxed),
        crate::shadow::RECLAIMED_MIRROR_BYTES.load(Relaxed),
        crate::shadow::PRIVATE_CPU_BYTES.load(Relaxed),
    );
    let staging = crate::texture::live_staging_bytes();
    let [lists_held, lists_held_bytes] = [crate::host::ALIVE[6].load(Relaxed), crate::host::ALIVE[7].load(Relaxed)];
    let heap = [HEAP_BLOCKS[0].load(Relaxed), HEAP_BLOCKS[1].load(Relaxed)];
    let sections = [SECTIONS[0].load(Relaxed), SECTIONS[1].load(Relaxed)];
    // The pipeline library's file is mapped: file pages, not commit.
    let mapped_other = census.mapped[1].saturating_sub(library);
    // Ours, in the process's own private commit. Note: `census.mapped[0]` is
    // `MEM_MAPPED` (XMem pagefile sections), not `MEM_PRIVATE` (`PagefileUsage`).
    let ours = shader_bytes + translated_bytes + reclaimed_mirrors.2 + heap[1];
    let found = census.private[0] + ours;
    let seen = census.private[0] + census.private[1] + census.mapped[0] + mapped_other;
    let tex_discarded = crate::discarded_texture_ram_stats();
    let b = census.host_private_buckets;
    #[cfg(windows)]
    if ram_diet() && free < (6u64 << 30) {
        static LAST_TRIM_MS: AtomicU64 = AtomicU64::new(0);
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let now_ms = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
        let prev_ms = LAST_TRIM_MS.load(Relaxed);
        if prev_ms == 0 || now_ms.saturating_sub(prev_ms) >= 20_000 {
            LAST_TRIM_MS.store(now_ms.max(1), Relaxed);
            let compacted = soft_trim_working_set_and_heaps();
            let (ws_after, _) = process_memory();
            let (free_after, _) = system_memory();
            tracing::info!(
                ws_before_mb = mb(working),
                ws_after_mb = mb(ws_after),
                free_before_mb = mb(free),
                free_after_mb = mb(free_after),
                heaps_compacted = compacted,
                "ram_diet: soft working-set + NT heap trim completed"
            );
        }
    }
    let heaps = if ram_audit() || std::env::var_os("VICTORY_PROCESS_HEAPS").is_some_and(|v| v != "0") {
        let (allocated, committed, n) = heaps();
        let unnamed_total = private.saturating_sub(found);
        let nt_heap_outside_xmem = committed.saturating_sub(heap[1]);
        let wddm_and_driver_est = unnamed_total.saturating_sub(nt_heap_outside_xmem);
        format!(
            "; the process's {n} heaps hold {} MB in blocks and {} MB committed ({} MB free but kept; est WDDM/D3D12+driver private={} MB)",
            mb(allocated),
            mb(committed),
            mb(committed.saturating_sub(allocated)),
            mb(wddm_and_driver_est)
        )
    } else {
        String::new()
    };
    let biggest: Vec<String> = census
        .biggest
        .iter()
        .map(|&(at, b, k)| format!("{at:#x} {} MB {}", mb(b), if k == Kind::Private { "private" } else { "mapped" }))
        .collect();
    tracing::info!(
        n = N.fetch_add(1, Relaxed) + 1,
        "process memory: {} MB private by the system ({} MB in memory), {} MB committed found by address in {} regions \
         ({} ms): at console addresses (the title's own) {} MB private and {} MB mapped ({} sections made, {} MB \
         reserved), at host addresses {} MB private [<64K: {} / {} MB, 64K-1M: {} / {} MB, 1M-16M: {} / {} MB, >=16M: {} / {} MB] \
         and {} MB mapped (without the pipeline library's file, {} MB), images {} MB; the PC has {} MB free | held by us, in the process: shader \
         containers {} ({} MB), translated shaders {} ({} MB host code), host copies of title memory {} ({} MB; \
         VRAM-only mirrors decommitted: {} / {} MB, private CPU mirrors committed: {} MB), XMem texture RAM discarded: {} / {} MB (gates={:?} xmem={:?}), XMem \
         heap blocks {} ({} MB); the pipeline library file {} MB, last save {} MB, {} MB let go from memory | in the \
         PC's memory shared with the card: staging of textures {} MB, upload buffers held by lists {} ({} MB) | named \
         {} MB, unnamed {} MB of the private bytes; largest at host addresses: {}{heaps}",
        mb(private),
        mb(working),
        mb(seen),
        census.regions,
        walked.as_millis(),
        mb(census.private[0]),
        mb(census.mapped[0]),
        sections[0],
        mb(sections[1]),
        mb(census.private[1]),
        b[0].0, mb(b[0].1),
        b[1].0, mb(b[1].1),
        b[2].0, mb(b[2].1),
        b[3].0, mb(b[3].1),
        mb(mapped_other),
        mb(library),
        mb(census.image),
        mb(free),
        shaders,
        mb(shader_bytes),
        translated,
        mb(translated_bytes),
        copies[0],
        mb(copies[1]),
        reclaimed_mirrors.0,
        mb(reclaimed_mirrors.1),
        mb(reclaimed_mirrors.2),
        tex_discarded.0,
        mb(tex_discarded.1),
        tex_discarded.2,
        crate::discard_xmem_sub_stats(),
        heap[0],
        mb(heap[1]),
        mb(library),
        mb(saved),
        mb(trimmed),
        mb(staging),
        lists_held,
        mb(lists_held_bytes),
        mb(found),
        mb(private.saturating_sub(found)),
        if biggest.is_empty() { "none".to_owned() } else { biggest.join(", ") },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn region(base: usize, size: u64, kind: Kind) -> Region {
        Region { base, size, kind }
    }

    #[test]
    fn regions_are_sorted_by_owner() {
        let title = |at: usize| (0x1000..0x9000).contains(&at);
        let c = tally(
            [
                region(0x1000, 10, Kind::Private),
                region(0x2000, 20, Kind::Mapped),
                region(0x10000, 30, Kind::Private),
                region(0x20000, 40, Kind::Mapped),
                region(0x30000, 50, Kind::Image),
                region(0x4000, 60, Kind::Image),
            ],
            title,
        );
        assert_eq!(c.private, [10, 30]);
        assert_eq!(c.mapped, [20, 40]);
        assert_eq!(c.image, 110, "an image is an image wherever it lies");
        assert_eq!(c.regions, 6);
    }

    #[test]
    fn the_largest_regions_at_host_addresses_are_named_in_order() {
        let c = tally((0..10).map(|i| region(0x10_0000 + i * 0x1000, (i as u64 % 5) * 7 + 1, Kind::Private)), |_| false);
        let sizes: Vec<u64> = c.biggest.iter().map(|b| b.1).collect();
        assert_eq!(sizes.len(), BIGGEST);
        assert!(sizes.windows(2).all(|w| w[0] >= w[1]), "{sizes:?}");
        assert_eq!(sizes[0], 29);
        let inside = tally([region(0x10, 1 << 30, Kind::Private)], |_| true);
        assert!(inside.biggest.is_empty(), "the title's own are not asked about");
    }

    #[test]
    fn a_walk_of_this_process_finds_what_it_holds() {
        let big = vec![1u8; 64 << 20];
        let c = tally(committed_regions(), |_| false);
        assert!(c.private[1] >= 64 << 20, "{} MB private", c.private[1] >> 20);
        assert!(c.image > 0);
        assert!(c.regions > 10);
        drop(big);
    }

    #[test]
    fn b2_procmem_throttle_cadence_and_backoff() {
        // Default OFF: always walks immediately (stock 5 s cadence).
        assert!(procmem_should_walk(5_000, 0, false));
        assert!(procmem_should_walk(5_000, 1_710, false));
        // B2 ON: 30 s cadence when previous walk <= 50 ms, 60 s backoff when > 50 ms.
        assert!(!procmem_should_walk(29_999, 20, true));
        assert!(procmem_should_walk(30_000, 20, true));
        assert!(!procmem_should_walk(59_999, 120, true));
        assert!(procmem_should_walk(60_000, 120, true));
    }
}