//! Per-build verified S5 texture/mip hook tables (`ls_texevents`, `mips`,
//! `texheap`, `formatviews`) ported from `Larp/larp-main` v1.2.0
//! (`crates/larp-game/src/mips.rs` and `crates/larp-game/src/hooks.rs`).
//!
//! Covers:
//! - 25 `mips::install` sites (23 full function replacements + 2 direct call sites),
//!   50 called title helpers (`MipsCalls`), and 20 title globals (`MipsGlobals`)
//! - Shared `tex_unlock` (`0x04E8_ABE0`, chained through S2 when S2 is ON)
//! - Bink `tex_bink_writeback_frame_planes` (`0x0532_F140`) + player struct offsets
//! - 7 diagnostics-only `mip_counts` detours + 13 globals.
//!
//! Verified for Xbox Series master `1.0.2.1`
//! (`b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).

pub use victory_core::ls_tex_hooks::{
    CallSite, HookFn, MipCountsHooks, MipsCalls, MipsGlobals, MipsHooks, S5Hooks, VideoPlanesHooks,
    ViewFill, ViewLayout, ViewTexture,
};

const fn hook(name: &'static str, rva: usize, entry: &'static [u8], rip_relative: &'static [usize]) -> HookFn {
    HookFn { name, rva, entry, rip_relative }
}

