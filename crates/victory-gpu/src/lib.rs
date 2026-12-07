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
mod askcost;
#[cfg(windows)]
mod askfast;
#[cfg(windows)]
mod root_args;
#[cfg(windows)]
pub(crate) mod barriers;
#[cfg(windows)]
mod barstat;
#[cfg(windows)]
mod bvh_skip;
#[cfg(windows)]
pub mod night_fixes;
mod ambient;
#[cfg(windows)]
mod ramtrim;
pub mod title_window;
#[cfg(windows)]
mod mirror;
#[cfg(all(windows, feature = "diagnostics"))]
mod capture;
#[cfg(windows)]
mod cardmeter;
#[cfg(windows)]
mod occ_probe;
#[cfg(windows)]
pub mod screenshot;
#[cfg(windows)]
pub mod trace_log;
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
pub(crate) mod allocators;
#[cfg(windows)]
pub(crate) mod cardmem;
#[cfg(windows)]
pub(crate) mod heaps;
#[cfg(windows)]
mod host;
#[cfg(windows)]
pub(crate) mod hostmem;
#[cfg(windows)]
pub(crate) mod made;
#[cfg(windows)]
pub(crate) mod panel_stats;
#[cfg(windows)]
pub(crate) mod queues;
#[cfg(windows)]
pub mod regions;
#[cfg(windows)]
pub(crate) mod staging;
#[cfg(windows)]
pub mod tablefill;
#[cfg(windows)]
pub(crate) mod byteviews;
#[cfg(windows)]
pub(crate) mod halves;
#[cfg(windows)]
pub(crate) mod perf_flags;
#[cfg(windows)]
pub mod slotfree;
#[cfg(windows)]
pub(crate) mod finals;
#[cfg(windows)]
pub(crate) mod bufobj;
#[cfg(windows)]
pub(crate) mod fillclose;
#[cfg(windows)]
pub mod wcheap;
#[cfg(windows)]
pub mod wcdemand;
#[cfg(windows)]
pub mod rootsize;
#[cfg(windows)]
pub mod pager;
#[cfg(windows)]
pub mod pieces;
#[cfg(windows)]
pub(crate) mod sparse;
#[cfg(windows)]
pub mod streamed;
#[cfg(windows)]
pub(crate) mod titleviews;
#[cfg(windows)]
pub(crate) mod texheap;
#[cfg(windows)]
pub(crate) mod formatviews;
#[cfg(windows)]
pub mod ls_texevents;
#[cfg(windows)]
pub mod mips;
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) mod texlevels;
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) mod writers;
#[cfg(windows)]
pub mod hwrt;
#[cfg(windows)]
pub use host::{
    apply_hw_rt_startup_map, parse_settings_file_bytes, set_panel_mode, settings_pad_capture,
    settings_pad_key, wants_hw_rt_candidate,
};
#[cfg(windows)]
pub use hostmem::title_wc_heap;
#[cfg(windows)]
pub use cardmem::ask as card_budget_ask;
pub use victory_core::larp_bus::{
    ls_bufobj_on, ls_byteviews_on, ls_finals_on, ls_mem_base_on, ls_perf_flags_on, ls_queues_on,
    ls_stage_on, ls_streaming_on, ls_texevents_on, ls_texheap_on, ls_wcdemand_on,
};

/// Publishes live DirectStorage / streaming queue depth `(requests, bytes)` to S16 F3 panel.
#[cfg(windows)]
pub fn set_streaming_queue(requests: u64, bytes: u64) {
    panel_stats::set_streaming_queue(requests, bytes);
}
#[cfg(windows)]
pub fn ls_poolheap_requested() -> bool {
    poolheap::requested()
}
#[cfg(not(windows))]
pub fn ls_poolheap_requested() -> bool {
    false
}
#[cfg(windows)]
pub use hwrt::adapter_supports_dxr11;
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
mod pack;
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
#[cfg(windows)]
pub(crate) mod poolheap;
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
#[cfg(windows)]
mod safecopy;
#[cfg(windows)]
mod sampler;
#[cfg(windows)]
mod sampled;
#[cfg(windows)]
pub mod shader_cache;
pub mod shader_replace;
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
mod stall;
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
mod texevents;
#[cfg(windows)]
mod texture;
pub mod timeline;
#[cfg(windows)]
mod title_sampler;
#[cfg(windows)]
pub mod titlewrite;
#[cfg(windows)]
mod upload;
#[cfg(all(windows, feature = "diagnostics"))]
mod facewatch;
#[cfg(windows)]
pub mod heapfeed;
#[cfg(all(windows, feature = "diagnostics"))]
pub(crate) mod constcheck;
#[cfg(windows)]
mod fed_heap;
#[cfg(windows)]
mod heap_twin;
#[cfg(windows)]
mod nvapi_vram;
#[cfg(windows)]
pub mod copyback;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod texback;

