//! Per-build verified hook table for S2 (`finals` / `wcheap` / `bufobj` /
//! `wcdemand` / `rootsize`).
//!
//! Provenance: all RVAs, prologue byte sequences, RIP-relative displacement
//! offsets, and WC heap constants below are verified verbatim against
//! `larp-amd-main/crates/larp-game/src/hooks.rs` for Xbox Series X build
//! `1.0.2.1` (BLAKE3 `b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`).

pub use victory_core::ls_buf_hooks::{HookFn, S2Hooks, WC_HEAP_EXPANDED, WatchedRings};

use crate::subrender::SERIES_MASTER_BLAKE3;

/// Looks up the S2 buffer/heap hook table for a known executable by BLAKE3 hex hash.
pub fn s2_hooks(blake3_hex: &str) -> Option<&'static S2Hooks> {
    if blake3_hex.eq_ignore_ascii_case(SERIES_MASTER_BLAKE3) {
        Some(&SERIES_MASTER_S2_HOOKS)
    } else {
        None
    }
}

/// Verified S2 hook table for Xbox Series X `1.0.2.1`.
pub const SERIES_MASTER_S2_HOOKS: S2Hooks = S2Hooks {
    blake3: SERIES_MASTER_BLAKE3,
    gbuf_create_resource: HookFn {
        name: "gbuf_create_resource",
        rva: 0x0006_DC20,
        // push r15; push r14; push rsi
        entry: &[0x41, 0x57, 0x41, 0x56, 0x56],
        rip_relative: &[],
    },
    gbuf_release: HookFn {
        name: "gbuf_release",
        rva: 0x04FA_FDB0,
        // push rsi; sub rsp, 40h
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x40],
        rip_relative: &[],
    },
    gbuf_release_parts: HookFn {
        name: "gbuf_release_parts",
        rva: 0x04FA_FE10,
        // push rsi; sub rsp, 20h
        entry: &[0x56, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    gbuf_ring_fill: HookFn {
        name: "gbuf_ring_fill",
        rva: 0x0249_59D0,
        // push r15; push r14; push r12
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54],
        rip_relative: &[],
    },
    tex_lock: HookFn {
        name: "tex_lock",
        rva: 0x0512_1690,
        // push r15; push r14; push r13
        entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55],
        rip_relative: &[],
    },
    tex_unlock: HookFn {
        name: "tex_unlock",
        rva: 0x04E8_ABE0,
        // mov r8, rcx; mov rcx, [rcx+10h]
        entry: &[0x49, 0x89, 0xC8, 0x48, 0x8B, 0x49, 0x10],
        rip_relative: &[],
    },
    taken_rings: [
        HookFn {
            name: "taken_rings[0]",
            rva: 0x05D1_58A0,
            // push rsi; push rdi; push rbx; sub rsp, 80h
            entry: &[0x56, 0x57, 0x53, 0x48, 0x81, 0xEC, 0x80, 0x00, 0x00, 0x00],
            rip_relative: &[],
        },
        HookFn {
            name: "taken_rings[1]",
            rva: 0x0022_C990,
            // push r15; push r14; push r13; push r12
            entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54],
            rip_relative: &[],
        },
        HookFn {
            name: "taken_rings[2]",
            rva: 0x015E_1170,
            // push rsi; push rdi; push rbx; sub rsp, 60h
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x60],
            rip_relative: &[],
        },
        HookFn {
            name: "taken_rings[3] (gbuf_ring_1498FB580_create)",
            rva: 0x00CB_C970,
            // push rsi; push rdi; push rbx; sub rsp, 50h
            entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x50],
            rip_relative: &[],
        },
    ],
    object_rings: [HookFn {
        name: "object_rings[0] (gbuf_rec64_ring_create)",
        rva: 0x00CB_BFE0,
        // push rsi; push rdi; sub rsp, 58h
        entry: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x58],
        rip_relative: &[],
    }],
    gbuf_ring_lock_write: HookFn {
        name: "gbuf_ring_lock_write",
        rva: 0x0512_1550,
        // push rsi; push rdi; push rbx; sub rsp, 20h
        entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    watched_rings: WatchedRings {
        rings: &[0x07BE_0328, 0x0AB5_6208],
        thread_flags: 0x12D8,
        thread_mask: 6,
        live_counter: 0x0ABC_E29C,
        snapshot_counter: 0x0ABC_E2A8,
    },
    gctx_set_root_srv: HookFn {
        name: "gctx_set_root_srv",
        rva: 0x04F8_0240,
        // push rsi; push rdi; push rbx; sub rsp, 20h
        entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    cctx_set_root_srv: HookFn {
        name: "cctx_set_root_srv",
        rva: 0x0248_FF90,
        // mov r9, cs:window_a (RIP-relative displacement at +3)
        entry: &[0x4C, 0x8B, 0x0D, 0x29, 0xDB, 0x98, 0x07],
        rip_relative: &[3],
    },
    wc_heap_allocator: 0x071C_2808,
    wc_heap_alloc: HookFn {
        name: "xmem_extheap_alloc_vfn",
        rva: 0x0221_A620,
        // push r14; push rsi; push rdi; push rbx; sub rsp, 28h
        entry: &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28],
        rip_relative: &[],
    },
    wc_heap_free: HookFn {
        name: "xmem_extheap_free_vfn",
        rva: 0x053E_A000,
        // push rsi; push rdi; push rbx; sub rsp, 20h
        entry: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20],
        rip_relative: &[],
    },
    wc_heap_sizes: [(0x0618_6268, 0x4FD0_0000), (0x0618_62B8, 0x8970_0000)],
};

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn s2_hooks_table_is_well_formed_and_unique() {
        assert!(s2_hooks(SERIES_MASTER_BLAKE3).is_some());
        assert!(s2_hooks("00000000000000000000000000000000").is_none());

        let t = &SERIES_MASTER_S2_HOOKS;
        let all: Vec<&HookFn> = vec![
            &t.gbuf_create_resource,
            &t.gbuf_release,
            &t.gbuf_release_parts,
            &t.gbuf_ring_fill,
            &t.tex_lock,
            &t.tex_unlock,
            &t.taken_rings[0],
            &t.taken_rings[1],
            &t.taken_rings[2],
            &t.taken_rings[3],
            &t.object_rings[0],
            &t.gbuf_ring_lock_write,
            &t.gctx_set_root_srv,
            &t.cctx_set_root_srv,
            &t.wc_heap_alloc,
            &t.wc_heap_free,
        ];
        assert_eq!(all.len(), 16);

        let mut seen_rvas = HashSet::new();
        for f in all {
            assert!(seen_rvas.insert(f.rva), "duplicate RVA {:#x} for {}", f.rva, f.name);
            assert!(
                (5..=19).contains(&f.entry.len()),
                "prologue len {} out of 5..=19 for {}",
                f.entry.len(),
                f.name
            );
            for &rel in f.rip_relative {
                assert!(
                    rel + 4 <= f.entry.len(),
                    "rip_relative offset {} out of range for {}",
                    rel,
                    f.name
                );
            }
        }
        assert_eq!(WC_HEAP_EXPANDED % (2 * 1024 * 1024), 0);
    }
}
