//! Host-memory admission for speculative texture work and reusable upload storage.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
/// Strict dedicated VRAM soft cap for 8 GB GPUs (6.8 GiB = 6963.2 MiB) to leave
/// headroom for WDDM/DWM, render targets, and DLSS scratch without PCIe thrashing.
pub(crate) const DEFAULT_VRAM_SOFT_CAP_BYTES: u64 = 6963 * MIB;
const DEFAULT_VRAM_CRITICAL_BYTES: u64 = 7372 * MIB;
static PRESSURED: AtomicBool = AtomicBool::new(false);
static HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);
static VRAM_DEMOTIONS: AtomicU64 = AtomicU64::new(0);
static VRAM_MIP_CLAMPS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn memory_status() -> Option<MEMORYSTATUSEX> {
    // SAFETY: the API initializes the fields of a correctly sized structure.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) } != 0;
    // The free RAM the memory bench tells (`crate::host::FREE_RAM_SAID`).
    #[cfg(test)]
    if let Some(said) = crate::host::FREE_RAM_SAID
        .load(Ordering::Relaxed)
        .checked_sub(1)
    {
        status.ullAvailPhys = said;
    }
    ok.then_some(status)
}

/// What is left to commit, as the layer's decisions count it: what is left
/// under the system's commit limit now, plus what its pagefiles may still
/// grow by ([`commit_growth`]).
pub(crate) fn available_commit(status: &MEMORYSTATUSEX) -> u64 {
    status.ullAvailPageFile.saturating_add(commit_growth(status))
}

/// How much more the system's commit limit can grow: Windows grows a
/// system-managed pagefile (the default) when commit reaches the limit, up to
/// three times the RAM (at least 4 GB) and an eighth of its volume, and a
/// custom one up to its maximum. Counting only the limit of the moment, the
/// layer declared "host memory pressure" with 0.9 GB left to commit while 23
/// GB of RAM was free (RTX 5070 Ti PC, 61.6 GB RAM, a 7.9 GB system-managed
/// pagefile that Windows grew to 13 GB in the same run), and then held
/// texture uploads to 16 MB a frame (textures late) and swept
/// every 1.5 s (stutter). What a pagefile can still grow by is also held to
/// the free space of its volume, less 8 GB. Read from `HKLM\SYSTEM\
/// CurrentControlSet\Control\Session Manager\Memory Management\PagingFiles`;
/// the free space is looked at again every 5 s.
/// `VICTORY_COMMIT_GROWTH=0`: the limit of the moment alone, as before.
fn commit_growth(status: &MEMORYSTATUSEX) -> u64 {
    static OFF: OnceLock<bool> = OnceLock::new();
    if *OFF.get_or_init(|| std::env::var_os("VICTORY_COMMIT_GROWTH").is_some_and(|v| v == "0")) {
        return 0;
    }
    static FILES: OnceLock<Vec<Pagefile>> = OnceLock::new();
    let files = FILES.get_or_init(|| {
        let files = pagefiles();
        let said: Vec<String> = files
            .iter()
            .map(|f| match f.max_mb {
                Some(mb) => format!("{} up to {mb} MB", f.root),
                None => format!("{} system-managed", f.root),
            })
            .collect();
        tracing::info!(
            pagefiles = ?said,
            commit_limit_mib = status.ullTotalPageFile >> 20,
            "pagefiles: commit can grow beyond the limit of the moment (VICTORY_COMMIT_GROWTH=0: not counted)"
        );
        files
    });
    if files.is_empty() {
        return 0;
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static GROWTH: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    let next = NEXT.load(Ordering::Relaxed);
    if now >= next && NEXT.compare_exchange(next, now.saturating_add(5000), Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        // The pagefiles' size now: the commit limit less the RAM (near enough).
        let size_now = status.ullTotalPageFile.saturating_sub(status.ullTotalPhys);
        let mut most = 0u64;
        let mut room = 0u64;
        let mut roots: Vec<&str> = Vec::new();
        for file in files {
            let Some((total, free)) = volume_space(&file.root) else { continue };
            most += match file.max_mb {
                Some(mb) => mb * MIB,
                None => (3 * status.ullTotalPhys).max(4 * GIB).min(total / 8),
            };
            if !roots.contains(&file.root.as_str()) {
                roots.push(&file.root);
                room += free.saturating_sub(8 * GIB);
            }
        }
        GROWTH.store(most.saturating_sub(size_now).min(room), Ordering::Relaxed);
    }
    GROWTH.load(Ordering::Relaxed)
}

/// A pagefile of the system's: its volume (`C:\`) and its largest size in MB
/// (`None`: system-managed).
struct Pagefile {
    root: String,
    max_mb: Option<u64>,
}

/// The system's pagefiles, from the registry (empty if it cannot be read).
fn pagefiles() -> Vec<Pagefile> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let key = wide(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management");
    let value = wide("PagingFiles");
    let mut bytes = 0u32;
    // SAFETY: a size query, then the read into a buffer of that size.
    let sized = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_MULTI_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if sized != 0 || bytes == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: as above; the buffer holds `bytes` bytes.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_MULTI_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if read != 0 {
        return Vec::new();
    }
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let len = (bytes as usize / 2).min(buffer.len());
    String::from_utf16_lossy(&buffer[..len]).split('\0').filter_map(|entry| parse_pagefile(entry, &system_drive)).collect()
}

/// One `PagingFiles` entry: `<path> [<initial MB> <max MB>]`. No sizes, or a
/// maximum of 0: system-managed; `?:\pagefile.sys`: managed automatically,
/// on the system drive.
fn parse_pagefile(entry: &str, system_drive: &str) -> Option<Pagefile> {
    let mut parts = entry.split_whitespace();
    let path = parts.next()?;
    let drive = path.get(..2).filter(|d| d.ends_with(':'))?;
    let drive = if drive.starts_with('?') { system_drive.get(..2)? } else { drive };
    let sizes: Vec<u64> = parts.filter_map(|p| p.parse().ok()).collect();
    let max_mb = match sizes.as_slice() {
        [_, max] if *max > 0 => Some(*max),
        _ => None,
    };
    Some(Pagefile { root: format!(r"{}\", drive.to_ascii_uppercase()), max_mb })
}

/// A volume's size and its free space, in bytes.
fn volume_space(root: &str) -> Option<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: a path and three out-values of ours.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) } != 0;
    ok.then_some((total, free))
}

// The texture sweep may run for seconds inside a single submitted frame.
static NEXT_COMMIT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static RETRY_UPLOAD_AT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn allocation_error(error: &windows::core::Error) {
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        RETRY_UPLOAD_AT.fetch_max(crate::host::coarse_ms().saturating_add(500), Ordering::Relaxed);
    }
}

