//! Pure schema types for S4 (`pager`, `streamed`, `pieces`, `sparse`,
//! `titleviews`, `dstorage::destinations`) title hooks and in-place `+0x18 -> +0x38`
//! load patches.
//!
//! Shared between `victory-game` (per-build verified RVAs & prologues),
//! `victory-loader` (`ls_streaming_hooks` runtime installer & replacements),
//! and `apps/victory` (wiring to `victory-hle` / `victory-gpu`), without
//! introducing circular crate dependencies.

pub use crate::ls_buf_hooks::HookFn;

/// An in-place instruction patch rewriting a `+0x18` buffer memory load to
/// `+0x38` (the piece's GPU address).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadPatch {
    pub name: &'static str,
    pub rva: usize,
    pub old: &'static [u8],
    pub new: &'static [u8],
}

/// Internal title functions called by the S4 `pieces` replacements (never patched).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PiecesCalls {
    pub alloc_gpu_memory: usize,
    pub free_gpu_memory: usize,
    pub wants_d3d_resource: usize,
    pub check_hresult: usize,
    pub view_pool_alloc: usize,
    pub transient_page_release: usize,
    pub plane_layout: usize,
    pub bits_per_element: usize,
    pub new_rw: usize,
    pub alias_make_views: usize,
    pub alias_views_release: usize,
    pub buffer_release: usize,
}

/// Title global RVAs read by the S4 `pieces` replacements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PiecesGlobals {
    pub device: usize,
    pub device_main: usize,
    pub resource_iid: usize,
    pub buffer_desc: usize,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    pub placed_vtable: usize,
    pub vertex_vtable: usize,
}

/// Per-build S4 `pieces` replacement table (6 functions + 13 `+0x18 -> +0x38` loads).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PiecesHooks {
    pub create: HookFn,
    pub lock: HookFn,
    pub graphics_root_view: HookFn,
    pub compute_root_view: HookFn,
    pub bvh_geometry: HookFn,
    pub uav_alias: HookFn,
    pub loads: &'static [LoadPatch],
    pub calls: PiecesCalls,
    pub globals: PiecesGlobals,
    pub graphics_address_at: usize,
    pub graphics_size_at: usize,
    pub graphics_dirty_at: usize,
    pub graphics_page_at: usize,
    pub compute_address_at: usize,
    pub compute_size_at: usize,
    pub compute_dirty_at: usize,
}

/// Internal title functions called by the `xmem_readback_item_alloc_dest_q` replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadbackCalls {
    pub substitute: usize,
    pub blocks: usize,
    pub bits: usize,
    pub getter: usize,
    pub set_getter: usize,
    pub copy_wanted: usize,
    pub new16: usize,
    pub plain_size: usize,
}

/// Per-build S4 `stream_pager` replacement table (5 functions + globals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamPagerHooks {
    pub init: HookFn,
    pub alloc_map: HookFn,
    pub free_map: HookFn,
    pub span_encode: HookFn,
    pub readback_dest: HookFn,
    pub readback_calls: ReadbackCalls,
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    pub categories: usize,
    pub prereserved: usize,
    pub prereserved_size: usize,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
}

/// Per-build S4 `streamed_final` hook table (1 replace + 5 detours + window globals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamedChunksHooks {
    pub place: HookFn,
    pub release: HookFn,
    pub release_map: HookFn,
    pub window_a: usize,
    pub window_size: usize,
    pub window_b: usize,
    pub vertex_copy_fills: [HookFn; 3],
}

/// All per-build S4 hook tables for one exact executable (18 functions + 13 patches).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S4Hooks {
    pub blake3: &'static str,
    pub pieces: PiecesHooks,
    pub stream_pager: StreamPagerHooks,
    pub streamed: StreamedChunksHooks,
    /// Shared `gbuf_release(buffer)` (`0x04FA_FDB0`): chained through S2
    /// `ls_buf_hooks::register_pieces_ended_cb` when S2 claimed it, or
    /// detoured directly by S4 when S2 is OFF.
    pub gbuf_release: HookFn,
}

/// Pager window triple passed across the `victory-loader` -> `victory-gpu` callback boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S4Windows {
    pub cpu: usize,
    pub size: usize,
    pub gpu: usize,
}

/// Title pager lock & counter addresses passed to `pager::install`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S4PagerTitle {
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    pub categories: usize,
}