const S5_HOOKS: &[S5Hooks] = &[S5Hooks {
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    mips: MipsHooks {
        blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
        // push r15, r14, r13, r12.
        residency_update: hook("tex_mip_residency_update_q", 0x0012_2CE0, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54], &[]),
        // push r14, rsi, rdi, rbx; sub rsp, 28h.
        release_levels: hook("tex_mip_release_levels_q", 0x0012_1C70, &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28], &[]),
        // push rsi; sub rsp, 20h; mov rsi, r8.
        release_ready: hook("tex_mip_release_ready_q", 0x04FD_2620, &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x4C, 0x89, 0xC6], &[]),
        // push r15, r14, rsi, rdi, rbp, rbx.
        drop_ready: hook("tex_mip_drop_ready_q", 0x04FD_26E0, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53], &[]),
        // push rsi, rdi, rbp, rbx; movzx eax, word [rcx+6].
        swap_in: hook("tex_mip_swap_in_levels", 0x043C_4BF0, &[0x56, 0x57, 0x55, 0x53, 0x0F, 0xB7, 0x41, 0x06], &[]),
        // push r15, r14, rsi, rdi, rbx.
        slot_free_memory: hook("tex_mip_slot_free_memory_q", 0x0516_B5D0, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53], &[]),
        // sub rsp, 28h; mov rax, rcx.
        gpu_address: hook("tex_get_gpu_address", 0x04EC_C8F0, &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xC8], &[]),
        // push r14, rsi, rdi, rbp, rbx.
        write_view: hook("desc_write_texture_srv", 0x0501_F530, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53], &[]),
        // push r14, rsi, rdi, rbp, rbx.
        rewrite_view: hook("desc_rewrite_texture_srv_mip_range", 0x04EC_C510, &[0x41, 0x56, 0x56, 0x57, 0x55, 0x53], &[]),
        // push r15, r14, r12, rsi, rdi, rbp, rbx.
        readback_once: hook("tex_hashed_texture_readback_once_q", 0x0012_3730, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53], &[]),
        // push rsi, rdi, rbp, rbx; sub rsp, 78h.
        init_loaded: hook("tex_init_loaded_q", 0x0032_5090, &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x78], &[]),
        // push rsi; sub rsp, 40h.
        release: hook("tex_release", 0x04FB_0460, &[0x56, 0x48, 0x83, 0xEC, 0x40], &[]),
        fills: [
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_rgba8_256x128_q",
                    0x000B_4670,
                    &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0x94, 0xBD, 0xE1, 0x07, 0x00],
                    &[],
                ),
                view: 0x07ED_0408,
                texture: ViewTexture::Global(0x07C8_4470),
                layout: ViewLayout::Fixed(8),
            },
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_heightmap_bc7_q",
                    0x000B_46E0,
                    &[0x56, 0x48, 0x83, 0xEC, 0x20],
                    &[],
                ),
                view: 0x07EC_8948,
                texture: ViewTexture::Getter { call: 0x05CD_6EE0, thrice: true },
                layout: ViewLayout::Fixed(0),
            },
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_watersystemheightmap_q",
                    0x000B_4760,
                    &[0x56, 0x48, 0x83, 0xEC, 0x20],
                    &[],
                ),
                view: 0x07ED_03C8,
                texture: ViewTexture::Getter { call: 0x0504_3E10, thrice: true },
                layout: ViewLayout::Fixed(2),
            },
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_efc05bbf_q",
                    0x001F_2960,
                    &[0x56, 0x48, 0x83, 0xEC, 0x20],
                    &[],
                ),
                view: 0x07EC_EB48,
                texture: ViewTexture::Getter { call: 0x0504_3D40, thrice: true },
                layout: ViewLayout::Fixed(3),
            },
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_9eaefcc6_q",
                    0x002D_EC90,
                    &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0x94, 0x17, 0xBF, 0x07, 0x00],
                    &[],
                ),
                view: 0x07ED_0428,
                texture: ViewTexture::Global(0x07C8_4480),
                layout: ViewLayout::Fixed(9),
            },
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_98d5b7cd_q",
                    0x02E7_8200,
                    &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0xC4, 0x1F, 0x05, 0x05, 0x00],
                    &[],
                ),
                view: 0x07EC_A1C8,
                texture: ViewTexture::Getter { call: 0x0504_3D70, thrice: false },
                layout: ViewLayout::ByHeight { height: 2112, at: 0, otherwise: 5 },
            },
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_f8abfe2d_q",
                    0x02E7_82A0,
                    &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0xA4, 0x37, 0x05, 0x05, 0x00],
                    &[],
                ),
                view: 0x07EC_BA48,
                texture: ViewTexture::Getter { call: 0x0504_3CE0, thrice: false },
                layout: ViewLayout::ByHeight { height: 2112, at: 1, otherwise: 6 },
            },
            ViewFill {
                function: hook(
                    "tex_cpu_view_fill_230beef4_q",
                    0x02E7_8340,
                    &[0x48, 0x83, 0xEC, 0x28, 0x48, 0x83, 0x3D, 0xA4, 0x80, 0x05, 0x05, 0x00],
                    &[],
                ),
                view: 0x07ED_03E8,
                texture: ViewTexture::Getter { call: 0x0504_3D10, thrice: false },
                layout: ViewLayout::ByHeight { height: 1056, at: 4, otherwise: 7 },
            },
        ],
        // push rsi, rdi; sub rsp, 28h.
        bc_level0: hook("tex_bc_readback_sync_level0_q", 0x056E_1990, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28], &[]),
        // push r15, r14, rsi.
        wind_levels: hook("tex_wind_entry_level_readbacks_create_q", 0x0097_82F0, &[0x41, 0x57, 0x41, 0x56, 0x56], &[]),
        // push rbp, r15, r14.
        rows_from_memory: hook("tex_rows_u32_read_from_memory_q", 0x0404_D770, &[0x55, 0x41, 0x57, 0x41, 0x56], &[]),
        ramp_address: CallSite {
            name: "tex_colour_ramp_sample_cpu_q -> tex_cpu_address_of_q",
            rva: 0x0077_A75D,
            bytes: [0xE8, 0xDE, 0x81, 0x85, 0x04],
        },
        ramp_layout: CallSite {
            name: "tex_colour_ramp_sample_cpu_q -> tex_xg_layout_create_q",
            rva: 0x0077_A876,
            bytes: [0xE8, 0x45, 0xF3, 0x1F, 0x00],
        },
        calls: MipsCalls {
            pool_release: 0x0221_C130,
            round_size: 0x04FD_2840,
            file_offset: 0x04ED_31E0,
            file_object: 0x055C_4FE0,
            read: 0x0019_41B0,
            issued_seq: 0x0019_40C0,
            create_texture: 0x0520_4E60,
            name_hash: 0x050E_2130,
            take_storage: 0x0545_4CA0,
            release_ref: 0x04FB_0380,
            set_min_mip: 0x0555_EB70,
            slot_set_min_mip: 0x04EC_C4F0,
            level_bytes: 0x03BD_D2C0,
            requested_bytes: 0x043C_5080,
            push_free: 0x0516_B6B0,
            d3d_desc: 0x04EC_C7F0,
            view_alloc: 0x0006_DE60,
            create_srv: 0x0016_4EE0,
            view_desc: 0x04EC_C890,
            create_placed_srv: 0x04EC_C800,
            publish_record: 0x04EC_C830,
            dict_ready: 0x04E3_EE00,
            texture_by_hash: 0x002E_7220,
            readback_item: 0x05CA_C460,
            item_free_dest: 0x01F7_9130,
            item_free: 0x018E_F680,
            bits_per_element: 0x04D9_F3C0,
            linear_offset: 0x0248_4B50,
            tls_init: 0x055D_B994,
            place_base: 0x04EC_5580,
            needs_state_track: 0x04EC_5500,
            alloc_state_track: 0x0048_D790,
            plain_size: 0x0097_9820,
            create_resource: 0x0193_DE10,
            view_init: 0x04EC_5540,
            view_params_clamp: 0x054D_BDA0,
            cpu_address_of: 0x04FD_2940,
            release_parts: 0x04FB_0540,
            readback_sync_level: 0x0097_9590,
            new16: 0x04F9_7130,
            item_free_source: 0x0097_9E00,
            array_reserve: 0x0579_1040,
            row_pitch: 0x016F_7250,
            slice_pitch: 0x016F_7280,
            level_extent: 0x0515_1F10,
            level_depth: 0x0097_9900,
            archetype_drawable: 0x04E9_1330,
            alloc_aligned: 0x04D9_C140,
            free: 0x04D9_C130,
        },
        globals: MipsGlobals {
            classes: 0x09C3_E1D0,
            slots: 0x09C3_E108,
            jobs_pending: 0x09C3_D808,
            jobs_reading: 0x09C3_D818,
            jobs_reading_tail: 0x09C3_D820,
            tracked: 0x0A94_3AB8,
            readback_done: 0x08D4_2B44,
            readback_dict: 0x08D4_2B40,
            readback_texture: 0x08D4_2B48,
            readback_item: 0x08D4_2B50,
            readback_table: 0x08D4_2B60,
            readback_hash: 0xC4A9_C59F_29BB_24DD,
            tls_index: 0x06E0_8B2C,
            loaded_vtable: 0x061E_0370,
            view_params_all: 0x0615_C120,
            virtual_free: 0x0679_3A70,
            view_layouts: 0x07EC_88A0,
            layout_vtable: 0x061E_CEF0,
            default_view: 0x0999_E9E0,
            files: 0x0929_CF20,
        },
    },
    // mov r8, rcx; mov rcx, [rcx+10h]. Shared with S2 wcheap (`0x04E8_ABE0`).
    tex_unlock: hook("tex_unlock", 0x04E8_ABE0, &[0x49, 0x89, 0xC8, 0x48, 0x8B, 0x49, 0x10], &[]),
    video_planes: VideoPlanesHooks {
        // push rsi, rdi, rbx; sub rsp, 20h.
        writeback: hook("tex_bink_writeback_frame_planes", 0x0532_F140, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20], &[]),
        no_textures_at: 408,
        state_at: 452,
        playing: 9,
        set_at: 108,
        sets_at: 112,
        set_stride: 80,
        plane_stride: 16,
        sets: 3,
        planes: 5,
    },
    mip_counts: MipCountsHooks {
        // push r15, r14, r13.
        add_entry: hook("tex_mip_job_add_entry_q", 0x000F_CFB0, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], &[]),
        // push rsi; push rdi; and ecx, 0FFFh.
        eligible: hook("tex_mip_request_eligible_q", 0x000F_CF00, &[0x56, 0x57, 0x81, 0xE1, 0xFF, 0x0F, 0x00, 0x00], &[]),
        // push r15, r14, r13.
        lower_caps: hook("tex_stream_budget_lower_caps", 0x03E4_5000, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], &[]),
        // push r15, r14, r13.
        expire: hook("tex_stream_records_expire_q", 0x04E4_63F0, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], &[]),
        // push rsi; sub rsp, 20h.
        release: hook("tex_stream_handle_release", 0x04E3_AF50, &[0x56, 0x48, 0x83, 0xEC, 0x20], &[]),
        // push r14, rsi, rdi, rbp.
        record_init: hook("tex_stream_record_init_q", 0x051A_C1F0, &[0x41, 0x56, 0x56, 0x57, 0x55], &[]),
        // push r15, r14, rsi, rdi.
        set_band: hook("tex_stream_owner_set_band", 0x04DA_C230, &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57], &[]),
        slots: 0x09C3_E108,
        classes: 0x09C3_E1D0,
        limits: 0x09C3_E1C0,
        starved: 0x098D_26D0,
        pressure: 0x098C_C2A6,
        reserve: 0x098C_C298,
        used: 0x098D_26D8,
        budget: 0x09C3_E060,
        step: 0x0AB5_D020,
        view: 0x0712_8818,
        scales: 0x0712_8834,
        mip_bias: 0x075B_3120,
        motion: 0x098D_7800,
    },
}];