/// Whether `VICTORY_FED_HEAP` is active (`1|on|verify|watch|live`).
#[cfg(windows)]
pub fn fed_heap_enabled() -> bool {
    fed_heap::enabled()
}

/// Whether S9 Enhanced Barriers (`VICTORY_LS_ENHANCED_BARRIERS=1`) were requested.
#[cfg(windows)]
pub fn enhanced_barriers_requested() -> bool {
    barriers::requested()
}

/// The known build's graphics heap, for `VICTORY_HEAP_TWIN=1` or `VICTORY_FED_HEAP=1`.
/// Without this, both switches do nothing.
#[cfg(windows)]
pub fn heap_twin_layout(total: usize, prefix: usize, kind: u32) {
    let layout = heap_twin::Layout { total, prefix, kind };
    fed_heap::set_layout(layout);
    heap_twin::set_layout(layout);
}

/// If `VICTORY_FED_HEAP=1` or `VICTORY_HEAP_TWIN=1` and the build's graphics heap is
/// known, the allocation type and total bytes of the reservation `xmem` is to make
/// plain private memory instead of a placeholder.
#[cfg(windows)]
pub fn heap_twin_wanted() -> Option<(u32, usize)> {
    // S3 (`VICTORY_LS_HEAPFEED=1`): keep the graphics heap as normal section
    // views (`inplace::shown` + single card buffer fed over COPY queue), never
    // private MEM_WRITE_WATCH memory.
    if victory_core::larp_bus::ls_heapfeed_on() {
        return None;
    }
    if fed_heap::enabled() {
        return fed_heap::wanted().map(|l| (l.kind, l.total));
    }
    heap_twin::wanted().map(|l| (l.kind, l.total))
}

/// `xmem` made the title's graphics heap plain private memory at
/// `[at, at + len)` (`xmem`, [`heap_twin_wanted`]): its fed DEFAULT heap or twin is made.
#[cfg(windows)]
pub fn title_heap_private(at: usize, len: usize) {
    if victory_core::larp_bus::ls_heapfeed_on() {
        return;
    }
    if fed_heap::enabled() {
        fed_heap::heap_private(at, len);
        heap_hooks::heap_private(at, len);
        return;
    }
    heap_twin::heap_private(at, len);
    heap_hooks::heap_private(at, len);
}

/// The `VICTORY_CBV_ALIGN` level to apply (0: off, 1: pool only, 2: also
/// per-view block and material heap when `VICTORY_CBV_ALIGN_HEAP=1`).
#[cfg(windows)]
pub fn cbv_align_level() -> u32 {
    if victory_core::larp_bus::ls_heapfeed_on() {
        return 0;
    }
    if fed_heap::enabled() {
        return fed_heap::cbv_align_level();
    }
    heap_twin::cbv_align_level()
}

#[cfg(windows)]
pub use host::on_failure;
#[cfg(windows)]
pub use host::hdr_display_info;
#[cfg(not(windows))]
pub fn hdr_display_info() -> Option<[f32; 3]> {
    None
}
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
static PRESENT_HOOK: std::sync::OnceLock<fn(u64)> = std::sync::OnceLock::new();

/// Registers an optional frame-boundary callback invoked on each `Present`.
#[cfg(windows)]
pub fn use_present_hook(f: fn(u64)) {
    let _ = PRESENT_HOOK.set(f);
}

#[cfg(windows)]
pub(crate) fn notify_present(frame: u64) {
    trace_log::on_present(frame);
    if let Some(&hook) = PRESENT_HOOK.get() {
        hook(frame);
    }
}