thread_local! {
    static STAGING_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn note_staging_deferred() {
    STAGING_DEFERRED.set(true);
}

pub(crate) fn take_staging_deferred() -> bool {
    STAGING_DEFERRED.replace(false)
}

pub(crate) fn upload_refused() -> bool {
    crate::host::coarse_ms() < RETRY_UPLOAD_AT.load(Ordering::Relaxed)
}

fn sample_commit(now: u64) -> u64 {
    let next = NEXT_COMMIT_SAMPLE.load(Ordering::Relaxed);
    if now >= next
        && NEXT_COMMIT_SAMPLE
            .compare_exchange(next, now.saturating_add(32), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some(status) = memory_status()
    {
        AVAILABLE_COMMIT.store(available_commit(&status), Ordering::Relaxed);
    }
    AVAILABLE_COMMIT.load(Ordering::Relaxed)
}

/// Whether the shared GPU memory budget is under 10 GiB (7.2 GB on a
/// 16 GB PC) and card memory can be mapped by the CPU. Then windows and sends
/// default to card memory (`VICTORY_WINDOWS_BAR_MB=4096`, `VICTORY_SEND_BAR=1`).
pub(crate) fn shared_is_small() -> bool {
    static SMALL: OnceLock<bool> = OnceLock::new();
    *SMALL.get_or_init(|| {
        let Some(host) = crate::host::host() else { return false };
        let small = host.video_memory().is_some_and(|[_, _, budget, _]| small_budget(budget)) && host.mapped_card_memory();
        if small {
            tracing::info!("small shared GPU memory budget: windows and sends go to card memory (VICTORY_WINDOWS_BAR_MB=0, VICTORY_SEND_BAR=0 to opt out)");
        }
        small
    })
}

fn small_budget(budget: u64) -> bool {
    budget != 0 && budget < 10 * GIB
}

/// Configured dedicated VRAM soft cap in bytes (`VICTORY_VRAM_SOFT_CAP_MB`,
/// default 6963 MiB ≈ 6.8 GiB; `0` disables automatic demotion/mip clamping).
pub(crate) fn vram_soft_cap_bytes() -> u64 {
    static CAP: OnceLock<u64> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("VICTORY_VRAM_SOFT_CAP_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(DEFAULT_VRAM_SOFT_CAP_BYTES, |mb| mb.saturating_mul(MIB))
    })
}

/// True when the adapter's local VRAM budget corresponds to an 8 GB class GPU
/// (`<= 8.5 GiB` DXGI local budget; Windows typically exposes ~7.1–7.3 GiB).
pub(crate) fn is_8gb_class_gpu() -> bool {
    static EIGHT_GB: OnceLock<bool> = OnceLock::new();
    *EIGHT_GB.get_or_init(|| {
        crate::host::host()
            .and_then(|h| h.video_memory())
            .is_some_and(|[budget, ..]| budget > 0 && budget <= 8704 * MIB)
    })
}

/// Samples `(budget, current_usage)` for `DXGI_MEMORY_SEGMENT_GROUP_LOCAL` via
/// `IDXGIAdapter3::QueryVideoMemoryInfo`, cached for up to 50 ms so hot allocation
/// hooks do not hammer DXGI on every resource call.
pub(crate) fn sampled_local_vram() -> Option<(u64, u64)> {
    static NEXT_MS: AtomicU64 = AtomicU64::new(0);
    static BUDGET: AtomicU64 = AtomicU64::new(0);
    static USED: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    let next = NEXT_MS.load(Ordering::Relaxed);
    if now >= next
        && NEXT_MS
            .compare_exchange(next, now.saturating_add(50), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some([budget, used, ..]) = crate::host::host().and_then(|h| h.video_memory())
    {
        BUDGET.store(budget, Ordering::Relaxed);
        USED.store(used, Ordering::Relaxed);
    }
    let budget = BUDGET.load(Ordering::Relaxed);
    (budget > 0).then(|| (budget, USED.load(Ordering::Relaxed)))
}

/// Forces an immediate `QueryVideoMemoryInfo` refresh when large allocations occur.
pub(crate) fn refresh_local_vram_if_large(size: u64) {
    if size < 4 * MIB {
        return;
    }
    if let Some([budget, used, ..]) = crate::host::host().and_then(|h| h.video_memory()) {
        let cap = effective_vram_cap_for(budget, vram_soft_cap_bytes());
        if cap > 0 && used >= cap {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    used_mib = used >> 20,
                    budget_mib = budget >> 20,
                    cap_mib = cap >> 20,
                    "dedicated VRAM exceeded 6.8 GiB budget; demoting non-critical allocations to L0 system RAM and clamping mips"
                );
            }
        }
    }
}