/// Returns the verified S5 texture/mip hook table for the executable matching `blake3_hex`.
pub fn s5_hooks(blake3_hex: &str) -> Option<&'static S5Hooks> {
    S5_HOOKS.iter().find(|h| h.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const RETAIL_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    #[test]
    fn ls_tex_hooks_lookup_and_all_rvas_non_zero_and_unique() {
        assert!(s5_hooks("00000000").is_none());
        let h = s5_hooks(RETAIL_HASH).expect("Series X 1.0.2.1 S5 table present");
        let m = &h.mips;

        let mut all_rvas: Vec<(&str, usize)> = vec![
            (m.residency_update.name, m.residency_update.rva),
            (m.release_levels.name, m.release_levels.rva),
            (m.release_ready.name, m.release_ready.rva),
            (m.drop_ready.name, m.drop_ready.rva),
            (m.swap_in.name, m.swap_in.rva),
            (m.slot_free_memory.name, m.slot_free_memory.rva),
            (m.gpu_address.name, m.gpu_address.rva),
            (m.write_view.name, m.write_view.rva),
            (m.rewrite_view.name, m.rewrite_view.rva),
            (m.readback_once.name, m.readback_once.rva),
            (m.init_loaded.name, m.init_loaded.rva),
            (m.release.name, m.release.rva),
            (m.bc_level0.name, m.bc_level0.rva),
            (m.wind_levels.name, m.wind_levels.rva),
            (m.rows_from_memory.name, m.rows_from_memory.rva),
            (m.ramp_address.name, m.ramp_address.rva),
            (m.ramp_layout.name, m.ramp_layout.rva),
            (h.tex_unlock.name, h.tex_unlock.rva),
            (h.video_planes.writeback.name, h.video_planes.writeback.rva),
            (h.mip_counts.add_entry.name, h.mip_counts.add_entry.rva),
            (h.mip_counts.eligible.name, h.mip_counts.eligible.rva),
            (h.mip_counts.lower_caps.name, h.mip_counts.lower_caps.rva),
            (h.mip_counts.expire.name, h.mip_counts.expire.rva),
            (h.mip_counts.release.name, h.mip_counts.release.rva),
            (h.mip_counts.record_init.name, h.mip_counts.record_init.rva),
            (h.mip_counts.set_band.name, h.mip_counts.set_band.rva),
        ];
        for fill in &m.fills {
            all_rvas.push((fill.function.name, fill.function.rva));
        }
        assert_eq!(all_rvas.len(), 34, "25 mips + tex_unlock + video_planes + 7 mip_counts = 34 hooks");

        let mut seen = HashSet::new();
        for (name, rva) in &all_rvas {
            assert!(*rva != 0, "hook {name} has zero RVA");
            assert!(seen.insert(*rva), "duplicate S5 hook RVA {rva:#x} ({name})");
        }
        assert_eq!(m.ramp_address.bytes[0], 0xE8);
        assert_eq!(m.ramp_layout.bytes[0], 0xE8);
    }

    #[test]
    fn ls_tex_hooks_disjoint_from_s2_and_s4_except_shared_tex_unlock() {
        let s5 = s5_hooks(RETAIL_HASH).unwrap();
        let s2 = crate::ls_buf_hooks::s2_hooks(RETAIL_HASH).unwrap();
        let s4 = crate::ls_streaming_hooks::s4_hooks(RETAIL_HASH).unwrap();

        let mut s5_exclusive = HashSet::new();
        let m = &s5.mips;
        for f in [
            m.residency_update,
            m.release_levels,
            m.release_ready,
            m.drop_ready,
            m.swap_in,
            m.slot_free_memory,
            m.gpu_address,
            m.write_view,
            m.rewrite_view,
            m.readback_once,
            m.init_loaded,
            m.release,
            m.bc_level0,
            m.wind_levels,
            m.rows_from_memory,
            s5.video_planes.writeback,
            s5.mip_counts.add_entry,
            s5.mip_counts.eligible,
            s5.mip_counts.lower_caps,
            s5.mip_counts.expire,
            s5.mip_counts.release,
            s5.mip_counts.record_init,
            s5.mip_counts.set_band,
        ] {
            s5_exclusive.insert(f.rva);
        }
        for fill in &m.fills {
            s5_exclusive.insert(fill.function.rva);
        }
        s5_exclusive.insert(m.ramp_address.rva);
        s5_exclusive.insert(m.ramp_layout.rva);

        // Intentionally shared with S2 (`tex_unlock`, chained via `register_texevents_unlock_cb`):
        assert_eq!(s5.tex_unlock.rva, s2.tex_unlock.rva);
        assert_eq!(s5.tex_unlock.rva, 0x04E8_ABE0);

        // Every other S2 RVA must be disjoint from S5's 33 exclusive RVAs:
        for rva in [
            s2.gbuf_create_resource.rva,
            s2.gbuf_release.rva,
            s2.gbuf_release_parts.rva,
            s2.gbuf_ring_fill.rva,
            s2.tex_lock.rva,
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
        ] {
            assert!(!s5_exclusive.contains(&rva), "S5 exclusive hook collides with S2 RVA {rva:#x}");
        }

        // Every S4 RVA must be disjoint from S5's 33 exclusive RVAs:
        for rva in [
            s4.pieces.create.rva,
            s4.pieces.lock.rva,
            s4.pieces.graphics_root_view.rva,
            s4.pieces.compute_root_view.rva,
            s4.pieces.bvh_geometry.rva,
            s4.pieces.uav_alias.rva,
            s4.stream_pager.init.rva,
            s4.stream_pager.alloc_map.rva,
            s4.stream_pager.free_map.rva,
            s4.stream_pager.span_encode.rva,
            s4.stream_pager.readback_dest.rva,
            s4.streamed.place.rva,
            s4.streamed.release.rva,
            s4.streamed.release_map.rva,
            s4.streamed.vertex_copy_fills[0].rva,
            s4.streamed.vertex_copy_fills[1].rva,
            s4.streamed.vertex_copy_fills[2].rva,
            s4.gbuf_release.rva,
        ] {
            assert!(!s5_exclusive.contains(&rva), "S5 exclusive hook collides with S4 RVA {rva:#x}");
        }
    }
}
