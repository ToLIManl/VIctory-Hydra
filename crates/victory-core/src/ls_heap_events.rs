//! Pure schema types for S3 (`heapfeed` / `heap_events`) title hooks, globals,
//! and cross-crate event bridging.
//!
//! Shared between `victory-game` (per-build verified RVAs, prologues, and
//! `.data` structure offsets from `larp-main/crates/larp-game/src/hooks.rs`),
//! `victory-loader` (`ls_heap_events` runtime detour installer & 17+1
//! wrappers), and `apps/victory` (wiring into `victory-hle::heapfeed`), without
//! introducing circular crate dependencies.

pub use crate::ls_buf_hooks::HookFn;

/// What the title's announcement was (mirrors `victory_gpu::heapfeed::Event` 1:1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HeapEventKind {
    /// A cache write-back of cached heap memory.
    WriteBack = 0,
    /// The frame heaps' flip: what was allocated after the write-back job.
    Flip = 1,
    /// A transient page released.
    TransientRelease = 2,
    /// A kept transient page at a kick, up to its cursor.
    TransientKick = 3,
    /// A transient page its context retired and still holds, at the enqueue
    /// of lists that read it.
    TransientRetired = 4,
    /// The material constants pool.
    Material = 5,
    /// The record pool.
    RecordPool = 6,
    /// The instance lists a view's finish job fills (frame heap 5).
    InstanceLists = 7,
    /// A write of the layer's own into title memory.
    Layer = 8,
}

/// A named part of the heap's title memory, `[from, to)`, for diagnostics
/// reporting (mirrors `victory_gpu::heapfeed::Region` 1:1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapRegion {
    pub name: &'static str,
    pub from: usize,
    pub to: usize,
}

/// All per-build S3 heap-event detours and title structure offsets for one
/// exact executable (`larp-main/crates/larp-game/src/hooks.rs::HeapEvents`).
#[derive(Debug, Clone, Copy)]
pub struct HeapEvents {
    pub blake3: &'static str,
    /// `xmem_cache_writeback_range(address, len) -> u64`.
    pub writeback: HookFn,
    /// `frameheap_flip() -> u64`.
    pub flip: HookFn,
    /// `frame_gpuqueue_enqueue_lists(batch, ...) -> u64`.
    pub enqueue_lists: HookFn,
    /// `frame_gpuqueue_enqueue_batch(queue, batch, ...) -> u64`.
    pub enqueue_batch: HookFn,
    /// `frame_gpuqueue_discard_batch_items_q(queue, batch) -> u64`.
    pub discard_batch: HookFn,
    /// `gctx_kick_q(cmdbuf, &token, ctx) -> u64`.
    pub kick: HookFn,
    /// `cctx_kick_async_q(cmdbuf, &token, cctx) -> u64`.
    pub kick_async: HookFn,
    /// `gctx_end_phase_submit(ctx) -> u64`.
    pub end_phase_submit: HookFn,
    /// `gbuf_material_cb_instances_create_q(material) -> u64`.
    pub material_create: HookFn,
    /// `gbuf_material_set_cb_param_q(material, param, source, size) -> u64`.
    pub material_set_param: HookFn,
    /// `gbuf_material_copy_param_q(material, param, source, source_param) -> u64`.
    pub material_copy_param: HookFn,
    /// `gbuf_material_set_texture_index_q(material, slot) -> u64`.
    pub material_set_texture: HookFn,
    /// `gbuf_material_rebuild_texture_indices_q(material) -> u64`.
    pub material_rebuild_textures: HookFn,
    /// `gbuf_material_bind_instances_q(material, ctx, descriptor) -> u64`.
    pub material_bind: HookFn,
    /// `sub_144EE0570(geometry, record, ..)` (diagnostics builds only).
    pub hit_record: HookFn,
    pub hit_table_at: usize,
    /// `gpupool_record48_rebuild_q(set) -> u64`.
    pub record_rebuild: HookFn,
    /// `drawpacket_build(item, model, a, b, e) -> u64`.
    pub drawpacket_build: HookFn,
    /// `frameheap_view_finish_fill_items(vis) -> u64` (includes `without_unheld`).
    pub view_finish: HookFn,
    pub view_items: ViewItems,
    pub frame_heaps: FrameHeapGlobals,
    pub transient: TransientPages,
    pub materials: MaterialInstances,
    pub record_pool: RecordPool,
    /// Offset in the drawpacket item of the 92-byte record's address, and
    /// the record's size.
    pub draw_record_at: usize,
    pub draw_record: usize,
}