/// Computes the effective VRAM soft cap given DXGI `budget` and `configured_cap`.
/// On 8 GB class cards (`budget <= 8.5 GiB`) this enforces `min(configured_cap, budget * 95 / 100)`;
/// on larger cards it uses `configured_cap.max(budget * 85 / 100)`.
pub(crate) fn effective_vram_cap_for(budget: u64, configured_cap: u64) -> u64 {
    if configured_cap == 0 || budget == 0 {
        return 0;
    }
    if budget <= 8704 * MIB {
        configured_cap.min(budget / 100 * 95)
    } else {
        configured_cap.max(budget / 100 * 85)
    }
}

/// Demotion tier for dedicated VRAM pressure:
/// `0` = normal, `1` = over 6.8 GiB soft cap (clamp to 1024px & demote non-critical),
/// `2` = critical >= 7.2 GiB / >= 95% budget (clamp to 512px & aggressively demote).
pub(crate) fn vram_pressure_tier_for(budget: u64, used: u64, configured_cap: u64) -> u8 {
    let cap = effective_vram_cap_for(budget, configured_cap);
    if cap == 0 {
        return 0;
    }
    let critical = DEFAULT_VRAM_CRITICAL_BYTES.max(cap.saturating_add(409 * MIB));
    if used >= critical || used >= budget / 100 * 96 {
        2
    } else if used >= cap {
        1
    } else {
        0
    }
}