#[cfg(windows)]
pub fn write_diag_line(kind: &'static str, detail: String) {
    host::diag_log::raw_line(kind, detail);
}

#[cfg(windows)]
static ENGINE_SPLIT_HOOK: std::sync::OnceLock<fn(f64) -> Option<String>> =
    std::sync::OnceLock::new();
#[cfg(windows)]
static RAGE_WATCHES_HOOK: std::sync::OnceLock<fn() -> Vec<String>> =
    std::sync::OnceLock::new();

#[cfg(windows)]
pub fn use_engine_split_hook(f: fn(f64) -> Option<String>) {
    let _ = ENGINE_SPLIT_HOOK.set(f);
}

#[cfg(windows)]
pub(crate) fn poll_engine_split(frames: f64) -> Option<String> {
    ENGINE_SPLIT_HOOK.get().and_then(|f| f(frames))
}

#[cfg(windows)]
pub fn use_rage_watches_hook(f: fn() -> Vec<String>) {
    let _ = RAGE_WATCHES_HOOK.set(f);
}

#[cfg(windows)]
pub(crate) fn poll_rage_watches() -> Vec<String> {
    RAGE_WATCHES_HOOK.get().map_or_else(Vec::new, |f| f())
}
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
pub use host::diag_log::{
    camera_lookahead_m, camera_speed_mps, stream_prefetch_enabled, stream_prefetch_headroom,
    update_stream_pool_stats,
};
#[cfg(windows)]
pub use shadow::{
    title_memory_gpu_readonly, title_memory_gpu_writable, title_memory_write_combined,
};
#[cfg(windows)]
pub use watch::{
    SoftViews, kernel_writing, soft_view_guards, title_memory_allocated, title_memory_freed, title_memory_freed_gathered,
    title_memory_gpu_only, title_memory_made_real, title_memory_by_range, title_memory_notes_gathered, title_memory_reading,
    title_memory_reading_of, title_memory_reading_of_now, title_memory_remapped, title_memory_remapping, title_memory_remapping_of,
    title_memory_splitting, title_memory_unmapping, title_memory_written, title_placeholder_reserved, use_lazy_views, use_soft_views,
    writing as kernel_will_write, Remapping,
};

/// 1-second world & texture streaming readiness snapshot for event-driven benchmarks.
#[derive(Clone, Copy, Debug, Default)]
pub struct WorldReadiness {
    pub seq: u64,
    pub fps: f64,
    pub frame_ms: f64,
    pub prep_ms: f64,
    pub draws: f64,
    pub vram_used_mb: u64,
    pub vram_budget_mb: u64,
    pub heap_tex_due: u64,
    pub heap_tex_waiting: u64,
    pub levels_waiting: u64,
    pub tex_mb: f64,
    pub compiling: u64,
}

#[cfg(windows)]
static WORLD_READINESS: std::sync::Mutex<WorldReadiness> = std::sync::Mutex::new(WorldReadiness {
    seq: 0,
    fps: 0.0,
    frame_ms: 0.0,
    prep_ms: 0.0,
    draws: 0.0,
    vram_used_mb: 0,
    vram_budget_mb: 0,
    heap_tex_due: 0,
    heap_tex_waiting: 0,
    levels_waiting: 0,
    tex_mb: 0.0,
    compiling: 0,
});

#[cfg(windows)]
pub(crate) fn update_world_readiness(mut snap: WorldReadiness) {
    let mut slot = WORLD_READINESS.lock().unwrap_or_else(|e| e.into_inner());
    snap.seq = slot.seq.wrapping_add(1);
    *slot = snap;
}

#[cfg(windows)]
pub fn world_readiness() -> WorldReadiness {
    *WORLD_READINESS.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
static DSTORAGE_PENDING_FN: std::sync::OnceLock<fn() -> u64> = std::sync::OnceLock::new();

#[cfg(windows)]
#[doc(hidden)]
pub fn register_dstorage_pending_fn(f: fn() -> u64) {
    let _ = DSTORAGE_PENDING_FN.set(f);
}

#[cfg(windows)]
pub(crate) fn dstorage_pending_diag() -> u64 {
    DSTORAGE_PENDING_FN.get().map_or(0, |f| f())
}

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
