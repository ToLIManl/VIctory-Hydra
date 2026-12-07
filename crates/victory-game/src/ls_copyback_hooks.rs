//! Per-build verified hook table for S7 (`VICTORY_LS_COPYBACK=1`).
//!
//! Provenance: all 12 RVAs, prologue byte sequences, call-site bytes, called
//! title functions, and global/TLS offsets below are verified verbatim against
//! `Larp/larp-main/crates/larp-game/src/hooks.rs` (v1.2.0) for Xbox Series X
//! build `1.0.2.1` (BLAKE3 `b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).

pub use victory_core::ls_copyback_hooks::{
    CallSite, CopyBackCalls, CopyBackGlobals, CopyBackHooks, HookFn, ReadbackCalls, WaterSetB,
};

use crate::subrender::SERIES_MASTER_BLAKE3;

/// Looks up the S7 copyback hook table for a known executable by BLAKE3 hex hash.
pub fn copyback_hooks(blake3_hex: &str) -> Option<&'static CopyBackHooks> {
    if blake3_hex.eq_ignore_ascii_case(SERIES_MASTER_BLAKE3) {
        Some(&SERIES_MASTER_COPYBACK_HOOKS)
    } else {
        None
    }
}

/// Verified S7 copyback hook table for Xbox Series X `1.0.2.1` (all 12 hooks).
pub const SERIES_MASTER_COPYBACK_HOOKS: CopyBackHooks = CopyBackHooks {
    blake3: SERIES_MASTER_BLAKE3,
    // push rsi, rdi, rbx; sub rsp, 20h.
    view_init: HookFn {
        name: "tex_rtgt_cpu_view_init_q",
        rva: 0x01FE_2E30,
        entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    // push r15, r14, rsi, rdi, rbp, rbx.
    views_setup: HookFn {
        name: "tex_water_query_cpu_views_setup_q",
        rva: 0x04F4_1850,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
        rip_relative: &[],
    },
    // push rsi, rdi; sub rsp, 38h.
    target_create: HookFn {
        name: "tex_water_uav_target_create_cpu_view_q",
        rva: 0x0291_3410,
        entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x38],
        rip_relative: &[],
    },
    // sub rsp, 28h; movsxd rax, [rip+disp] (replaced whole, never run again).
    targets_a_clear: HookFn {
        name: "tex_water_targets_a_clear_cpu_q",
        rva: 0x05EB_EA10,
        entry: &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x63, 0x05, 0xBD, 0x57, 0x7F, 0x01],
        rip_relative: &[],
    },
    // push rsi, rdi, rbx; sub rsp, 30h.
    copy_from_texture: HookFn {
        name: "gctx_copy_from_texture_memory_q",
        rva: 0x0097_9650,
        entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30],
        rip_relative: &[],
    },
    // push rsi; sub rsp, 20h.
    free_copy_dest: HookFn {
        name: "tex_readback_item_free_copy_dest_q",
        rva: 0x01F7_9130,
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    // push rsi, rdi, rbx; sub rsp, 30h.
    query_item_create: HookFn {
        name: "tex_water_query_item_create",
        rva: 0x0292_60E0,
        entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30],
        rip_relative: &[],
    },
    // Direct call to `tex_cpu_address_of_q` inside `tex_water_query_readback_step_q`.
    query_read: CallSite {
        name: "tex_water_query_readback_step_q(call tex_cpu_address_of_q)",
        rva: 0x0149_1356,
        bytes: [0xE8, 0xE5, 0x15, 0xB4, 0x03],
    },
    calls: CopyBackCalls {
        bits_per_element: 0x04D9_F3C0,
        thread_id: 0x0000_63F0,
        uav_target_create: 0x0291_34E0,
        uav_target_create_square: 0x0291_34B0,
        query_item_buffer: 0x01FB_66C0,
        fill_watersystemheightmap: 0x000B_4760,
        fill_heightmap_bc7: 0x000B_46E0,
        fill_rgba8_256x128: 0x000B_4670,
        gpu_address: 0x04EC_C8F0,
        cmdlist_begin: 0x0018_8430,
        free: 0x04D9_C130,
    },
    globals: CopyBackGlobals {
        region_map_layout: 0x07EC_8940,
        views: [0x07ED_03D0, 0x07EC_8950, 0x07ED_0410],
        query_sampler: 0x07EC_8678,
        query_scale: 0x0A91_D740,
        context_list: 0x0001_27C8,
        context_begin: 0x0001_2780,
        tls_thread_id: 0x1438,
        tls_thread_id_set: 0x1440,
    },
    // push r15, r14, r13, r12.
    region_sample: HookFn {
        name: "tex_water_region_map_sample_q",
        rva: 0x051D_CFF0,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
        rip_relative: &[],
    },
    // push r14, rsi, rdi, rbp, rbx.
    set_b_sample: HookFn {
        name: "tex_water_set_b_sample_cpu",
        rva: 0x0004_7640,
        entry: &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53],
        rip_relative: &[],
    },
    set_b: WaterSetB {
        slot: 0x07B9_9A38,
        kinds: [
            (0x07B9_96B0, 0x40, 1),
            (0x07B9_9770, 0x78, 2),
            (0x07B9_98D8, 0x40, 1),
        ],
        record: 0x38,
        pointers: [0x10, 0x28],
        written: 0x30,
    },
    // push r15, r14, r13.
    set_a_sample: HookFn {
        name: "tex_water_query_sample_set_a_q",
        rva: 0x0124_E100,
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    set_a_pointers: &[0x20, 0x38, 0x60, 0x78, 0xA0, 0xB8],
    // Six pushes (r15, r14, rsi, rdi, rbp, rbx).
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
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn s7_copyback_hooks_lookup_and_uniqueness() {
        assert!(copyback_hooks(SERIES_MASTER_BLAKE3).is_some());
        assert!(copyback_hooks(&SERIES_MASTER_BLAKE3.to_uppercase()).is_some());
        assert!(copyback_hooks("0000").is_none());

        let t = &SERIES_MASTER_COPYBACK_HOOKS;
        let all = t.all_rvas();
        assert_eq!(all.len(), 12);

        let mut seen = HashSet::new();
        for (name, rva) in all {
            assert!(rva > 0, "{name} has zero RVA");
            assert!(seen.insert(rva), "duplicate S7 RVA {rva:#x} ({name})");
        }
        // Verify zero collisions with S2 hook table.
        let s2 = &crate::ls_buf_hooks::SERIES_MASTER_S2_HOOKS;
        let s2_rvas = [
            s2.gbuf_create_resource.rva,
            s2.gbuf_release.rva,
            s2.gbuf_release_parts.rva,
            s2.gbuf_ring_fill.rva,
            s2.tex_lock.rva,
            s2.tex_unlock.rva,
            s2.taken_rings[0].rva,
            s2.taken_rings[1].rva,
            s2.taken_rings[2].rva,
            s2.taken_rings[3].rva,
            s2.object_rings[0].rva,
            s2.gbuf_ring_lock_write.rva,
            s2.gctx_set_root_srv.rva,
            s2.cctx_set_root_srv.rva,
            s2.wc_heap_alloc.rva,
            s2.wc_heap_free.rva,
        ];
        for rva in s2_rvas {
            assert!(!seen.contains(&rva), "S7 hook collides with S2 RVA {rva:#x}");
        }
        // Verify call_site opcode is direct E8 rel32.
        assert_eq!(t.query_read.bytes[0], 0xE8);
        assert_eq!(t.query_read.rva, 0x0149_1356);
    }
}