/// Current VRAM pressure tier (`0`, `1`, or `2`) from `QueryVideoMemoryInfo`.
pub(crate) fn vram_pressure_tier() -> u8 {
    let cap = vram_soft_cap_bytes();
    if cap == 0 {
        return 0;
    }
    let Some((budget, used)) = sampled_local_vram() else {
        return 0;
    };
    vram_pressure_tier_for(budget, used, cap)
}

pub(crate) fn vram_over_soft_cap() -> bool {
    vram_pressure_tier() >= 1
}

pub(crate) fn note_vram_demotion() {
    VRAM_DEMOTIONS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn note_vram_mip_clamp() {
    VRAM_MIP_CLAMPS.fetch_add(1, Ordering::Relaxed);
}

#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn vram_guard_counts() -> (u64, u64) {
    (VRAM_DEMOTIONS.load(Ordering::Relaxed), VRAM_MIP_CLAMPS.load(Ordering::Relaxed))
}

fn has_upload_reserve(commit: u64, bake: bool) -> bool {
    // Keep a protective floor against Rust/game OOM aborts without starving
    // bindless world textures or one-shot ped decoration bakes when steady-state
    // commit headroom sits in the 1-4 GiB range on 32 GiB hosts.
    commit >= if bake { 256 * MIB } else { 512 * MIB }
}

fn has_growth_reserve(commit: u64, bake: bool) -> bool {
    // Growing a fresh 64 MiB upload block for speculative bindless prefetch
    // requires more headroom than reusing slices already committed inside the
    // staging pool.
    commit >= if bake { 256 * MIB } else { 1024 * MIB }
}

/// Leave commit for game allocations and submissions already in flight while
/// still letting bindless textures and one-shot material bakes upload.
pub(crate) fn admit_texture_pass(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_upload_reserve(sample_commit(now), bake)
}

/// Whether the staging allocator may commit a brand-new OS upload buffer
/// (reusing existing free ranges in already-committed pool blocks stays open
/// whenever `admit_texture_pass` is true).
pub(crate) fn allow_staging_growth(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_growth_reserve(sample_commit(now), bake)
}

pub(crate) fn limited_host_ram() -> bool {
    static LIMITED: OnceLock<bool> = OnceLock::new();
    *LIMITED.get_or_init(|| memory_status().is_some_and(|s| s.ullTotalPhys <= 32 * GIB))
}

/// PCs with under 24 GiB of RAM. Windows lets a card share at most half the
/// RAM, and the L0 caches of ours — the pools of upload and shared buffers,
/// the submission send spares, the buffers made ahead — add up past what is
/// left over for the game there: a 16 GB PC reached the 8 GiB shared cap in
/// ~95 s of world load and died on a host command list (`0x8007000E`,
/// issue #1520; the launcher's auto cap for them, 85a529b, was lost when the
/// script became a shim). Every default sized by this keeps its switch, and
/// an explicit switch decides as before. RAM that cannot be read is not
/// small: nothing is scaled then, as the launcher did before.
pub(crate) fn small_host_ram() -> bool {
    static SMALL: OnceLock<bool> = OnceLock::new();
    *SMALL.get_or_init(|| memory_status().is_some_and(|s| s.ullTotalPhys < 24 * GIB))
}

/// The default of a switch whose size follows [`small_host_ram`]: the value
/// read decides when given, else the small host's value or the large one's.
pub(crate) fn scaled_default(found: Option<u64>, small: u64, large: u64) -> u64 {
    scaled_default_with(small_host_ram(), found, small, large)
}

/// [`scaled_default`] with the host size a parameter, so a test can replay it.
fn scaled_default_with(small_ram: bool, found: Option<u64>, small: u64, large: u64) -> u64 {
    found.unwrap_or(if small_ram { small } else { large })
}

fn next_pressure(was: bool, physical: u64, commit: u64) -> bool {
    if was {
        physical < 5 * GIB || commit < 6 * GIB
    } else {
        physical <= 3 * GIB || commit <= 4 * GIB
    }
}

/// The PC's memory shared with the card is in a tight spot ([`shared_tight`]): textures beyond
/// their floor wait, idle staging goes at once.
static SHARED_TIGHT: AtomicBool = AtomicBool::new(false);

