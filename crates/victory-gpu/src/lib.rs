//! D3D12.X on host D3D12.
//!
//! D3D12.X records commands from code inlined into the title, which writes
//! packets into the command list while its put pointer is below a limit and
//! calls the list's method otherwise. Our lists keep the limits at zero, so
//! every command arrives here as a call, to be run on host D3D12. The
//! title's GPU addresses are CPU addresses (console memory is unified).
//!
//! [`device`] is the device object titles create, [`dxgi`] its adapter side,
//! [`resource`] heaps and resources, [`fence`] fences, [`queue`] command
//! queues, [`list`] command allocators and lists, [`descriptor`]
//! descriptor heaps, [`root`] root signatures, [`query`] query heaps,
//! [`signature`] command signatures, [`pipeline`] pipeline states,
//! [`frame`] frame pacing, [`object`] what all console graphics objects
//! share, [`console`] which console model the title sees. Planned:
//! `present` (swap chain).

#[cfg(windows)]
mod ahead;
#[cfg(windows)]
mod alias_rt;
#[cfg(windows)]
mod barstat;
mod ambient;
#[cfg(windows)]
mod mirror;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(windows)]
mod cardmeter;
#[cfg(windows)]
pub mod screenshot;
#[cfg(windows)]
mod compose;
pub mod console;
#[cfg(windows)]
pub mod controls;
#[cfg(all(windows, feature = "diagnostics"))]
mod copystat;
#[cfg(all(windows, feature = "diagnostics"))]
mod memprobe;
#[cfg(all(windows, feature = "diagnostics"))]
mod faultbook;
#[cfg(windows)]
mod cores;
pub mod descriptor;
pub mod device;
#[cfg(windows)]
mod draw;
#[cfg(windows)]
pub mod dxr;
pub mod dxgi;
#[cfg(windows)]
mod external;
pub mod fence;
pub mod frame;
#[cfg(all(windows, feature = "diagnostics"))]
mod book;
#[cfg(windows)]
mod gpudetile;
#[cfg(windows)]
mod heap_marks;
#[cfg(windows)]
pub mod heap_hooks;
#[cfg(windows)]
mod host;
#[cfg(windows)]
pub use host::{settings_pad_capture, settings_pad_key};
/// Controller access to the in-process settings menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsPadMode {
    Off,
    MenuOnly,
    StickShortcut,
}

#[cfg(windows)]
pub fn settings_pad_mode() -> SettingsPadMode {
    static MODE: std::sync::OnceLock<SettingsPadMode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_MENU_PAD").as_deref() {
        Ok("menu") => SettingsPadMode::MenuOnly,
        Ok("1") => SettingsPadMode::StickShortcut,
        _ => SettingsPadMode::Off,
    })
}
/// The F1 settings menu is shown (`host/menu.rs`): the title gets no keyboard meanwhile
/// (read by the input module).
pub static SETTINGS_MENU_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Counts the times F1's KEY BINDINGS wrote the mouse and keyboard bindings file: the input
/// module reads the file again when it changes.
pub static MNK_BINDINGS_CHANGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
#[cfg(windows)]
mod indirect;
#[cfg(windows)]
mod hlsl;
#[cfg(windows)]
mod vrs;
mod mesh_rest;
#[cfg(windows)]
mod inplace;
#[cfg(windows)]
mod port;
#[cfg(windows)]
mod port_cbv;
#[cfg(windows)]
mod land;
pub mod list;
pub mod object;
pub mod pipeline;
#[cfg(windows)]
mod picked;
#[cfg(windows)]
mod pool;
#[cfg(all(windows, feature = "diagnostics"))]
mod popwatch;
#[cfg(windows)]
pub mod procmem;
#[cfg(windows)]
mod primitive;
pub mod query;
pub mod queue;
#[cfg(all(windows, feature = "diagnostics"))]
pub mod replay;
#[cfg(windows)]
mod residency;
mod fetchmem;
mod memguard;
mod compilemem;
pub mod resource;
pub mod save_share;
pub mod root;
// Root shader resource views at the title's size (`VICTORY_ROOT_EXACT`).
pub mod rootsize;
#[cfg(windows)]
mod safecopy;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
mod sampled;
#[cfg(windows)]
pub mod shader_cache;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod pairmiss;
#[cfg(windows)]
mod shadow;
#[cfg(windows)]
mod tiles;
pub mod signature;
#[cfg(windows)]
pub mod start_notice;
#[cfg(windows)]
pub mod streamline;
#[cfg(windows)]
pub mod upscale_fallback;
mod switch;
mod hot;
// Also in builds with the `ab` feature alone (A/B in a release build).
#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
mod ab;
#[cfg(windows)]
mod tdr;
#[cfg(windows)]
mod texture;
pub mod timeline;
#[cfg(windows)]
pub mod titlewrite;
#[cfg(windows)]
mod upload;
#[cfg(all(windows, feature = "diagnostics"))]
mod facewatch;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod texback;

