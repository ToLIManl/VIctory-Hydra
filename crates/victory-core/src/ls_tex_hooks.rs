//! Pure schema types for S5 (`ls_texevents` / `mips` / `texheap` / `formatviews`)
//! title hooks: the 25 `mips::install` sites (23 full function replacements +
//! 2 call sites), `tex_bink_writeback_frame_planes`, shared `tex_unlock`, and
//! the 7 diagnostics-only `mip_counts` detours.
//!
//! Shared between `victory-game` (per-build verified RVAs & prologues),
//! `victory-loader` (`ls_mips` & `ls_tex_hooks` runtime installers), and
//! `apps/victory` (wiring to `victory-hle` / `victory-gpu`), without
//! introducing circular crate dependencies.

pub use crate::ls_buf_hooks::HookFn;

/// A direct `call rel32` site in title code: where it is and its five bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CallSite {
    pub name: &'static str,
    pub rva: usize,
    pub bytes: [u8; 5],
}

/// A CPU sampler view's fill: the view (its address: +8 the texels'
/// address, +16 width | height << 32, +24 the layout object), where the fill
/// finds its texture, and which of `g_tex_cpu_view_layouts_q` it gives the
/// view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewFill {
    pub function: HookFn,
    pub view: usize,
    pub texture: ViewTexture,
    pub layout: ViewLayout,
}

/// Where a fill finds its texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewTexture {
    /// The title's global that holds it.
    Global(usize),
    /// A getter of no argument; `thrice`: called to test, then for the
    /// texture, then for the texture whose swizzle picks the layout.
    Getter { call: usize, thrice: bool },
}

/// The fill's entry of `g_tex_cpu_view_layouts_q` (10 more for a texture of
/// swizzle mode 9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewLayout {
    Fixed(usize),
    /// Entry `at` for a texture `height` rows high (the view's height then
    /// the constant), else `otherwise`.
    ByHeight {
        height: u16,
        at: usize,
        otherwise: usize,
    },
}

/// Title functions the `mips` replacements call, by offset in the image; each
/// signature as read in the database.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MipsCalls {
    pub pool_release: usize,
    pub round_size: usize,
    pub file_offset: usize,
    pub file_object: usize,
    pub read: usize,
    pub issued_seq: usize,
    pub create_texture: usize,
    pub name_hash: usize,
    pub take_storage: usize,
    pub release_ref: usize,
    pub set_min_mip: usize,
    pub slot_set_min_mip: usize,
    pub level_bytes: usize,
    pub requested_bytes: usize,
    pub push_free: usize,
    pub d3d_desc: usize,
    pub view_alloc: usize,
    pub create_srv: usize,
    pub view_desc: usize,
    pub create_placed_srv: usize,
    pub publish_record: usize,
    pub dict_ready: usize,
    pub texture_by_hash: usize,
    pub readback_item: usize,
    pub item_free_dest: usize,
    pub item_free: usize,
    pub bits_per_element: usize,
    pub linear_offset: usize,
    pub tls_init: usize,
    pub place_base: usize,
    pub needs_state_track: usize,
    pub alloc_state_track: usize,
    pub plain_size: usize,
    pub create_resource: usize,
    pub view_init: usize,
    pub view_params_clamp: usize,
    pub cpu_address_of: usize,
    pub release_parts: usize,
    pub readback_sync_level: usize,
    pub new16: usize,
    pub item_free_source: usize,
    pub array_reserve: usize,
    pub row_pitch: usize,
    pub slice_pitch: usize,
    pub level_extent: usize,
    pub level_depth: usize,
    pub archetype_drawable: usize,
    pub alloc_aligned: usize,
    pub free: usize,
}

/// Title globals read by the `mips` replacements, by offset in the image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MipsGlobals {
    pub classes: usize,
    pub slots: usize,
    pub jobs_pending: usize,
    pub jobs_reading: usize,
    pub jobs_reading_tail: usize,
    pub tracked: usize,
    pub readback_done: usize,
    pub readback_dict: usize,
    pub readback_texture: usize,
    pub readback_item: usize,
    pub readback_table: usize,
    pub readback_hash: u64,
    pub tls_index: usize,
    pub loaded_vtable: usize,
    pub view_params_all: usize,
    pub virtual_free: usize,
    pub view_layouts: usize,
    pub layout_vtable: usize,
    pub default_view: usize,
    pub files: usize,
}