/// The PC's memory shared with the card has a budget of its own — half the RAM: 7,474 MB on a
/// 16 GB PC — and past it allocations fail (`0x8007000E`) while the PC still has memory: Ultra on
/// an 8 GB card and 16 GB of RAM reached it in 80 s, the card itself 1.3 GB under its budget
/// (Portheon, 2026-11-29). Texture staging buffers, system memory the size of their textures,
/// count there. Within 768 MB of that budget it is tight; past 1,280 MB under it, no longer.
/// `VICTORY_SHARED_PRESSURE=0`: off.
fn shared_tight(was: bool) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_SHARED_PRESSURE").is_none_or(|v| v != "0")) {
        return false;
    }
    let Some([_, _, budget, used]) = crate::host::host().and_then(|h| h.video_memory()) else {
        return false;
    };
    let margin = if was { 1280 * MIB } else { 768 * MIB };
    budget > 0 && used + margin > budget
}

/// [`shared_tight`] as the last sweep found it.
pub(crate) fn shared_pressed() -> bool {
    SHARED_TIGHT.load(Ordering::Relaxed)
}

/// The PC's memory shared with the card is the scarcer of the two: its budget (half the RAM) is
/// 10 GiB or less — PCs with up to 20 GB of RAM. There a title buffer without a copy on the card
/// stays in that memory as long as the title keeps it, and that memory ran out before the card
/// did (Portheon, 2026-11-29). Asked once the host is up.
pub(crate) fn shared_scarce() -> bool {
    static SCARCE: OnceLock<bool> = OnceLock::new();
    if let Some(v) = SCARCE.get() {
        return *v;
    }
    let Some([_, _, budget, _]) = crate::host::host().and_then(|h| h.video_memory()) else {
        return false;
    };
    // Opt-in (`VICTORY_COPIES_FIRST=1`, the launcher's for Series X on PCs with up to 20 GB of
    // RAM): it kept Series X playing there (16.7 fps, 7 minutes) and made Series S fall at the
    // world's load (1 run of 6 kept to the end, against 5 of 5 without it), 2026-11-29.
    let on = std::env::var_os("VICTORY_SHARED_PRESSURE").is_none_or(|v| v != "0")
        && std::env::var_os("VICTORY_COPIES_FIRST").is_some_and(|v| v == "1");
    *SCARCE.get_or_init(|| on && budget > 0 && budget <= 10 * GIB)
}

/// Called by the once-per-second submission sweep. A failed sample keeps the last good state.
pub(crate) fn refresh() {
    let Some(status) = memory_status() else { return };
    let (physical, commit) = (status.ullAvailPhys, available_commit(&status));
    HEADROOM.store(physical.min(commit), Ordering::Relaxed);
    let was = pressured();
    let shared_was = SHARED_TIGHT.load(Ordering::Relaxed);
    let shared = shared_tight(shared_was);
    SHARED_TIGHT.store(shared, Ordering::Relaxed);
    if shared {
        // Give back at once what can go: staging no list holds, idle half a second, and the
        // spare scratch chunks.
        let (went, bytes) = crate::texture::let_go_staging(500);
        crate::host::drop_spare_chunks();
        crate::ahead::trim_shared_pool(true, true);
        static TIMES: AtomicU64 = AtomicU64::new(0);
        let n = TIMES.fetch_add(1, Ordering::Relaxed) + 1;
        if !shared_was || n.is_multiple_of(30) {
            let [_, _, budget, used] = crate::host::host().and_then(|h| h.video_memory()).unwrap_or_default();
            tracing::warn!(
                shared_in_use_mib = used >> 20,
                shared_budget_mib = budget >> 20,
                staging_let_go = went,
                staging_let_go_mib = bytes >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                "the PC's memory shared with the card is within 768 MB of its budget: idle staging let go, new textures above their floor wait (VICTORY_SHARED_PRESSURE, on unless =0)"
            );
        }
    } else if shared_was {
        tracing::info!("the PC's memory shared with the card has room again");
    }
    let pressure = next_pressure(was, physical, commit) || shared;
    if pressure != was {
        PRESSURED.store(pressure, Ordering::Relaxed);
        if pressure {
            crate::host::diag_log::issue(
                "MEM_PRESSURE",
                "host_memory_pressure",
                format!(
                    "host memory pressure (shared_tight={shared}, physical_free={} MiB, commit_free={} MiB)",
                    physical >> 20,
                    commit >> 20
                ),
            );
            tracing::warn!(
                pid = std::process::id(),
                frame = crate::frame::current(),
                physical_free_mib = physical >> 20,
                available_commit_mib = commit >> 20,
                buffer_mirror_span_mib = crate::shadow::live_span_bytes() >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                spare_scratch_mib = crate::host::ALIVE[4].load(Ordering::Relaxed) >> 20,
                game_filled_gpu_texture_mib = crate::resource::KINDS[1].load(Ordering::Relaxed) >> 20,
                "host memory pressure: limiting texture prefetch and idle upload storage"
            );
        } else {
            tracing::info!(physical_free_mib = physical >> 20, available_commit_mib = commit >> 20, "host memory pressure cleared");
        }
    }
}

