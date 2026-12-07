//! Per-build verified hook table for S4 (`pager`, `streamed`, `pieces`,
//! `sparse`, `titleviews`, `dstorage::destinations`).
//!
//! Provenance: all 18 function RVAs, prologue byte sequences, RIP-relative
//! displacement offsets, 13 `+0x18 -> +0x38` load patches, internal helper
//! calls, and global RVAs below are verified verbatim against upstream
//! `Larp/larp-main/crates/larp-game/src/hooks.rs` (v1.2.0) for Xbox Series X
//! build `1.0.2.1` (BLAKE3 `b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).
//!
//! Note: `stream_band` (`+0x4F5_0520`) is intentionally NOT included (it cuts
//! streaming distance and violates the console-quality rule).

pub use victory_core::ls_streaming_hooks::{
    HookFn, LoadPatch, PiecesCalls, PiecesGlobals, PiecesHooks, ReadbackCalls, S4Hooks,
    StreamPagerHooks, StreamedChunksHooks,
};

use crate::subrender::SERIES_MASTER_BLAKE3;

/// Looks up the verified S4 streaming memory hook table for a known executable
/// by BLAKE3 hex hash.
pub fn s4_hooks(blake3_hex: &str) -> Option<&'static S4Hooks> {
    if blake3_hex.eq_ignore_ascii_case(SERIES_MASTER_BLAKE3) {
        Some(&SERIES_MASTER_S4_HOOKS)
    } else {
        None
    }
}

/// The 13 verified in-place load patches (`+0x18 -> +0x38`) for Xbox Series X `1.0.2.1`.
pub const SERIES_MASTER_PIECES_LOADS: &[LoadPatch] = &[
    // sub_140033CC0, twice.
    LoadPatch {
        name: "sub_140033CC0#1",
        rva: 0x0003_3EF9,
        old: &[0x48, 0x8B, 0x50, 0x18],
        new: &[0x48, 0x8B, 0x50, 0x38],
    },
    LoadPatch {
        name: "sub_140033CC0#2",
        rva: 0x0003_433E,
        old: &[0x49, 0x8B, 0x51, 0x18],
        new: &[0x49, 0x8B, 0x51, 0x38],
    },
    // sub_1409D3540.
    LoadPatch {
        name: "sub_1409D3540",
        rva: 0x009D_3995,
        old: &[0x48, 0x8B, 0x50, 0x18],
        new: &[0x48, 0x8B, 0x50, 0x38],
    },
    // xmem_vglass_draw_vertex_copy_q.
    LoadPatch {
        name: "xmem_vglass_draw_vertex_copy_q",
        rva: 0x00EF_5F6F,
        old: &[0x48, 0x8B, 0x50, 0x18],
        new: &[0x48, 0x8B, 0x50, 0x38],
    },
    // sub_14141F930.
    LoadPatch {
        name: "sub_14141F930",
        rva: 0x0142_01C5,
        old: &[0x48, 0x8B, 0x56, 0x18],
        new: &[0x48, 0x8B, 0x56, 0x38],
    },
    // sub_1439DAA00.
    LoadPatch {
        name: "sub_1439DAA00",
        rva: 0x039D_B069,
        old: &[0x49, 0x8B, 0x57, 0x18],
        new: &[0x49, 0x8B, 0x57, 0x38],
    },
    // xmem_vglass_entry_draw_vertex_copy_q.
    LoadPatch {
        name: "xmem_vglass_entry_draw_vertex_copy_q",
        rva: 0x039D_B2F6,
        old: &[0x48, 0x8B, 0x57, 0x18],
        new: &[0x48, 0x8B, 0x57, 0x38],
    },
    // gbuf_thread_ring_draw_all_q.
    LoadPatch {
        name: "gbuf_thread_ring_draw_all_q",
        rva: 0x03A0_0EFC,
        old: &[0x48, 0x8B, 0x50, 0x18],
        new: &[0x48, 0x8B, 0x50, 0x38],
    },
    // pass_geom_draw_vb_override_q (displacement at +4).
    LoadPatch {
        name: "pass_geom_draw_vb_override_q",
        rva: 0x043C_5937,
        old: &[0x49, 0x8B, 0x54, 0x24, 0x18],
        new: &[0x49, 0x8B, 0x54, 0x24, 0x38],
    },
    // gctx_bind_vpull_vb_and_ib_q.
    LoadPatch {
        name: "gctx_bind_vpull_vb_and_ib_q",
        rva: 0x04B9_5C27,
        old: &[0x48, 0x8B, 0x57, 0x18],
        new: &[0x48, 0x8B, 0x57, 0x38],
    },
    // pass_vfxvbuffer_draw_geom_cb.
    LoadPatch {
        name: "pass_vfxvbuffer_draw_geom_cb",
        rva: 0x04E9_6CBB,
        old: &[0x48, 0x8B, 0x50, 0x18],
        new: &[0x48, 0x8B, 0x50, 0x38],
    },
    // sub_144F80120.
    LoadPatch {
        name: "sub_144F80120",
        rva: 0x04F8_01C6,
        old: &[0x48, 0x8B, 0x50, 0x18],
        new: &[0x48, 0x8B, 0x50, 0x38],
    },
    // The compute setter's one caller.
    LoadPatch {
        name: "cctx_set_root_srv_caller",
        rva: 0x0325_A33B,
        old: &[0x48, 0x8B, 0x50, 0x18],
        new: &[0x48, 0x8B, 0x50, 0x38],
    },
];

