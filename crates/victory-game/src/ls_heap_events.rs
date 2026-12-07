//! Per-build verified hook table for S3 (`heapfeed` / `heap_events` /
//! `without_unheld`).
//!
//! Provenance: all 17 production RVAs, 1 diagnostics RVA (`hit_record`),
//! prologue byte sequences, RIP-relative displacement offsets (`flip`
//! `0x0267_84B0` offset `[3]`), and `.data` structure offsets are copied
//! verbatim from `Larp/larp-main/crates/larp-game/src/hooks.rs` (v1.2.0) for
//! Xbox Series X build `1.0.2.1` (BLAKE3
//! `b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).

pub use victory_core::ls_heap_events::{
    FrameHeapGlobals, HeapEvents, HookFn, MaterialInstances, RecordPool, TransientPages, ViewItems,
};

use crate::subrender::SERIES_MASTER_BLAKE3;

/// Looks up the S3 heap-events hook table for a known executable by BLAKE3 hex hash.
pub fn heap_events(blake3_hex: &str) -> Option<&'static HeapEvents> {
    if blake3_hex.eq_ignore_ascii_case(SERIES_MASTER_BLAKE3) {
        Some(&SERIES_MASTER_HEAP_EVENTS)
    } else {
        None
    }
}

/// Verified S3 heap-events hook table for Xbox Series X `1.0.2.1`.
pub const SERIES_MASTER_HEAP_EVENTS: HeapEvents = HeapEvents {
    blake3: SERIES_MASTER_BLAKE3,
    // lea rax, [rdx+rcx-1].
    writeback: HookFn {
        name: "xmem_cache_writeback_range",
        rva: 0x04E4_B670,
        entry: &[0x48, 0x8D, 0x44, 0x0A, 0xFF],
        rip_relative: &[],
    },
    // movzx eax, byte [rip+...] (a buffer index), RIP-relative at byte +3.
    flip: HookFn {
        name: "frameheap_flip",
        rva: 0x0267_84B0,
        entry: &[0x0F, 0xB6, 0x05, 0x4D, 0x5E, 0x13, 0x05],
        rip_relative: &[3],
    },
    // push r15, r14, r13.
    enqueue_lists: HookFn {
        name: "frame_gpuqueue_enqueue_lists",
        rva: 0x002A_42D0,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    enqueue_batch: HookFn {
        name: "frame_gpuqueue_enqueue_batch",
        rva: 0x0060_7530,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    discard_batch: HookFn {
        name: "frame_gpuqueue_discard_batch_items_q",
        rva: 0x001F_6130,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    // push r15, r14, rsi.
    kick: HookFn {
        name: "gctx_kick_q",
        rva: 0x0005_7300,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
        rip_relative: &[],
    },
    // push r15, r14, rsi.
    kick_async: HookFn {
        name: "cctx_kick_async_q",
        rva: 0x0009_4460,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
        rip_relative: &[],
    },
    // push rsi, rbx; sub rsp, 28h.
    end_phase_submit: HookFn {
        name: "gctx_end_phase_submit",
        rva: 0x0006_0780,
        entry: &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    material_create: HookFn {
        name: "gbuf_material_cb_instances_create_q",
        rva: 0x04F9_66A0,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    material_set_param: HookFn {
        name: "gbuf_material_set_cb_param_q",
        rva: 0x04F9_6890,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    // push r15, r14, r12.
    material_copy_param: HookFn {
        name: "gbuf_material_copy_param_q",
        rva: 0x0128_08C0,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
        rip_relative: &[],
    },
    // push r15, r14, r12.
    material_set_texture: HookFn {
        name: "gbuf_material_set_texture_index_q",
        rva: 0x04F6_69B0,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
        rip_relative: &[],
    },
    // push rbp, r15, r14.
    material_rebuild_textures: HookFn {
        name: "gbuf_material_rebuild_texture_indices_q",
        rva: 0x0249_A790,
        entry: &[0x55, 0x41, 0x57, 0x41, 0x56],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    material_bind: HookFn {
        name: "gbuf_material_bind_instances_q",
        rva: 0x04DA_8BD0,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    hit_record: HookFn {
        name: "hit_record_builder (sub_144EE0570)",
        rva: 0x04EE_0570,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    hit_table_at: 64,
    // push r14, rsi, rdi, rbx.
    record_rebuild: HookFn {
        name: "gpupool_record48_rebuild_q",
        rva: 0x04F3_F640,
        entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    drawpacket_build: HookFn {
        name: "drawpacket_build",
        rva: 0x035A_3B80,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    // push r15, r14, r13.
    view_finish: HookFn {
        name: "frameheap_view_finish_fill_items",
        rva: 0x0003_1890,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    view_items: ViewItems {
        view_at: 0x184,
        lists: 0x0856_3F08,
        list_stride: 16,
        count_at: 4,
        entries_at: 8,
        entry: 24,
        entry_entity_at: 8,
        skip_at: 0x33C,
        skip_bit: 4,
        item_count_at: 0x2B0,
        items_at: 0x160,
        items_most: 23,
        item_key_at: 0xA0,
        view_shift: 25,
        sub_shift: 23,
        sub_mask: 3,
        lod_lists_at: 0x28,
        lods: 4,
        list_entry: 4,
        record_count_at: 32,
        map: 0x0876_FC48,
        map_group: 0x90,
        entry_object_at: 0,
        pool_at: 0x30,
        pools: 0x0ABB_E7C0,
        pool_stride_at: 8,
        pool_generations_at: 0x28,
    },
    frame_heaps: FrameHeapGlobals {
        base: 0x077A_E310,
        state: 0x077A_E340,
        buffers: 0x077A_E1D0,
        buffer_stride: 0x18,
        buffer_slots: 3,
        sizes: 0x077A_E260,
        counts: 0x077A_E280,
        written_back: [1, 2, 3],
        cards: [4],
        gpupool: 0x077A_E390,
        gpupool_size: 0x077A_E398,
    },
    transient: TransientPages {
        pool_base: 0x075D_F1B8,
        pool_size: 0x075D_F1D0,
        page_count: 0x075D_F1C8,
        page_size: 0x075D_F1CC,
        batch_entries_at: 0x58,
        entry_next_at: 0x70,
        entry_freed_at: 0x68,
        page_next_at: 0x38,
        page_memory_at: 0x10,
        entry_taken_at: 0x60,
        page_next_taken_at: 0x30,
        page_at: 0x88,
        cursor_at: 0x90,
        left_at: 0x98,
        trim: 0x80,
        context_cmdbuf_at: 0x1_2780,
        submit_flag_at: 0xC,
        submit_flag: 1,
    },
    materials: MaterialInstances {
        handles_at: 0x30,
        handle: 16,
        stamp_at: 8,
        block_count_at: 0,
        block_sizes_at: 24,
        params_at: 80,
        param_stride: 16,
        param_block_at: 8,
        param_kind_at: 12,
        param_constant: 3,
        table_slots_at: 3325,
        table_slot: 4,
        view_index_base: 0x0A94_3AA8,
        bind_root_at: 0,
        bind_view_at: 1,
        bind_textures_at: 2,
        no_root_constant: 0xFF,
    },
    record_pool: RecordPool {
        rebuild_at: 16,
        index_mask: 0x3F_FFFF,
        pool: 0x08F2_37C8,
        records_at: 16,
        stride_at: 32,
        record: 48,
    },
    draw_record_at: 0x60,
    draw_record: 92,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn series_master_heap_events_rvas_unique_and_disjoint_from_s2() {
        let t = heap_events(SERIES_MASTER_BLAKE3).expect("1.0.2.1 build must resolve");
        let prod = [
            t.writeback.rva,
            t.flip.rva,
            t.enqueue_lists.rva,
            t.enqueue_batch.rva,
            t.discard_batch.rva,
            t.kick.rva,
            t.kick_async.rva,
            t.end_phase_submit.rva,
            t.material_create.rva,
            t.material_set_param.rva,
            t.material_copy_param.rva,
            t.material_set_texture.rva,
            t.material_rebuild_textures.rva,
            t.material_bind.rva,
            t.record_rebuild.rva,
            t.drawpacket_build.rva,
            t.view_finish.rva,
        ];
        let mut set = HashSet::new();
        for rva in prod {
            assert!(set.insert(rva), "duplicate production RVA {rva:#x}");
        }
        assert!(set.insert(t.hit_record.rva), "hit_record RVA collides");
        assert_eq!(set.len(), 18);

        let s2 = crate::ls_buf_hooks::s2_hooks(SERIES_MASTER_BLAKE3).unwrap();
        let mut s2_rvas = vec![
            s2.gbuf_create_resource.rva,
            s2.gbuf_release.rva,
            s2.gbuf_release_parts.rva,
            s2.gbuf_ring_fill.rva,
            s2.tex_lock.rva,
            s2.tex_unlock.rva,
            s2.gbuf_ring_lock_write.rva,
            s2.gctx_set_root_srv.rva,
            s2.cctx_set_root_srv.rva,
            s2.wc_heap_alloc.rva,
            s2.wc_heap_free.rva,
        ];
        s2_rvas.extend(s2.taken_rings.iter().map(|h| h.rva));
        s2_rvas.extend(s2.object_rings.iter().map(|h| h.rva));
        for rva in s2_rvas {
            assert!(!set.contains(&rva), "S3 collides with S2 RVA {rva:#x}");
        }
    }
}