pub(crate) fn headroom() -> Option<u64> {
    let bytes = HEADROOM.load(Ordering::Relaxed);
    (bytes != u64::MAX).then_some(bytes)
}

/// The PC's memory free now, in bytes (0 if Windows does not say).
pub(crate) fn physical_free() -> u64 {
    memory_status().map_or(0, |s| s.ullAvailPhys)
}

pub(crate) fn pressured() -> bool {
    PRESSURED.load(Ordering::Relaxed)
}

/// How long host copies of placed textures whose title memory is no longer
/// mapped may stay cached, when the PC's own memory is tight: 5 s below a
/// quarter of RAM (at most 16 GiB left), 1 s below 8 GiB. `None`: enough
/// host memory, keep the card's 10-minute rule.
///
/// The card's rule ([`crate::host::vram_keep_below`]) only looks at VRAM;
/// on a 64 GB host with 14 GB left it kept 12.8 GB of host textures, 5.2 GB
/// of them for title memory that was unmapped. Only unmapped copies are
/// taken, so mapped, hot textures keep the full cache.
/// `VICTORY_HOST_TEXTURE_SWEEP=0` restores the card-only rule.
pub(crate) fn host_texture_idle_ms() -> Option<u64> {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_HOST_TEXTURE_SWEEP").is_none_or(|v| v != "0")) {
        return None;
    }
    host_texture_idle_for(headroom()?, total_physical())
}

pub(crate) fn host_room_low() -> bool {
    host_texture_idle_ms().is_some()
}

fn total_physical() -> u64 {
    static TOTAL: OnceLock<u64> = OnceLock::new();
    *TOTAL.get_or_init(|| memory_status().map_or(0, |s| s.ullTotalPhys))
}

fn host_texture_idle_for(head: u64, total: u64) -> Option<u64> {
    if total == 0 {
        return None;
    }
    let line = (total / 4).min(16 * GIB);
    if head < 8 * GIB {
        Some(1_000)
    } else if head < line {
        Some(5_000)
    } else {
        None
    }
}

/// True when OS commit headroom is critically low (< 1.5 GiB) or an allocation
/// just failed with `E_OUTOFMEMORY`, requiring emergency throttling.
pub(crate) fn critical_commit() -> bool {
    let now = crate::host::coarse_ms();
    now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) || sample_commit(now) < 1536 * MIB
}