/// Verified S4 hook table for Xbox Series X `1.0.2.1` (18 functions + 13 patches).
pub const SERIES_MASTER_S4_HOOKS: S4Hooks = S4Hooks {
    blake3: SERIES_MASTER_BLAKE3,
    pieces: PiecesHooks {
        create: HookFn {
            name: "gbuf_create_resource",
            rva: 0x0006_DC20,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        lock: HookFn {
            name: "tex_lock",
            rva: 0x0512_1690,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        graphics_root_view: HookFn {
            name: "gctx_set_root_srv",
            rva: 0x04F8_0240,
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
            rip_relative: &[],
        },
        compute_root_view: HookFn {
            name: "cctx_set_root_srv",
            rva: 0x0248_FF90,
            entry: &[0x4C, 0x8B, 0x0D, 0x29, 0xDB, 0x98, 0x07],
            rip_relative: &[3],
        },
        bvh_geometry: HookFn {
            name: "xmem_bvh_title_geometry_from_drawable_q",
            rva: 0x04EE_0430,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
            rip_relative: &[],
        },
        uav_alias: HookFn {
            name: "gbuf_uav_alias_slot_create_q",
            rva: 0x006E_B570,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        loads: SERIES_MASTER_PIECES_LOADS,
        calls: PiecesCalls {
            alloc_gpu_memory: 0x0247_4690,
            free_gpu_memory: 0x0010_86B0,
            wants_d3d_resource: 0x055A_C2B0,
            check_hresult: 0x04E9_B660,
            view_pool_alloc: 0x0006_DE60,
            transient_page_release: 0x04DA_9F50,
            plane_layout: 0x0512_1980,
            bits_per_element: 0x04D9_F3C0,
            new_rw: 0x006E_BAA0,
            alias_make_views: 0x006E_B6B0,
            alias_views_release: 0x0119_0230,
            buffer_release: 0x04FA_F600,
        },
        globals: PiecesGlobals {
            device: 0x075D_F048,
            device_main: 0x0875_9D00,
            resource_iid: 0x063F_A690,
            buffer_desc: 0x0615_C080,
            window_a: 0x09E1_DAC0,
            window_size: 0x09E1_DAC8,
            window_b: 0x09E1_DAD0,
            placed_vtable: 0x061E_0350,
            vertex_vtable: 0x065F_6FB0,
        },
        graphics_address_at: 0xDA40,
        graphics_size_at: 0xDA60,
        graphics_dirty_at: 0x24,
        graphics_page_at: 0x4_7A00,
        compute_address_at: 0xDAC0,
        compute_size_at: 0xDAE0,
        compute_dirty_at: 0x1_252C,
    },
    stream_pager: StreamPagerHooks {
        init: HookFn {
            name: "xmem_pager_init",
            rva: 0x01E6_C110,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            rip_relative: &[],
        },
        alloc_map: HookFn {
            name: "xmem_pager_alloc_resource_map",
            rva: 0x0014_C640,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        free_map: HookFn {
            name: "xmem_pager_free_resource_map",
            rva: 0x04F8_ED40,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
            rip_relative: &[],
        },
        span_encode: HookFn {
            name: "xmem_pager_span_encode",
            rva: 0x04FF_D920,
            entry: &[0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        readback_dest: HookFn {
            name: "xmem_readback_item_alloc_dest_q",
            rva: 0x0097_99E0,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
            rip_relative: &[],
        },
        readback_calls: ReadbackCalls {
            substitute: 0x0248_4B20,
            blocks: 0x0515_1F10,
            bits: 0x04D9_F3C0,
            getter: 0x0097_9BC0,
            set_getter: 0x0019_C380,
            copy_wanted: 0x04F6_68F0,
            new16: 0x04F9_7130,
            plain_size: 0x0097_9820,
        },
        lock: 0x071B_FAD8,
        lock_fn: 0x0000_4B40,
        unlock_fn: 0x04D9_DAB0,
        used: 0x098D_26D8,
        budget: 0x09C3_E060,
        starved: 0x098D_26D0,
        peak: 0x075D_DB98,
        categories: 0x098D_26E0,
        prereserved: 0x071B_F970,
        prereserved_size: 0x071B_F980,
        window_a: 0x09E1_DAC0,
        window_size: 0x09E1_DAC8,
        window_b: 0x09E1_DAD0,
    },
    streamed: StreamedChunksHooks {
        place: HookFn {
            name: "xmem_pager_writeback_ranges_if_unaliased_q",
            rva: 0x050F_75C0,
            entry: &[0x48, 0x8B, 0x05, 0xF9, 0x64, 0xD2, 0x04],
            rip_relative: &[3],
        },
        release: HookFn {
            name: "xmem_stream_free_single_chunk_q",
            rva: 0x04F8_EB60,
            entry: &[0x48, 0x81, 0xEC, 0x98, 0x00, 0x00, 0x00],
            rip_relative: &[],
        },
        release_map: HookFn {
            name: "xmem_resource_map_release_q",
            rva: 0x04F8_EA40,
            entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53],
            rip_relative: &[],
        },
        window_a: 0x09E1_DAC0,
        window_size: 0x09E1_DAC8,
        window_b: 0x09E1_DAD0,
        vertex_copy_fills: [
            HookFn {
                name: "gbuf_vertex_copy_fill_q",
                rva: 0x009B_1CC0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            HookFn {
                name: "gbuf_vertex_copy_fill_from_editor_q",
                rva: 0x00F8_33E0,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
            HookFn {
                name: "gbuf_vertex_copy_fill_b_q",
                rva: 0x0336_1680,
                entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
                rip_relative: &[],
            },
        ],
    },
    gbuf_release: HookFn {
        name: "gbuf_release",
        rva: 0x04FA_FDB0,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x40],
        rip_relative: &[],
    },
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn s4_hooks_series_master_counts_and_unique_rvas() {
        let h = s4_hooks(SERIES_MASTER_BLAKE3).expect("Series X 1.0.2.1 S4 table");
        assert!(s4_hooks("0000").is_none());
        assert_eq!(h.pieces.loads.len(), 13);

        let fn_rvas = [
            h.pieces.create.rva,
            h.pieces.lock.rva,
            h.pieces.graphics_root_view.rva,
            h.pieces.compute_root_view.rva,
            h.pieces.bvh_geometry.rva,
            h.pieces.uav_alias.rva,
            h.stream_pager.init.rva,
            h.stream_pager.alloc_map.rva,
            h.stream_pager.free_map.rva,
            h.stream_pager.span_encode.rva,
            h.stream_pager.readback_dest.rva,
            h.streamed.place.rva,
            h.streamed.release.rva,
            h.streamed.release_map.rva,
            h.streamed.vertex_copy_fills[0].rva,
            h.streamed.vertex_copy_fills[1].rva,
            h.streamed.vertex_copy_fills[2].rva,
            h.gbuf_release.rva,
        ];
        assert_eq!(fn_rvas.len(), 18);
        let uniq_fn: HashSet<usize> = fn_rvas.into_iter().collect();
        assert_eq!(uniq_fn.len(), 18, "all 18 S4 hook RVAs must be distinct");

        // Ensure stream_band (+0x04F5_0520) is NEVER present.
        assert!(!uniq_fn.contains(&0x04F5_0520));

        let mut uniq_loads = HashSet::new();
        for l in h.pieces.loads {
            assert_eq!(l.old.len(), l.new.len());
            assert_eq!(*l.old.last().unwrap(), 0x18);
            assert_eq!(*l.new.last().unwrap(), 0x38);
            assert!(uniq_loads.insert(l.rva));
            assert!(!uniq_fn.contains(&l.rva));
        }
        assert_eq!(uniq_loads.len(), 13);
    }
}