/// The 25 `mips::install` sites (23 full function replacements + 2 call sites)
/// plus the 50 called title helpers and 20 globals for one exact executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MipsHooks {
    pub blake3: &'static str,
    pub residency_update: HookFn,
    pub release_levels: HookFn,
    pub release_ready: HookFn,
    pub drop_ready: HookFn,
    pub swap_in: HookFn,
    pub slot_free_memory: HookFn,
    pub gpu_address: HookFn,
    pub write_view: HookFn,
    pub rewrite_view: HookFn,
    pub readback_once: HookFn,
    pub init_loaded: HookFn,
    pub release: HookFn,
    pub fills: [ViewFill; 8],
    pub bc_level0: HookFn,
    pub wind_levels: HookFn,
    pub rows_from_memory: HookFn,
    pub ramp_address: CallSite,
    pub ramp_layout: CallSite,
    pub calls: MipsCalls,
    pub globals: MipsGlobals,
}

/// Bink video plane write-back hook (`tex_bink_writeback_frame_planes`) and
/// verified player struct offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPlanesHooks {
    pub writeback: HookFn,
    pub no_textures_at: usize,
    pub state_at: usize,
    pub playing: u8,
    pub set_at: usize,
    pub sets_at: usize,
    pub set_stride: usize,
    pub plane_stride: usize,
    pub sets: u32,
    pub planes: u32,
}

/// Diagnostics-only mip streaming decision counters (7 detours + 13 globals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MipCountsHooks {
    pub add_entry: HookFn,
    pub eligible: HookFn,
    pub lower_caps: HookFn,
    pub expire: HookFn,
    pub release: HookFn,
    pub record_init: HookFn,
    pub set_band: HookFn,
    pub slots: usize,
    pub classes: usize,
    pub limits: usize,
    pub starved: usize,
    pub pressure: usize,
    pub reserve: usize,
    pub used: usize,
    pub budget: usize,
    pub step: usize,
    pub view: usize,
    pub scales: usize,
    pub mip_bias: usize,
    pub motion: usize,
}

/// All per-build S5 texture/mip hook tables for one exact executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct S5Hooks {
    pub blake3: &'static str,
    pub mips: MipsHooks,
    /// Shared `tex_unlock(lock)` (`0x04E8_ABE0`): chained through S2
    /// `ls_buf_hooks::register_texevents_unlock_cb` when S2 claimed it, or
    /// detoured directly by S5 when S2 is OFF.
    pub tex_unlock: HookFn,
    pub video_planes: VideoPlanesHooks,
    pub mip_counts: MipCountsHooks,
}

// ---------------------------------------------------------------------------
// Shared POD value types between `victory-loader`, `victory-gpu`, and `apps/victory`
// ---------------------------------------------------------------------------

/// How a mip handle's level set is laid out (`victory_gpu::mips::Kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MipsKind {
    Whole,
    InPlace,
}

/// What names a mip texture's content except its first level (`victory_gpu::mips::Content`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MipsContent {
    pub path: u32,
    pub index: u32,
}

/// A mip range the title asks for (`victory_gpu::mips::Range`).
#[derive(Clone, Copy, Debug)]
pub struct MipsRange {
    pub kind: MipsKind,
    pub texinfo: usize,
    pub class: u64,
    pub desc: [u32; 14],
    pub first: u32,
    pub size: u64,
    pub cpu_read: bool,
    pub shifted: bool,
    pub content: Option<MipsContent>,
}

/// Plain detiled image of a single mip level (`victory_gpu::mips::CpuImage`).
#[derive(Clone, Debug)]
pub struct MipsCpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub row_bytes: u32,
    pub rows: u32,
}

/// A loaded texture handed out at resource placement (`victory_gpu::mips::Loaded`).
#[derive(Clone, Copy, Debug)]
pub struct MipsLoaded {
    pub texture: usize,
    pub desc: [u32; 14],
    pub memory: usize,
    pub size: u64,
    pub row_prefix_len: usize,
}

/// Why `tex_bink_writeback_frame_planes` had no planes to upload (`victory_gpu::ls_texevents::VideoSkip`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoSkip {
    NoTextures,
    NotPlaying,
    SetIndex,
}

/// Diagnostics `mip_counts` title globals (`victory_gpu::ls_texevents::mips::Globals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MipCountsGlobals {
    pub slots: usize,
    pub classes: usize,
    pub limits: usize,
    pub starved: usize,
    pub pressure: usize,
    pub reserve: usize,
    pub used: usize,
    pub budget: usize,
    pub step: usize,
    pub view: usize,
    pub scales: usize,
    pub mip_bias: usize,
    pub motion: usize,
}