/// A soft per-frame admission limit. A single texture can cross it. The
/// queue retains unserved slots so they can be retried on later frames.
pub(crate) fn prefetch_limit(bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64) -> u64 {
    if critical {
        bytes.min(16 << 20)
    } else if pressure || (limited && staging >= GIB) {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pagefile_entries_say_their_volume_and_largest_size() {
        let f = parse_pagefile(r"?:\pagefile.sys", "C:").unwrap();
        assert_eq!((f.root.as_str(), f.max_mb), (r"C:\", None));
        let f = parse_pagefile(r"d:\pagefile.sys 0 0", "C:").unwrap();
        assert_eq!((f.root.as_str(), f.max_mb), (r"D:\", None));
        let f = parse_pagefile(r"C:\pagefile.sys 16384 49152", "C:").unwrap();
        assert_eq!((f.root.as_str(), f.max_mb), (r"C:\", Some(49152)));
        assert!(parse_pagefile("", "C:").is_none());
    }

    #[test]
    fn bake_and_lookahead_leave_room_for_live_game_allocations() {
        for (commit, bake, lookahead, growth) in [
            (128 * MIB, false, false, false),
            (256 * MIB, true, false, false),
            (512 * MIB, true, true, false),
            (768 * MIB, true, true, false),
            (1024 * MIB, true, true, true),
        ] {
            assert_eq!(has_upload_reserve(commit, true), bake);
            assert_eq!(has_upload_reserve(commit, false), lookahead);
            assert_eq!(has_growth_reserve(commit, false), growth);
        }
    }

    #[test]
    fn a_budget_of_a_16_gb_pc_is_small_and_one_of_32_is_not() {
        assert!(small_budget(7224 * MIB));
        assert!(!small_budget(16 * GIB));
        assert!(!small_budget(0), "no answer is not a small budget");
    }

    #[test]
    fn either_constraint_enters_pressure_and_both_must_recover() {
        assert!(next_pressure(false, 12 * GIB, 4 * GIB));
        assert!(next_pressure(false, 3 * GIB, 16 * GIB));
        assert!(next_pressure(true, 4 * GIB, 7 * GIB));
        assert!(next_pressure(true, 6 * GIB, 5 * GIB));
        assert!(!next_pressure(true, 5 * GIB, 6 * GIB));
        assert!(!next_pressure(false, 4 * GIB, 5 * GIB));
    }

    #[test]
    fn prefetch_respects_existing_budgets_and_resumes_after_recovery() {
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB - 1), 512 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, false, 2 * GIB), 512 << 20);
        assert_eq!(prefetch_limit(0, true, true, false, 0), 0);
        assert_eq!(prefetch_limit(8 << 20, true, true, false, 0), 8 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, false, false, 0), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, true, false, 0), 16 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, false, 0), 192 << 20);
    }

    #[test]
    fn host_texture_idle_follows_host_commit_not_only_the_card() {
        assert_eq!(host_texture_idle_for(20 * GIB, 64 * GIB), None);
        assert_eq!(host_texture_idle_for(16 * GIB, 64 * GIB), None);
        assert_eq!(host_texture_idle_for(15 * GIB, 64 * GIB), Some(5_000));
        assert_eq!(host_texture_idle_for(8 * GIB, 64 * GIB), Some(5_000));
        assert_eq!(host_texture_idle_for(7 * GIB, 64 * GIB), Some(1_000));
        assert_eq!(host_texture_idle_for(9 * GIB, 32 * GIB), None);
        assert_eq!(host_texture_idle_for(7 * GIB, 32 * GIB), Some(1_000));
        assert_eq!(host_texture_idle_for(GIB, 0), None);
    }

    #[test]
    fn a_scaled_default_takes_the_switch_and_falls_back_by_host_size() {
        // An explicit value decides on any host, 0 included.
        assert_eq!(scaled_default_with(true, Some(0), 128, 1024), 0);
        assert_eq!(scaled_default_with(false, Some(7), 128, 1024), 7);
        // Unset: the small host's value under 24 GiB of RAM, the large one's on
        // bigger machines.
        assert_eq!(scaled_default_with(true, None, 128, 1024), 128);
        assert_eq!(scaled_default_with(false, None, 128, 1024), 1024);
    }

    #[test]
    fn vram_pressure_tiers_enforce_6_8_gb_cap_on_8gb_gpus() {
        let cap = DEFAULT_VRAM_SOFT_CAP_BYTES;
        let budget_8gb = 7350 * MIB;
        assert_eq!(vram_pressure_tier_for(budget_8gb, 6000 * MIB, cap), 0);
        assert_eq!(vram_pressure_tier_for(budget_8gb, 6963 * MIB, cap), 1);
        assert_eq!(vram_pressure_tier_for(budget_8gb, 7250 * MIB, cap), 2);
        // 0 disables the cap.
        assert_eq!(vram_pressure_tier_for(budget_8gb, 7300 * MIB, 0), 0);
        // Larger cards scale cap to 85% of budget.
        let budget_16gb = 15 * GIB;
        assert_eq!(vram_pressure_tier_for(budget_16gb, 7500 * MIB, cap), 0);
    }
}