#[cfg(windows)]
pub use host::on_failure;
pub use host::log_defrag_counters;

/// Drops spare D3D12 upload scratch buffers to reclaim Windows committed memory.
/// Returns the bytes freed; call before retrying a failed [`VirtualAlloc(MEM_COMMIT)`].
#[cfg(windows)]
pub use host::trim_spare_chunks;
/// Reserves the address space for memory shaders read by address; call it
/// first thing, before the process's other allocations can fill [4 GiB, 2^37).
#[cfg(windows)]
pub use upload::reserve_space as reserve_upload_space;

/// Whether `switch` is on now, if it is one of those `VICTORY_AB` turns on and
/// off while the title runs (`ab`).
#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
pub fn switched(switch: &str) -> Option<bool> {
    ab::pick(switch)
}

/// What the frame is at (`copystat::phase`), for the sampling profiler.
#[cfg(all(windows, feature = "diagnostics"))]
pub fn frame_phase() -> u32 {
    copystat::phase()
}

/// For a run of the title, not for the tools: the process on the cores with the larger
/// last-level cache, where a processor has them on one half (`VICTORY_CACHE_CORES`).
#[cfg(windows)]
pub fn place_process() {
    cores::place_process();
}

/// For a thread of another crate below the frame's in priority (DirectStorage's): on the
/// half the process was not placed on ([`place_process`]); nothing where it was not.
#[cfg(windows)]
pub fn keep_off_the_frames_cores(what: &str) {
    cores::keep_off_the_frames_cores(what);
}

/// The logical processors [`keep_off_the_frames_cores`] leaves a thread on.
pub fn off_the_frames_cores() -> usize {
    #[cfg(windows)]
    {
        cores::off_the_frames_cores()
    }
    #[cfg(not(windows))]
    {
        std::thread::available_parallelism().map_or(4, |n| n.get())
    }
}

/// Frames the title has begun (its frame waits that ended), for logs.
pub fn frames_begun() -> u64 {
    frame::current()
}

/// When the first frame of 500 draws or more was presented: the world, past
/// the menus and loading screens (the same test as `VICTORY_CAPTURE_WORLD`).
/// Scripted keys count from it with `VICTORY_KEYS_FROM=world`.
pub fn world_since() -> Option<std::time::Instant> {
    WORLD_SINCE.get().copied()
}

static WORLD_SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// At a present: the draws run on the host so far.
#[cfg(windows)]
pub(crate) fn world_frame(drawn: u64) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let before = LAST.swap(drawn, Relaxed);
    if WORLD_SINCE.get().is_none() && world_reached(before, drawn) && WORLD_SINCE.set(std::time::Instant::now()).is_ok() {
        tracing::info!(frames = frames_begun(), "the world: the first frame of 500 draws or more");
    }
}

/// Whether a frame that ran the draws from `before` to `drawn` is one of the world's.
fn world_reached(before: u64, drawn: u64) -> bool {
    drawn.saturating_sub(before) >= 500
}

#[cfg(windows)]
pub use inplace::{title_memory_freeing, title_memory_section, title_memory_section_gone, title_memory_view};

#[cfg(windows)]
static DISCARD_PHYSICAL_HOOK: std::sync::OnceLock<fn(usize, usize, fn(u64, u64) -> bool) -> u64> =
    std::sync::OnceLock::new();
#[cfg(windows)]
static DISCARDED_TEXTURE_RAM_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(windows)]
static DISCARDED_TEXTURE_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Diagnostic counters for Level 2A texture discard gates:
/// `[attempts, not_placed_or_mip, not_bc, shadow_overlap, xmem_zero, discarded_ok]`.
#[cfg(windows)]
pub(crate) static DISCARD_GATES: [std::sync::atomic::AtomicU64; 6] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 6];
/// Sub-gate counters inside `xmem::discard_vram_resident_pages`:
/// `[lock_busy, no_slice, aliases_bad, shadow_alias, mbi_not_rw, discard_err, ok_pages, sample_val]`.
#[cfg(windows)]
static DISCARD_XMEM_SUB: [std::sync::atomic::AtomicU64; 8] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 8];