/// The instance lists a view's finish job fills on the CPU
/// (`HeapEvents::view_finish`), as the title's structures hold them, plus the
/// frame's instance hash map (`without_unheld`).
#[derive(Debug, Clone, Copy)]
pub struct ViewItems {
    pub view_at: usize,
    pub lists: usize,
    pub list_stride: usize,
    pub count_at: usize,
    pub entries_at: usize,
    pub entry: usize,
    pub entry_entity_at: usize,
    pub skip_at: usize,
    pub skip_bit: u8,
    pub item_count_at: usize,
    pub items_at: usize,
    pub items_most: usize,
    pub item_key_at: usize,
    pub view_shift: u32,
    pub sub_shift: u32,
    pub sub_mask: u32,
    pub lod_lists_at: usize,
    pub lods: usize,
    pub list_entry: usize,
    pub record_count_at: usize,
    pub map: usize,
    pub map_group: usize,
    pub entry_object_at: usize,
    pub pool_at: usize,
    pub pools: usize,
    pub pool_stride_at: usize,
    pub pool_generations_at: usize,
}

/// The frame heaps as the title's globals hold them (offsets in the image),
/// valid once `frameheap_init_layout` has run.
#[derive(Debug, Clone, Copy)]
pub struct FrameHeapGlobals {
    pub base: usize,
    pub state: usize,
    pub buffers: usize,
    pub buffer_stride: usize,
    pub buffer_slots: usize,
    pub sizes: usize,
    pub counts: usize,
    pub written_back: [usize; 3],
    pub cards: [usize; 1],
    pub gpupool: usize,
    pub gpupool_size: usize,
}

/// The transient pool (R2) and what the enqueues read of its pages.
#[derive(Debug, Clone, Copy)]
pub struct TransientPages {
    pub pool_base: usize,
    pub pool_size: usize,
    pub page_count: usize,
    pub page_size: usize,
    pub batch_entries_at: usize,
    pub entry_next_at: usize,
    pub entry_freed_at: usize,
    pub page_next_at: usize,
    pub page_memory_at: usize,
    pub entry_taken_at: usize,
    pub page_next_taken_at: usize,
    pub page_at: usize,
    pub cursor_at: usize,
    pub left_at: usize,
    pub trim: usize,
    pub context_cmdbuf_at: usize,
    pub submit_flag_at: usize,
    pub submit_flag: u8,
}

/// A material's constant instances in the matcb pool.
#[derive(Debug, Clone, Copy)]
pub struct MaterialInstances {
    pub handles_at: usize,
    pub handle: usize,
    pub stamp_at: usize,
    pub block_count_at: usize,
    pub block_sizes_at: usize,
    pub params_at: usize,
    pub param_stride: usize,
    pub param_block_at: usize,
    pub param_kind_at: usize,
    pub param_constant: u8,
    pub table_slots_at: usize,
    pub table_slot: usize,
    pub view_index_base: usize,
    pub bind_root_at: usize,
    pub bind_view_at: usize,
    pub bind_textures_at: usize,
    pub no_root_constant: u8,
}

/// The record pool (R3) as `gpupool_record48_rebuild_q` writes it.
#[derive(Debug, Clone, Copy)]
pub struct RecordPool {
    pub rebuild_at: usize,
    pub index_mask: u64,
    pub pool: usize,
    pub records_at: usize,
    pub stride_at: usize,
    pub record: usize,
}