#[cfg(windows)]
pub fn note_discard_xmem_sub(idx: usize, val: u64) {
    if let Some(slot) = DISCARD_XMEM_SUB.get(idx) {
        if idx == 7 {
            slot.store(val, std::sync::atomic::Ordering::Relaxed);
        } else {
            slot.fetch_add(val, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[cfg(windows)]
pub(crate) fn discard_xmem_sub_stats() -> [u64; 8] {
    std::array::from_fn(|i| DISCARD_XMEM_SUB[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// Registers the XMem hook that discards physical RAM pages of settled VRAM-resident textures.
#[cfg(windows)]
pub fn use_discard_physical_pages(f: fn(usize, usize, fn(u64, u64) -> bool) -> u64) {
    let _ = DISCARD_PHYSICAL_HOOK.set(f);
}

/// Whether settled VRAM-resident textures reclaim their XMem physical RAM via `DiscardVirtualMemory`
/// (`VICTORY_VRAM_DISCARD_TEXTURES=1`, on by default unless set to `0`).
#[cfg(windows)]
pub(crate) fn vram_discard_textures_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_VRAM_DISCARD_TEXTURES").is_none_or(|v| v != "0");
        if on {
            tracing::info!("VRAM-resident XMem texture RAM reclamation active (VICTORY_VRAM_DISCARD_TEXTURES=1)");
        }
        on
    })
}

/// Discards strictly interior whole 64 KiB XMem physical pages for a settled VRAM-resident texture.
#[cfg(windows)]
pub(crate) fn discard_physical_pages(start: usize, end: usize) -> u64 {
    if !vram_discard_textures_on() {
        return 0;
    }
    let Some(&hook) = DISCARD_PHYSICAL_HOOK.get() else {
        return 0;
    };
    let freed = hook(start, end, crate::shadow::overlaps_any);
    if freed > 0 {
        DISCARDED_TEXTURE_RAM_BYTES.fetch_add(freed, std::sync::atomic::Ordering::Relaxed);
        DISCARDED_TEXTURE_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    freed
}

/// `(textures_discarded, total_bytes_discarded, [attempts, mip_or_unknown, not_bc, shadow_overlap, xmem_zero, ok])`.
#[cfg(windows)]
pub(crate) fn discarded_texture_ram_stats() -> (u64, u64, [u64; 6]) {
    use std::sync::atomic::Ordering::Relaxed;
    (
        DISCARDED_TEXTURE_COUNT.load(Relaxed),
        DISCARDED_TEXTURE_RAM_BYTES.load(Relaxed),
        std::array::from_fn(|i| DISCARD_GATES[i].load(Relaxed)),
    )
}
#[cfg(windows)]
pub use shadow::{
    title_memory_gpu_readonly, title_memory_gpu_writable, title_memory_write_combined,
};
#[cfg(windows)]
pub use watch::{
    SoftViews, kernel_writing, soft_view_guards, title_memory_allocated, title_memory_freed, title_memory_gpu_only, title_memory_made_real,
    title_memory_by_range, title_memory_notes_gathered, title_memory_reading, title_memory_reading_of, title_memory_reading_of_now,
    title_memory_remapped, title_memory_remapping, title_memory_remapping_of, title_memory_splitting, title_memory_unmapping,
    title_memory_written, title_placeholder_reserved, use_lazy_views, use_soft_views, writing as kernel_will_write, Remapping,
};

#[cfg(test)]
mod world_tests {
    #[test]
    fn a_frame_of_500_draws_is_the_world() {
        assert!(!super::world_reached(0, 499));
        assert!(super::world_reached(0, 500));
        assert!(super::world_reached(10_000, 10_600));
        // A counter that went back (never expected) is not a world frame.
        assert!(!super::world_reached(10_000, 20));
    }
}
#[doc(hidden)]
pub use watch::set_range_lock;

/// Unit tests on Windows 10: the test executable exports the Agility SDK's two names as
/// victory.exe does (apps/victory: main.rs, build.rs), so that Direct3D 12 loads Microsoft's newer
/// runtime from `D3D12\` beside it: shader model 6.6, which Windows 10's own stops short of (6.5)
/// and which every test that makes a device needs (without it those tests end the run, exit code
/// 3). The names are exported only when the test executable is linked with
/// `/EXPORT:D3D12SDKVersion,DATA /EXPORT:D3D12SDKPath,DATA` and finds `D3D12\D3D12Core.dll` 1.614
/// beside it (`scripts/test-gpu-agility.ps1`); otherwise nothing reads them.
#[cfg(all(test, windows))]
mod agility_in_tests {
    /// `D3D12SDKPath`'s value: a pointer to a C string.
    #[repr(transparent)]
    pub struct SdkPath(*const std::ffi::c_char);
    // SAFETY: a pointer to a static string, never written.
    unsafe impl Sync for SdkPath {}

    #[unsafe(no_mangle)]
    #[used]
    #[allow(non_upper_case_globals)]
    pub static D3D12SDKVersion: u32 = 614;

    #[unsafe(no_mangle)]
    #[used]
    #[allow(non_upper_case_globals)]
    pub static D3D12SDKPath: SdkPath = SdkPath(c".\\D3D12\\".as_ptr());
}
