//! Group 19 (`larp.exe` `subrender.rs`): Title Recording Threads `5 -> 6/7/8`.
//!
//! Expands RAGE 9 (`game_scarlett_master.exe` `1.0.2.1`) from stock 5 subrender recording
//! threads up to 6, 7, or 8 threads while keeping async compute ON by default (unless
//! `VICTORY_LARP_NO_ASYNC_COMPUTE=1` is explicitly requested).
//!
//! All 6 phases (`A` through `F`) are pre-verified BEFORE a single byte of `.text` is
//! mutated, and every `.text` write is journaled in a transactional rollback guard so any
//! mismatch or OS failure restores the image cleanly.
//!
//! Ground-truth provenance:
//! - Constant tables: `crate::subrender_8t_tables` (extracted from `larp.exe` `.rdata`).
//! - Phase A–F semantics & thunks: verified against `larp.exe` `0x1400cc8b0` and its helpers.

use std::arch::naked_asm;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

use anyhow::{Result, bail};
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::subrender_8t_tables::{
    ARR3_EXTRA_ALLOC_RVA, ARR3_EXTRA_ALLOC_SIZE, ASYNC_QUEUE_ALLOC_RVA, ASYNC_QUEUE_CALL_EXPECT,
    ASYNC_QUEUE_CALL_RVA, ASYNC_QUEUE_CALL_TARGET_RVA, ASYNC_QUEUE_SLOT_BASE_OFF, ArrayInitMode,
    ArraySlotMode, CALL_92_EXPECT, CALL_92_RVA, CALL_92_TARGET_RVA, EXTRA_TLS_SLOTS,
    ExpectPatchSpec, FN_ARRAY_RESET_RVA, FN_RUN_RENDER_PHASES_RVA, FN_SLOT_VIEWPORTS_MAKER_RVA,
    FN_SLOT_VIEWPORTS_REFRESH_RVA, GLOBAL_ARRAYS, GlobalArraySpec, OBJECT_SIZE_PATCHES,
    PARTICLE_MGR_BASE_SIZE, PARTICLE_MGR_CTOR_RVA, PARTICLE_MGR_FIELD_SITES,
    PARTICLE_MGR_SIZE_PATCHES, PARTICLE_MGR_SUBARRAYS, PATCH_ASYNC_QUEUE_SIZE,
    PATCH_CONTEXTS_SLOT_MASK, PATCH_RANK_BOUNDS, PATCH_SHADOW_SLOT_5, PATCH_SHADOW_SLOT_80,
    PATCH_SLOT_TLS_READER, PATCH_SLOT_TLS_WRITER, PATCH_THREAD_COUNT, PER_THREAD_SETTERS,
    SHADOW_DISPATCH_SITES, TLS_ACTIVE_FLAG_OFFSET, TLS_SLOT_BYTE_OFFSET,
    TOTAL_EXPECTED_ARRAY_XREFS,
};

// ---------------------------------------------------------------------------
// Public Summary Report
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InstallReport {
    pub threads: u32,
    pub max_tls_slot: u8,
    pub arrays_relocated: usize,
    pub array_xrefs_patched: u32,
    pub setters_hooked: usize,
    pub shadow_sites_hooked: usize,
    pub particle_mgr_size: usize,
    pub async_queue_size: usize,
}

// ---------------------------------------------------------------------------
// Pure Layout & Formula Helpers (unit-testable without title image)
// ---------------------------------------------------------------------------

#[inline]
pub const fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

/// Active extra TLS slot bytes for `threads in 6..=8` (`[0x15]`, `[0x15, 0x16]`, `[0x15, 0x16, 0x17]`).
#[inline]
pub fn active_extra_tls_slots(threads: u32) -> &'static [u8] {
    if !(6..=8).contains(&threads) {
        return &[];
    }
    &EXTRA_TLS_SLOTS[..(threads as usize - 5)]
}

/// Maximum extra TLS slot byte for `threads in 6..=8` (`0x15`, `0x16`, `0x17`).
#[inline]
pub fn max_tls_for_threads(threads: u32) -> Result<u8> {
    if !(6..=8).contains(&threads) {
        bail!("Group 19 requires recording thread count in 6..=8, got {threads}");
    }
    Ok(EXTRA_TLS_SLOTS[threads as usize - 6])
}

/// Enlarged byte size of a single `GLOBAL_ARRAYS` entry for a given `max_tls`.
#[inline]
pub const fn compute_array_new_size(spec: &GlobalArraySpec, max_tls: u8) -> usize {
    let extra_elems = match spec.slot_mode {
        ArraySlotMode::Base6PlusTls => (max_tls as usize) + 2 - 6,
        ArraySlotMode::Base5PlusTls => (max_tls as usize) + 1 - 5,
        ArraySlotMode::Fixed16From5 | ArraySlotMode::Fixed16From5Alt => 16 - 5,
    };
    spec.orig_size + spec.elem_stride * extra_elems
}

/// Total contiguous arena bytes needed for all 52 `GLOBAL_ARRAYS`, preserving each
/// array's `orig_rva & 0x3F` 64-byte alignment offset (matching `larp.exe` `0x1405b0b90`).
pub fn compute_global_arena_layout(max_tls: u8) -> ([usize; 52], usize) {
    let mut offsets = [0usize; 52];
    let mut cursor = 0usize;
    for (i, spec) in GLOBAL_ARRAYS.iter().enumerate() {
        let sub_align = spec.rva & 0x3F;
        offsets[i] = cursor + sub_align;
        let new_sz = compute_array_new_size(spec, max_tls);
        let eff_sz = if spec.orig_size > new_sz {
            spec.orig_size
        } else {
            new_sz
        };
        cursor += align_up(sub_align + eff_sz, 64);
    }
    (offsets, cursor)
}

/// Element slot index for `FillFf` initialization / array reset (`0x1400cc8b0` L714 / `0x1400cff40` L62).
#[inline]
pub const fn fill_slot_index(slot_mode: ArraySlotMode, extra_idx: usize, tls_slot: u8) -> usize {
    match slot_mode {
        ArraySlotMode::Fixed16From5 | ArraySlotMode::Fixed16From5Alt => 5 + extra_idx,
        ArraySlotMode::Base5PlusTls => tls_slot as usize,
        ArraySlotMode::Base6PlusTls => (tls_slot as usize) + 1,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParticleMgrLayout {
    pub slots: usize,
    pub sub_offsets: [usize; 3],
    pub sub_sizes: [usize; 3],
    pub new_size: usize,
}

/// Phase C aligned particle manager layout starting at `PARTICLE_MGR_BASE_SIZE` (`0x2b7b0`).
pub const fn compute_particle_mgr_layout(max_tls: u8) -> ParticleMgrLayout {
    let slots = (max_tls as usize) + 1;
    let off0 = PARTICLE_MGR_BASE_SIZE;
    let sz0 = slots * PARTICLE_MGR_SUBARRAYS[0].1;
    let off1 = off0 + align_up(sz0, 8);
    let sz1 = slots * PARTICLE_MGR_SUBARRAYS[1].1;
    let off2 = off1 + align_up(sz1, 8);
    let sz2 = slots * PARTICLE_MGR_SUBARRAYS[2].1;
    let new_size = align_up(off2 + align_up(sz2, 8), 16);
    ParticleMgrLayout {
        slots,
        sub_offsets: [off0, off1, off2],
        sub_sizes: [sz0, sz1, sz2],
        new_size,
    }
}

/// Phase D async queue enlarged size (`sub_1400CC3C0`): `align16(0x830 + 8 * max_tls + 16)`.
#[inline]
pub const fn compute_async_queue_size(max_tls: u8) -> usize {
    (ASYNC_QUEUE_SLOT_BASE_OFF + 8 * (max_tls as usize) + 31) & !15
}

/// Phase F contexts slot bitmask for `N` recording threads (`0x3f` / `0x7f` / `0xff`).
#[inline]
pub const fn compute_contexts_slot_mask(threads: u32) -> u8 {
    ((1u16 << threads) - 1) as u8
}

/// Phase F rank upper bound (`N - 1`: `5` / `6` / `7`).
#[inline]
pub const fn compute_rank_bound(threads: u32) -> u8 {
    (threads - 1) as u8
}

/// Phase F `PATCH_SLOT_TLS_WRITER` (`0x043c41db`) thunk (`sub_1400CC4E0`):
/// preserves `mov byte [rax+0x1110], 1` and remaps `sil >= 5 -> sil + 0x10` into `[rax+0x1294]`.
pub fn build_tls_writer_thunk() -> Vec<u8> {
    let remap_delta = EXTRA_TLS_SLOTS[0].wrapping_sub(5); // 0x15 - 5 = 0x10
    let mut code = Vec::with_capacity(25);
    // Original 7 bytes: mov byte ptr [rax + 0x1110], 1
    code.extend_from_slice(PATCH_SLOT_TLS_WRITER.expect);
    // cmp sil, 5
    code.extend_from_slice(&[0x40, 0x80, 0xFE, 0x05]);
    // jb +4
    code.extend_from_slice(&[0x72, 0x04]);
    // add sil, 0x10
    code.extend_from_slice(&[0x40, 0x80, 0xC6, remap_delta]);
    // mov byte ptr [rax + 0x1294], sil
    code.extend_from_slice(&[0x40, 0x88, 0xB0]);
    code.extend_from_slice(&(TLS_SLOT_BYTE_OFFSET as u32).to_le_bytes());
    // ret
    code.push(0xC3);
    code
}

/// Phase F `PATCH_SLOT_TLS_READER` (`0x00037a5d`) thunk (`sub_1400D00C0`):
/// executes `movzx r10d, byte [rax+0x1294]` and remaps `r10b >= 0x15 -> r10d - 0x10`.
pub fn build_tls_reader_thunk() -> Vec<u8> {
    let first_extra = EXTRA_TLS_SLOTS[0]; // 0x15
    let remap_delta = first_extra.wrapping_sub(5); // 0x10
    let mut code = Vec::with_capacity(19);
    // Original 8 bytes: movzx r10d, byte ptr [rax + 0x1294]
    code.extend_from_slice(PATCH_SLOT_TLS_READER.expect);
    // cmp r10b, 0x15
    code.extend_from_slice(&[0x41, 0x80, 0xFA, first_extra]);
    // jb +4
    code.extend_from_slice(&[0x72, 0x04]);
    // sub r10d, 0x10
    code.extend_from_slice(&[0x41, 0x83, 0xEA, remap_delta]);
    // ret
    code.push(0xC3);
    code
}

// ---------------------------------------------------------------------------
// Complete 64-bit x86-64 Instruction Decoder (for Phase A `.text` & Phase B/C/E prologues)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DispKind {
    /// `[rip + disp32]` memory operand at `disp_off` (relative to instruction start).
    RipMem(usize),
    /// Non-RIP 32-bit memory displacement (`[reg + disp32]` or `[disp32 + idx*s]`) at `disp_off`.
    NonRipMem(usize),
    /// Direct relative branch/call `rel32` (`E8`, `E9`, `0F 8x`) at `disp_off`.
    BranchRel32(usize),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedInsn {
    pub len: usize,
    pub disp: Option<DispKind>,
    pub is_short_branch: bool,
    pub is_terminator: bool,
}

fn decode_modrm_full(code: &[u8], pos: usize, has_67: bool) -> Result<(usize, Option<DispKind>)> {
    if pos >= code.len() {
        bail!("truncated ModRM at {pos}");
    }
    let modrm = code[pos];
    let md = modrm >> 6;
    let rm = modrm & 0x07;
    let mut len = 1usize;
    let mut disp = None;

    if md != 0b11 && rm == 0b100 {
        if pos + len >= code.len() {
            bail!("truncated SIB at {}", pos + len);
        }
        let sib = code[pos + len];
        len += 1;
        if md == 0b00 && (sib & 0x07) == 0b101 {
            disp = Some(DispKind::NonRipMem(pos + len));
            len += 4;
        }
    }
    match md {
        0b00 if rm == 0b101 => {
            // In 64-bit mode, Mod=00 RM=101 is RIP-relative (or EIP-relative with 0x67).
            let _ = has_67;
            disp = Some(DispKind::RipMem(pos + len));
            len += 4;
        }
        0b01 => len += 1,
        0b10 => {
            disp = Some(DispKind::NonRipMem(pos + len));
            len += 4;
        }
        _ => {}
    }
    if pos + len > code.len() {
        bail!("truncated ModRM displacement at {pos}");
    }
    Ok((len, disp))
}

/// Decodes one x86-64 instruction starting at `code[start]`.
/// Covers legacy prefixes, REX, 2/3-byte VEX, EVEX, XOP, 1-byte `00..FF`,
/// 2-byte `0F 00..FF`, 3-byte `0F 38 xx` & `0F 3A xx`, x87 `D8..DF`, and AMD SSE4a.
pub fn decode_x64_insn(code: &[u8], start: usize) -> Result<DecodedInsn> {
    if start >= code.len() {
        bail!("decode past end of buffer at {start}");
    }
    let max_end = (start + 15).min(code.len());
    let mut i = start;
    let mut has_66 = false;
    let mut has_67 = false;
    let mut has_f2 = false;
    let mut rex_w = false;

    while i < max_end {
        match code[i] {
            0x66 => {
                has_66 = true;
                i += 1;
            }
            0x67 => {
                has_67 = true;
                i += 1;
            }
            0xF2 => {
                has_f2 = true;
                i += 1;
            }
            0xF0 | 0xF3 | 0x2E | 0x36 | 0x3E | 0x26 | 0x64 | 0x65 => i += 1,
            _ => break,
        }
    }
    if i >= max_end {
        bail!("prefix-only instruction at {start}");
    }

    // 2-byte VEX (`0xC5`) and 3-byte VEX (`0xC4`)
    if code[i] == 0xC5 || code[i] == 0xC4 {
        let map = if code[i] == 0xC5 {
            if i + 2 >= max_end {
                bail!("truncated VEX2 at {start}");
            }
            i += 2;
            1u8
        } else {
            if i + 3 >= max_end {
                bail!("truncated VEX3 at {start}");
            }
            let m = code[i + 1] & 0x1F;
            i += 3;
            m
        };
        let op = code[i];
        i += 1;
        if map == 1 && op == 0x77 {
            return Ok(DecodedInsn {
                len: i - start,
                disp: None,
                is_short_branch: false,
                is_terminator: false,
            });
        }
        let (m_len, disp) = decode_modrm_full(code, i, has_67)?;
        i += m_len;
        let imm = match map {
            1 => match op {
                0x70..=0x73 | 0xC2 | 0xC4 | 0xC5 | 0xC6 => 1,
                _ => 0,
            },
            2 => 0,
            3 => 1,
            _ => bail!("invalid VEX map {map} at {start}"),
        };
        i += imm;
        if i > max_end {
            bail!("VEX instruction overran limit at {start}");
        }
        return Ok(DecodedInsn {
            len: i - start,
            disp: disp.map(|d| adjust_disp(d, start)),
            is_short_branch: false,
            is_terminator: false,
        });
    }

    // EVEX (`0x62`)
    if code[i] == 0x62 {
        if i + 4 >= max_end {
            bail!("truncated EVEX at {start}");
        }
        let map = code[i + 1] & 0x07;
        i += 4;
        let op = code[i];
        i += 1;
        let (m_len, disp) = decode_modrm_full(code, i, has_67)?;
        i += m_len;
        let imm = match map {
            1 => match op {
                0x70..=0x73 | 0xC2 | 0xC4 | 0xC5 | 0xC6 => 1,
                _ => 0,
            },
            2 => 0,
            3 => 1,
            _ => 0,
        };
        i += imm;
        if i > max_end {
            bail!("EVEX instruction overran limit at {start}");
        }
        return Ok(DecodedInsn {
            len: i - start,
            disp: disp.map(|d| adjust_disp(d, start)),
            is_short_branch: false,
            is_terminator: false,
        });
    }

    // REX prefix(es) `0x40..=0x4F`
    while i < max_end && (0x40..=0x4F).contains(&code[i]) {
        rex_w = (code[i] & 0x08) != 0;
        i += 1;
    }
    if i >= max_end {
        bail!("truncated instruction after REX at {start}");
    }

    let op = code[i];
    i += 1;
    let iz = if has_66 && !rex_w { 2usize } else { 4usize };
    let mut disp = None;
    let mut is_short_branch = false;
    let mut is_terminator = false;

    match op {
        // 0-byte operands
        0x50..=0x5F
        | 0x6C..=0x6F
        | 0x90..=0x99
        | 0x9B..=0x9F
        | 0xA4..=0xA7
        | 0xAA..=0xAF
        | 0xC9
        | 0xCB
        | 0xCE
        | 0xCF
        | 0xD7
        | 0xEC..=0xEF
        | 0xF1
        | 0xF4
        | 0xF5
        | 0xF8..=0xFD => {}

        0xC3 | 0xCC => {
            is_terminator = true;
        }
        0xC2 | 0xCA => {
            i += 2;
            is_terminator = true;
        }
        0xC8 => {
            i += 3; // enter imm16, imm8
        }

        // imm8 (no ModRM)
        0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C | 0x6A | 0xA8 | 0xB0..=0xB7
        | 0xCD | 0xE4..=0xE7 => {
            i += 1;
        }

        // Short relative branches (`rel8`)
        0x70..=0x7F | 0xE0..=0xE3 => {
            i += 1;
            is_short_branch = true;
        }
        0xEB => {
            i += 1;
            is_short_branch = true;
            is_terminator = true;
        }

        // iz (no ModRM)
        0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D | 0x68 | 0xA9 => {
            i += iz;
        }

        // `mov r, iv` (imm64 if REX.W, else imm16 if 0x66, else imm32)
        0xB8..=0xBF => {
            i += if rex_w { 8 } else if has_66 { 2 } else { 4 };
        }

        // `mov al/ax/eax/rax, moffs`
        0xA0..=0xA3 => {
            i += if has_67 { 4 } else { 8 };
        }

        // `call rel32` / `jmp rel32`
        0xE8 | 0xE9 => {
            disp = Some(DispKind::BranchRel32(i));
            i += 4;
            if op == 0xE9 {
                is_terminator = true;
            }
        }

        // ModRM + 0 imm (including x87 `0xD8..=0xDF`, shift by 1/cl `0xD0..=0xD3`, `FE`/`FF`)
        0x00..=0x03
        | 0x08..=0x0B
        | 0x10..=0x13
        | 0x18..=0x1B
        | 0x20..=0x23
        | 0x28..=0x2B
        | 0x30..=0x33
        | 0x38..=0x3B
        | 0x63
        | 0x84..=0x8E
        | 0xD0..=0xD3
        | 0xD8..=0xDF
        | 0xFE
        | 0xFF => {
            let reg = (code.get(i).copied().unwrap_or(0) >> 3) & 7;
            if op == 0xFF && (reg == 4 || reg == 5) {
                is_terminator = true;
            }
            let (m_len, d) = decode_modrm_full(code, i, has_67)?;
            disp = d;
            i += m_len;
        }

        // `0x8F`: `/0` = `pop r/m64`, else AMD XOP
        0x8F => {
            if i >= max_end {
                bail!("truncated 0x8F at {start}");
            }
            let reg = (code[i] >> 3) & 7;
            let map = code[i] & 0x1F;
            if reg == 0 {
                let (m_len, d) = decode_modrm_full(code, i, has_67)?;
                disp = d;
                i += m_len;
            } else if (8..=10).contains(&map) {
                if i + 3 > max_end {
                    bail!("truncated XOP at {start}");
                }
                i += 3; // 2 XOP payload bytes + opcode
                let (m_len, d) = decode_modrm_full(code, i, has_67)?;
                disp = d;
                i += m_len + match map {
                    8 => 1,
                    10 => 4,
                    _ => 0,
                };
            } else {
                bail!("invalid 0x8F encoding at {start}");
            }
        }

        // ModRM + imm8
        0x6B | 0x80 | 0x82 | 0x83 | 0xC0 | 0xC1 | 0xC6 => {
            let (m_len, d) = decode_modrm_full(code, i, has_67)?;
            disp = d;
            i += m_len + 1;
        }

        // ModRM + iz
        0x69 | 0x81 | 0xC7 => {
            let (m_len, d) = decode_modrm_full(code, i, has_67)?;
            disp = d;
            i += m_len + iz;
        }

        // Unary Grp3 `0xF6` (imm8 if `/0` or `/1`)
        0xF6 => {
            let reg = (code.get(i).copied().unwrap_or(0) >> 3) & 7;
            let (m_len, d) = decode_modrm_full(code, i, has_67)?;
            disp = d;
            i += m_len + usize::from(reg <= 1);
        }

        // Unary Grp3 `0xF7` (iz if `/0` or `/1`)
        0xF7 => {
            let reg = (code.get(i).copied().unwrap_or(0) >> 3) & 7;
            let (m_len, d) = decode_modrm_full(code, i, has_67)?;
            disp = d;
            i += m_len + if reg <= 1 { iz } else { 0 };
        }

        // 2-byte escape `0x0F`
        0x0F => {
            if i >= max_end {
                bail!("truncated 0x0F escape at {start}");
            }
            let op2 = code[i];
            i += 1;
            match op2 {
                // 3-byte `0F 38 xx`: ModRM + 0 imm
                0x38 => {
                    if i >= max_end {
                        bail!("truncated 0F 38 at {start}");
                    }
                    i += 1;
                    let (m_len, d) = decode_modrm_full(code, i, has_67)?;
                    disp = d;
                    i += m_len;
                }
                // 3-byte `0F 3A xx`: ModRM + imm8
                0x3A => {
                    if i >= max_end {
                        bail!("truncated 0F 3A at {start}");
                    }
                    i += 1;
                    let (m_len, d) = decode_modrm_full(code, i, has_67)?;
                    disp = d;
                    i += m_len + 1;
                }
                // 0-byte operands
                0x05..=0x09
                | 0x0B
                | 0x30..=0x35
                | 0x37
                | 0x77
                | 0xA0..=0xA2
                | 0xA8..=0xAA
                | 0xC8..=0xCF => {
                    if op2 == 0x0B {
                        is_terminator = true;
                    }
                }
                // `Jcc rel32`
                0x80..=0x8F => {
                    disp = Some(DispKind::BranchRel32(i));
                    i += 4;
                }
                // ModRM + imm8
                0x0F | 0x70..=0x73 | 0xA4 | 0xAC | 0xBA | 0xC2 | 0xC4..=0xC6 => {
                    let (m_len, d) = decode_modrm_full(code, i, has_67)?;
                    disp = d;
                    i += m_len + 1;
                }
                // AMD SSE4a `66/F2 0F 78` (`extrq`/`insertq` imm8, imm8) vs `0F 78` (`vmread`)
                0x78 => {
                    let (m_len, d) = decode_modrm_full(code, i, has_67)?;
                    disp = d;
                    i += m_len + if has_66 || has_f2 { 2 } else { 0 };
                }
                // ModRM + 0 imm
                0x00..=0x03
                | 0x0D
                | 0x10..=0x23
                | 0x28..=0x2F
                | 0x40..=0x6F
                | 0x74..=0x76
                | 0x79
                | 0x7C..=0x7F
                | 0x90..=0x9F
                | 0xA3
                | 0xA5
                | 0xAB
                | 0xAD..=0xB9
                | 0xBB..=0xC1
                | 0xC3
                | 0xC7
                | 0xD0..=0xFF => {
                    let (m_len, d) = decode_modrm_full(code, i, has_67)?;
                    disp = d;
                    i += m_len;
                }
                _ => bail!("invalid 0x0F {op2:#04x} opcode at {start}"),
            }
        }

        _ => bail!("invalid 64-bit opcode {op:#04x} at {start}"),
    }

    if i > max_end {
        bail!("instruction overran 15-byte/buffer limit at {start}");
    }
    Ok(DecodedInsn {
        len: i - start,
        disp: disp.map(|d| adjust_disp(d, start)),
        is_short_branch,
        is_terminator,
    })
}

#[inline]
fn adjust_disp(d: DispKind, start: usize) -> DispKind {
    match d {
        DispKind::RipMem(off) => DispKind::RipMem(off - start),
        DispKind::NonRipMem(off) => DispKind::NonRipMem(off - start),
        DispKind::BranchRel32(off) => DispKind::BranchRel32(off - start),
    }
}

/// Measures a detourable prologue of at least `min_bytes` (`>= 5`), returning
/// `(prologue_len, Vec<rel32_disp_offset_from_func_start>)` where `rel32` covers both
/// `[rip + disp32]` and `call/jmp/jcc rel32` (matching `rage_hook::measure_prologue`
/// but using the full Zen 2 x86-64 decoder).
pub fn measure_detour_prologue(code: &[u8], min_bytes: usize) -> Result<(usize, Vec<usize>)> {
    if code.len() < min_bytes {
        bail!("function body ({} bytes) shorter than {min_bytes}", code.len());
    }
    let mut pos = 0usize;
    let mut rel_offs = Vec::new();
    while pos < min_bytes {
        let insn = decode_x64_insn(code, pos)?;
        if insn.is_short_branch {
            bail!("short rel8 branch at prologue offset {pos} cannot be relocated");
        }
        if insn.is_terminator && pos + insn.len < min_bytes {
            bail!("terminator at prologue offset {pos} ends function before {min_bytes} bytes");
        }
        if let Some(DispKind::RipMem(off) | DispKind::BranchRel32(off)) = insn.disp {
            // Note: for RipMem with trailing immediates, `rel32` is relative to `pos + insn.len`,
            // and because the relocated instruction has identical length, adding `(src_addr - dst_addr)`
            // to the disp32 keeps the exact same target VA!
            rel_offs.push(pos + off);
        }
        pos += insn.len;
    }
    Ok((pos, rel_offs))
}

/// Relocates `prologue` copied from `src_addr` to `dst_addr`, adjusting every
/// RIP-relative `disp32` / `rel32` offset in `rel_offs`.
pub fn relocate_bytes(
    prologue: &[u8],
    src_addr: usize,
    dst_addr: usize,
    rel_offs: &[usize],
) -> Result<Vec<u8>> {
    let mut out = prologue.to_vec();
    let addr_delta = (src_addr as i64) - (dst_addr as i64);
    for &disp_off in rel_offs {
        if disp_off + 4 > out.len() {
            bail!("rel32 offset {disp_off} out of prologue len {}", out.len());
        }
        let old_disp = i32::from_le_bytes(out[disp_off..disp_off + 4].try_into().unwrap());
        let new_disp = i64::from(old_disp) + addr_delta;
        let new_i32 = i32::try_from(new_disp).map_err(|_| {
            anyhow::anyhow!(
                "relocated disp32 overflow at +{disp_off}: src={src_addr:#x} dst={dst_addr:#x}"
            )
        })?;
        out[disp_off..disp_off + 4].copy_from_slice(&new_i32.to_le_bytes());
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Phase A Scanner: Find All 4,224 RIP-Relative Array Xrefs via `.pdata`
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct ArrayRange {
    rva: u32,
    size: u32,
    arr_idx: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct XrefSite {
    pub arr_idx: usize,
    pub disp32_rva: usize,
}

fn find_array_for_rva(sorted: &[ArrayRange], target: u32) -> Option<usize> {
    let idx = sorted.partition_point(|r| r.rva <= target);
    if idx == 0 {
        return None;
    }
    let cand = sorted[idx - 1];
    if target.wrapping_sub(cand.rva) < cand.size {
        Some(cand.arr_idx)
    } else {
        None
    }
}

/// Scans `image` (`[0..image.len())`) across `text_ranges` and sorted `pdata_ranges` to find
/// every RIP-relative `disp32` pointing into any of the 52 `GLOBAL_ARRAYS`, plus verifies
/// `extra_xref_rvas` and `fixed_disp32_checks` and exact per-array xref counts (`4,224`).
pub fn scan_global_array_xrefs(
    image: &[u8],
    text_ranges: &[(usize, usize)],
    pdata_ranges: &[(usize, usize)],
) -> Result<(Vec<XrefSite>, [u32; 52])> {
    let mut sorted: Vec<ArrayRange> = GLOBAL_ARRAYS
        .iter()
        .map(|g| ArrayRange {
            rva: g.rva as u32,
            size: g.orig_size as u32,
            arr_idx: g.index,
        })
        .collect();
    sorted.sort_unstable_by_key(|r| r.rva);

    let min_rva = sorted.first().map_or(0, |r| r.rva);
    let max_end = sorted
        .iter()
        .map(|r| r.rva.saturating_add(r.size))
        .max()
        .unwrap_or(0);
    let span = max_end.saturating_sub(min_rva);

    // Step 1: Fast pre-filter scan for candidate 4-byte offsets in executable `.text` whose
    // RIP-relative (with 0/1/2/4-byte trailing immediate) or raw disp32 falls in `[min_rva, max_end)`.
    let mut candidate_rvas: Vec<usize> = Vec::with_capacity(8192);
    for &(sec_lo, sec_hi) in text_ranges {
        let hi = sec_hi.min(image.len());
        if hi < sec_lo + 4 {
            continue;
        }
        let slice = &image[sec_lo..hi];
        for off in 0..=(slice.len() - 4) {
            let val = u32::from_le_bytes([
                slice[off],
                slice[off + 1],
                slice[off + 2],
                slice[off + 3],
            ]);
            let base_target = (sec_lo + off + 4) as u32;
            let rip0 = val.wrapping_add(base_target);
            // Quick coarse range check matching `larp.exe` `0x1405b0b90` L414
            let near_rip = rip0.wrapping_sub(min_rva).wrapping_add(4) < span.saturating_add(8);
            let near_raw = val.wrapping_sub(min_rva) < span;
            if !near_rip && !near_raw {
                continue;
            }
            if find_array_for_rva(&sorted, rip0).is_some()
                || find_array_for_rva(&sorted, rip0.wrapping_add(1)).is_some()
                || find_array_for_rva(&sorted, rip0.wrapping_add(2)).is_some()
                || find_array_for_rva(&sorted, rip0.wrapping_add(4)).is_some()
                || find_array_for_rva(&sorted, val).is_some()
            {
                candidate_rvas.push(sec_lo + off);
            }
        }
    }

    // Step 2: Decode each enclosing `.pdata` function (or inter-function gap) ONCE to collect
    // exact RIP-relative memory xrefs and detect any unexpected non-RIP memory disp32 hit.
    let mut xrefs: Vec<XrefSite> = Vec::with_capacity(TOTAL_EXPECTED_ARRAY_XREFS as usize + 16);
    let mut counts = [0u32; 52];
    let mut decoded_up_to = 0usize;

    for &cand_rva in &candidate_rvas {
        if cand_rva < decoded_up_to {
            continue;
        }
        let Some(&(sec_lo, sec_hi)) = text_ranges
            .iter()
            .find(|&&(lo, hi)| cand_rva >= lo && cand_rva < hi)
        else {
            continue;
        };
        let sec_hi = sec_hi.min(image.len());
        let (fn_lo, fn_hi) = enclosing_decode_span(pdata_ranges, sec_lo, sec_hi, cand_rva);
        decoded_up_to = fn_hi;
        if fn_hi <= fn_lo || fn_hi > image.len() {
            continue;
        }

        let mut pos = fn_lo;
        while pos < fn_hi {
            if image[pos] == 0xCC {
                pos += 1;
                continue;
            }
            let insn = match decode_x64_insn(image, pos) {
                Ok(d) if pos + d.len <= fn_hi => d,
                _ => {
                    pos += 1;
                    continue;
                }
            };
            let next_pos = pos + insn.len;
            match insn.disp {
                Some(DispKind::RipMem(rel_off)) => {
                    let disp_rva = pos + rel_off;
                    let disp32 = i32::from_le_bytes(
                        image[disp_rva..disp_rva + 4].try_into().unwrap(),
                    );
                    let target = (next_pos as i64).wrapping_add(i64::from(disp32));
                    if let Ok(target_u32) = u32::try_from(target)
                        && let Some(arr_idx) = find_array_for_rva(&sorted, target_u32)
                    {
                        xrefs.push(XrefSite {
                            arr_idx,
                            disp32_rva: disp_rva,
                        });
                        counts[arr_idx] += 1;
                    }
                }
                Some(DispKind::NonRipMem(rel_off)) => {
                    let disp_rva = pos + rel_off;
                    let raw = u32::from_le_bytes(
                        image[disp_rva..disp_rva + 4].try_into().unwrap(),
                    );
                    if let Some(arr_idx) = find_array_for_rva(&sorted, raw) {
                        bail!(
                            "unexpected non-RIP memory disp32={raw:#x} at {disp_rva:#x} hitting GLOBAL_ARRAYS[{arr_idx}]"
                        );
                    }
                }
                _ => {}
            }
            pos = next_pos;
        }
    }

    // Step 3: Verify exact per-array xref counts and grand total == 4224.
    let mut total = 0u32;
    for spec in &GLOBAL_ARRAYS {
        let got = counts[spec.index];
        if got != spec.expected_xrefs {
            bail!(
                "GLOBAL_ARRAYS[{}] ({:#x}) xref count mismatch: got {got}, expected {}",
                spec.index,
                spec.rva,
                spec.expected_xrefs
            );
        }
        total += got;
    }
    if total != TOTAL_EXPECTED_ARRAY_XREFS {
        bail!(
            "total global array xref count mismatch: got {total}, expected {TOTAL_EXPECTED_ARRAY_XREFS}"
        );
    }

    // Step 4: Append explicit `extra_xref_rvas` and `fixed_disp32_checks`.
    for spec in &GLOBAL_ARRAYS {
        for &insn_rva in spec.extra_xref_rvas {
            if insn_rva + 15 > image.len() {
                bail!("extra_xref_rva {insn_rva:#x} out of image bounds");
            }
            let insn = decode_x64_insn(image, insn_rva)?;
            let Some(DispKind::RipMem(rel_off)) = insn.disp else {
                bail!(
                    "extra_xref_rva {insn_rva:#x} for GLOBAL_ARRAYS[{}] is not a RIP-relative memory instruction",
                    spec.index
                );
            };
            xrefs.push(XrefSite {
                arr_idx: spec.index,
                disp32_rva: insn_rva + rel_off,
            });
        }
        for &(disp_rva, expect_u32) in spec.fixed_disp32_checks {
            if disp_rva + 4 > image.len() {
                bail!("fixed_disp32_check {disp_rva:#x} out of image bounds");
            }
            let got = u32::from_le_bytes(image[disp_rva..disp_rva + 4].try_into().unwrap());
            if got != expect_u32 {
                bail!(
                    "fixed_disp32_check at {disp_rva:#x} for GLOBAL_ARRAYS[{}]: got {got:#x}, expected {expect_u32:#x}",
                    spec.index
                );
            }
            xrefs.push(XrefSite {
                arr_idx: spec.index,
                disp32_rva: disp_rva,
            });
        }
    }

    Ok((xrefs, counts))
}

fn enclosing_decode_span(
    pdata: &[(usize, usize)],
    sec_lo: usize,
    sec_hi: usize,
    rva: usize,
) -> (usize, usize) {
    if pdata.is_empty() {
        return (sec_lo, sec_hi);
    }
    let idx = pdata.partition_point(|&(begin, _)| begin <= rva);
    if idx > 0 {
        let (begin, end) = pdata[idx - 1];
        if rva < end {
            return (begin.max(sec_lo), end.min(sec_hi));
        }
        let lo = end.max(sec_lo);
        let hi = if idx < pdata.len() {
            pdata[idx].0.min(sec_hi)
        } else {
            sec_hi
        };
        (lo, hi)
    } else {
        (sec_lo, pdata[0].0.min(sec_hi))
    }
}

// ---------------------------------------------------------------------------
// Transactional Code-Write & Rollback Journal + Near Allocator
// ---------------------------------------------------------------------------

struct PatchRollback {
    writes: Vec<(usize, Vec<u8>)>,
    allocs: Vec<*mut c_void>,
    committed: bool,
}

impl PatchRollback {
    fn new() -> Self {
        Self {
            writes: Vec::with_capacity(4500),
            allocs: Vec::with_capacity(4),
            committed: false,
        }
    }

    fn track_alloc(&mut self, ptr: *mut c_void) {
        self.allocs.push(ptr);
    }

    /// Writes `bytes` at `addr` while recording original bytes for automatic rollback.
    ///
    /// # Safety
    /// `addr..addr + bytes.len()` must be mapped title code while single-threaded at startup.
    unsafe fn write_code(&mut self, addr: usize, bytes: &[u8]) -> Result<()> {
        // SAFETY: caller guarantees mapped code range.
        let orig = unsafe { std::slice::from_raw_parts(addr as *const u8, bytes.len()) }.to_vec();
        let mut old = 0u32;
        if unsafe { VirtualProtect(addr as *const c_void, bytes.len(), PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            bail!(
                "VirtualProtect(RWX) failed at {addr:#x}: {}",
                std::io::Error::last_os_error()
            );
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr as *mut u8, bytes.len());
            let mut ignored = 0u32;
            VirtualProtect(addr as *const c_void, bytes.len(), old, &mut ignored);
            FlushInstructionCache(GetCurrentProcess(), addr as *const c_void, bytes.len());
        }
        self.writes.push((addr, orig));
        Ok(())
    }

    /// Batch-writes multiple 4-byte `disp32` patches inside one executable section with a
    /// single `VirtualProtect` + `FlushInstructionCache`, recording originals for rollback.
    ///
    /// # Safety
    /// `sec_base..sec_base + sec_len` must be mapped code; every patch must lie inside it.
    unsafe fn write_section_disp32s(
        &mut self,
        title_base: usize,
        sec_lo: usize,
        sec_hi: usize,
        patches: &[(usize, i32)],
    ) -> Result<()> {
        if patches.is_empty() {
            return Ok(());
        }
        let sec_addr = title_base + sec_lo;
        let sec_len = sec_hi - sec_lo;
        let mut old = 0u32;
        if unsafe { VirtualProtect(sec_addr as *const c_void, sec_len, PAGE_EXECUTE_READWRITE, &mut old) } == 0 {
            bail!(
                "VirtualProtect(RWX) failed on .text {sec_lo:#x}..{sec_hi:#x}: {}",
                std::io::Error::last_os_error()
            );
        }
        for &(disp_rva, new_disp) in patches {
            let addr = title_base + disp_rva;
            let orig = unsafe { std::slice::from_raw_parts(addr as *const u8, 4) }.to_vec();
            unsafe {
                std::ptr::copy_nonoverlapping(new_disp.to_le_bytes().as_ptr(), addr as *mut u8, 4);
            }
            self.writes.push((addr, orig));
        }
        unsafe {
            let mut ignored = 0u32;
            VirtualProtect(sec_addr as *const c_void, sec_len, old, &mut ignored);
            FlushInstructionCache(GetCurrentProcess(), sec_addr as *const c_void, sec_len);
        }
        Ok(())
    }

    fn commit(mut self) {
        self.committed = true;
    }
}

impl Drop for PatchRollback {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for (addr, orig) in self.writes.iter().rev() {
            let mut old = 0u32;
            unsafe {
                if VirtualProtect(*addr as *const c_void, orig.len(), PAGE_EXECUTE_READWRITE, &mut old) != 0 {
                    std::ptr::copy_nonoverlapping(orig.as_ptr(), *addr as *mut u8, orig.len());
                    let mut ignored = 0u32;
                    VirtualProtect(*addr as *const c_void, orig.len(), old, &mut ignored);
                    FlushInstructionCache(GetCurrentProcess(), *addr as *const c_void, orig.len());
                }
            }
        }
        for &ptr in &self.allocs {
            if !ptr.is_null() {
                unsafe {
                    VirtualFree(ptr, 0, MEM_RELEASE);
                }
            }
        }
    }
}

/// Allocates a zero-initialized `PAGE_READWRITE` region of `alloc_size` bytes within ±1 GiB
/// of `[base, base + image_size)` so every `rel32` displacement from the image fits in `i32`.
fn alloc_near_region(base: usize, image_size: usize, alloc_size: usize) -> Result<*mut u8> {
    const GRANULE: usize = 0x1_0000;
    if image_size >= (1 << 30) {
        bail!("image too large ({image_size:#x}) for near rel32 allocation");
    }
    let rounded = align_up(alloc_size.max(4096), GRANULE);
    let above = align_up(base + image_size, GRANULE);
    for k in 0..(1usize << 14) {
        let step = k * GRANULE;
        let below = base.checked_sub(rounded + step);
        let hints = [below, Some(above + step)];
        for hint in hints.into_iter().flatten() {
            if hint < 0x1_0000 {
                continue;
            }
            // SAFETY: OS returns a fresh private zeroed allocation or null.
            let p = unsafe {
                VirtualAlloc(
                    hint as *const c_void,
                    alloc_size.max(4096),
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            if !p.is_null() {
                return Ok(p.cast());
            }
        }
    }
    bail!("no free region of {alloc_size:#x} bytes within rel32 reach of {base:#x}")
}

/// Bump allocator over a single near executable pool (`RW` during build, switched to `RX` before commit).
struct NearCodePool {
    base: *mut u8,
    cap: usize,
    len: usize,
}

impl NearCodePool {
    fn new(title_base: usize, image_size: usize, cap: usize) -> Result<Self> {
        let base = alloc_near_region(title_base, image_size, cap)?;
        Ok(Self { base, cap, len: 0 })
    }

    fn emit(&mut self, align: usize, bytes: &[u8]) -> Result<usize> {
        let off = align_up(self.len, align);
        if off + bytes.len() > self.cap {
            bail!("near executable code pool exhausted ({} + {} > {})", off, bytes.len(), self.cap);
        }
        // SAFETY: fresh RW buffer owned by `self`.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.base.add(off), bytes.len());
        }
        self.len = off + bytes.len();
        Ok(self.base as usize + off)
    }

    fn make_executable(&self) -> Result<()> {
        let mut old = 0u32;
        if unsafe { VirtualProtect(self.base.cast(), self.cap, PAGE_EXECUTE_READ, &mut old) } == 0 {
            bail!(
                "VirtualProtect(RX) on near code pool failed: {}",
                std::io::Error::last_os_error()
            );
        }
        unsafe {
            FlushInstructionCache(GetCurrentProcess(), self.base.cast(), self.cap);
        }
        Ok(())
    }
}

#[inline]
fn encode_rel32(from_next: usize, to: usize) -> Result<[u8; 4]> {
    let diff = (to as i64) - (from_next as i64);
    i32::try_from(diff)
        .map(i32::to_le_bytes)
        .map_err(|_| anyhow::anyhow!("rel32 overflow from {from_next:#x} to {to:#x}"))
}

fn encode_jmp_abs(target: usize) -> [u8; 14] {
    let mut out = [0u8; 14];
    out[0..6].copy_from_slice(&[0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]); // jmp qword ptr [rip+0]
    out[6..14].copy_from_slice(&(target as u64).to_le_bytes());
    out
}

fn encode_r11_dispatch_stub(r11_val: usize, handler: usize) -> [u8; 24] {
    let mut out = [0xCCu8; 24];
    out[0..2].copy_from_slice(&[0x49, 0xBB]); // mov r11, imm64
    out[2..10].copy_from_slice(&(r11_val as u64).to_le_bytes());
    out[10..12].copy_from_slice(&[0x48, 0xB8]); // mov rax, imm64
    out[12..20].copy_from_slice(&(handler as u64).to_le_bytes());
    out[20..22].copy_from_slice(&[0xFF, 0xE0]); // jmp rax
    out
}

// ---------------------------------------------------------------------------
// Global Runtime State Shared with Hooks & Thunks
// ---------------------------------------------------------------------------

static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_THREADS: AtomicU32 = AtomicU32::new(0);
static ACTIVE_EXTRA_COUNT: AtomicUsize = AtomicUsize::new(0);
static MAX_TLS_SLOT: AtomicU32 = AtomicU32::new(0);
/// `8 * title_tls_index`, read directly by `setter_dispatch` asm (`gs:[0x58] + TLS_SLOT_OFFSET_BYTES`).
static TLS_SLOT_OFFSET_BYTES: AtomicUsize = AtomicUsize::new(0);

static ARR40_SUB_PTRS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static ARR3_BASE: AtomicUsize = AtomicUsize::new(0);
static ARR47_BASE: AtomicUsize = AtomicUsize::new(0);
static ALL_ARR_BASES: OnceLock<[usize; 52]> = OnceLock::new();

static PARTICLE_LAYOUT: OnceLock<ParticleMgrLayout> = OnceLock::new();
static ASYNC_QUEUE_NEW_SIZE: AtomicUsize = AtomicUsize::new(0);

static ORIG_PARTICLE_MGR_CTOR: AtomicUsize = AtomicUsize::new(0);
static ORIG_SLOT_VIEWPORTS_MAKER: AtomicUsize = AtomicUsize::new(0);
static ORIG_SLOT_VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);
static ORIG_ARRAY_RESET: AtomicUsize = AtomicUsize::new(0);
static ORIG_RUN_RENDER_PHASES: AtomicUsize = AtomicUsize::new(0);
static RUN_RENDER_PHASES_LOGGED: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Phase B Runtime: 100 Per-Thread State Setters (`sub_1405A4E44` Equivalent)
// ---------------------------------------------------------------------------

#[repr(C)]
struct SetterEntry {
    orig_tramp: usize,
    dirty_flags: u32,
    _pad: u32,
}

thread_local! {
    static SETTER_DEPTH: Cell<u32> = const { Cell::new(0) };
    static SAVED_TLS_SLOT: Cell<u8> = const { Cell::new(0) };
    static SAVED_TLS_VALID: Cell<bool> = const { Cell::new(false) };
}

/// Reads the current thread's title static TLS block pointer (`*(gs:[0x58] + title_tls_index*8)`).
#[inline]
unsafe fn current_title_tls_block() -> *mut u8 {
    let tls_array: usize;
    // SAFETY: reads Windows x64 TEB.ThreadLocalStoragePointer.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) tls_array, options(nostack, readonly)) };
    if tls_array == 0 {
        return std::ptr::null_mut();
    }
    let off = TLS_SLOT_OFFSET_BYTES.load(Ordering::Relaxed);
    // SAFETY: valid OS TLS array entry for the loaded title image.
    unsafe { *((tls_array + off) as *const *mut u8) }
}

/// `sub_1405A5AF0` equivalent: returns number of extra-slot fan-out iterations (`0` if dirty-flag
/// fast path or already inside a nested setter call).
extern "C" fn setter_begin(entry: *const SetterEntry) -> u32 {
    // SAFETY: `entry` points into the leaked `SetterEntry` table.
    let dirty = unsafe { (*entry).dirty_flags };
    if dirty != 0 {
        return 0;
    }
    let prev = SETTER_DEPTH.with(|d| {
        let p = d.get();
        d.set(p.wrapping_add(1));
        p
    });
    if prev != 0 {
        return 0;
    }
    ACTIVE_EXTRA_COUNT.load(Ordering::Relaxed) as u32
}

/// `sub_1405A5A20` equivalent: switches current thread's title TLS slot byte to `EXTRA_TLS_SLOTS[idx]`
/// and sets active flag `+0x1110 = 1` so nested setters during fan-out execute on that slot directly.
extern "C" fn setter_select_slot(_entry: *const SetterEntry, rem: u32) {
    let extra_n = ACTIVE_EXTRA_COUNT.load(Ordering::Relaxed);
    let Some(idx) = extra_n.checked_sub(rem as usize) else {
        return;
    };
    if idx >= EXTRA_TLS_SLOTS.len() {
        return;
    }
    let tls = unsafe { current_title_tls_block() };
    if tls.is_null() {
        return;
    }
    if idx == 0 {
        let orig_slot = unsafe { *tls.add(TLS_SLOT_BYTE_OFFSET) };
        SAVED_TLS_SLOT.with(|s| s.set(orig_slot));
        SAVED_TLS_VALID.with(|v| v.set(true));
    }
    unsafe {
        *tls.add(TLS_SLOT_BYTE_OFFSET) = EXTRA_TLS_SLOTS[idx];
        *tls.add(TLS_ACTIVE_FLAG_OFFSET) = 1;
    }
}

/// `sub_1405A5B30` equivalent: restores original TLS slot byte and clears active flag `+0x1110 = 0`
/// right before invoking the original setter on the thread's own slot.
extern "C" fn setter_restore_slot(_entry: *const SetterEntry) {
    let was_saved = SAVED_TLS_VALID.with(|v| v.replace(false));
    if !was_saved {
        return;
    }
    let tls = unsafe { current_title_tls_block() };
    if tls.is_null() {
        return;
    }
    let orig_slot = SAVED_TLS_SLOT.with(Cell::get);
    unsafe {
        *tls.add(TLS_SLOT_BYTE_OFFSET) = orig_slot;
        *tls.add(TLS_ACTIVE_FLAG_OFFSET) = 0;
    }
}

/// `sub_1405A58C0` equivalent: for `dirty_flags != 0` setters, atomically ORs `dirty_flags`
/// into `GLOBAL_ARRAYS[40]` (`sub_offsets = [0x0, 0x18, 0x30]`, `+4` offset per `0x1405a5919`);
/// for `dirty_flags == 0` setters, decrements per-thread recursion depth.
extern "C" fn setter_finish(entry: *const SetterEntry) {
    // SAFETY: `entry` points into the leaked `SetterEntry` table.
    let dirty = unsafe { (*entry).dirty_flags };
    if dirty == 0 {
        SETTER_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        return;
    }
    let extra_n = ACTIVE_EXTRA_COUNT.load(Ordering::Relaxed).min(EXTRA_TLS_SLOTS.len());
    let subs = [
        ARR40_SUB_PTRS[0].load(Ordering::Relaxed),
        ARR40_SUB_PTRS[1].load(Ordering::Relaxed),
        ARR40_SUB_PTRS[2].load(Ordering::Relaxed),
    ];
    if subs[0] == 0 {
        return;
    }
    for &slot in &EXTRA_TLS_SLOTS[..extra_n] {
        let byte_off = (slot as usize) * 4 + 4;
        for &sub_base in &subs {
            // SAFETY: `sub_base + byte_off` lies inside our relocated `GLOBAL_ARRAYS[40]` arena.
            let cell = unsafe { &*((sub_base + byte_off) as *const AtomicU32) };
            cell.fetch_or(dirty, Ordering::AcqRel);
        }
    }
}

/// Exact `sub_1405A4E44` assembly wrapper:
/// - Fast path: if title TLS active flag `[tls + 0x1110] != 0`, tail-jumps to `[r11]` (`orig_tramp`).
/// - Slow path: preserves all Win64 argument regs (`rcx..r10`, `xmm0..xmm3`), copies 8 stack arg
///   qwords (`[rbp+0x30]`), fans out across extra slots when `dirty_flags == 0`, runs original on
///   stock slot, runs `setter_finish`, and preserves both `RAX` and `XMM0` return values.
#[unsafe(naked)]
unsafe extern "C" fn setter_dispatch() {
    naked_asm!(
        "mov rax, qword ptr gs:[0x58]",
        "test rax, rax",
        "jz 3f",
        "add rax, qword ptr [rip + {tls_off}]",
        "mov rax, qword ptr [rax]",
        "test rax, rax",
        "jz 3f",
        "cmp byte ptr [rax + 0x1110], 0",
        "je 2f",
        "3:",
        "jmp qword ptr [r11]",

        "2:",
        "push rbp",
        "mov rbp, rsp",
        "push rbx",
        "push rsi",
        "push rdi",
        "push r12",
        "sub rsp, 0x100",
        "mov qword ptr [rsp + 0x80], rcx",
        "mov qword ptr [rsp + 0x88], rdx",
        "mov qword ptr [rsp + 0x90], r8",
        "mov qword ptr [rsp + 0x98], r9",
        "mov qword ptr [rsp + 0xA0], r10",
        "movaps xmmword ptr [rsp + 0xB0], xmm0",
        "movaps xmmword ptr [rsp + 0xC0], xmm1",
        "movaps xmmword ptr [rsp + 0xD0], xmm2",
        "movaps xmmword ptr [rsp + 0xE0], xmm3",
        "mov rbx, r11",
        "mov rcx, rbx",
        "call {begin}",
        "mov r12d, eax",

        "4:",
        "test r12d, r12d",
        "jz 5f",
        "mov rcx, rbx",
        "mov edx, r12d",
        "call {select}",
        "lea rsi, [rbp + 0x30]",
        "lea rdi, [rsp + 0x20]",
        "mov ecx, 8",
        "rep movsq",
        "mov rcx, qword ptr [rsp + 0x80]",
        "mov rdx, qword ptr [rsp + 0x88]",
        "mov r8,  qword ptr [rsp + 0x90]",
        "mov r9,  qword ptr [rsp + 0x98]",
        "mov r10, qword ptr [rsp + 0xA0]",
        "movaps xmm0, xmmword ptr [rsp + 0xB0]",
        "movaps xmm1, xmmword ptr [rsp + 0xC0]",
        "movaps xmm2, xmmword ptr [rsp + 0xD0]",
        "movaps xmm3, xmmword ptr [rsp + 0xE0]",
        "call qword ptr [rbx]",
        "dec r12d",
        "jmp 4b",

        "5:",
        "mov rcx, rbx",
        "call {restore}",
        "lea rsi, [rbp + 0x30]",
        "lea rdi, [rsp + 0x20]",
        "mov ecx, 8",
        "rep movsq",
        "mov rcx, qword ptr [rsp + 0x80]",
        "mov rdx, qword ptr [rsp + 0x88]",
        "mov r8,  qword ptr [rsp + 0x90]",
        "mov r9,  qword ptr [rsp + 0x98]",
        "mov r10, qword ptr [rsp + 0xA0]",
        "movaps xmm0, xmmword ptr [rsp + 0xB0]",
        "movaps xmm1, xmmword ptr [rsp + 0xC0]",
        "movaps xmm2, xmmword ptr [rsp + 0xD0]",
        "movaps xmm3, xmmword ptr [rsp + 0xE0]",
        "call qword ptr [rbx]",
        "mov qword ptr [rsp + 0xA8], rax",
        "movaps xmmword ptr [rsp + 0xF0], xmm0",
        "mov rcx, rbx",
        "call {finish}",
        "mov rax, qword ptr [rsp + 0xA8]",
        "movaps xmm0, xmmword ptr [rsp + 0xF0]",
        "add rsp, 0x100",
        "pop r12",
        "pop rdi",
        "pop rsi",
        "pop rbx",
        "pop rbp",
        "ret",
        tls_off = sym TLS_SLOT_OFFSET_BYTES,
        begin = sym setter_begin,
        select = sym setter_select_slot,
        restore = sym setter_restore_slot,
        finish = sym setter_finish,
    );
}

// ---------------------------------------------------------------------------
// Phase C Runtime: Particle Manager Constructor Detour (`sub_1400D02A0`)
// ---------------------------------------------------------------------------

type Fn4 = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
type Fn1 = unsafe extern "C" fn(usize) -> usize;
type Fn0 = unsafe extern "C" fn() -> usize;

unsafe extern "C" fn wrap_particle_mgr_ctor(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_PARTICLE_MGR_CTOR.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    if a1 != 0
        && let Some(layout) = PARTICLE_LAYOUT.get()
    {
        for i in 0..3 {
            let dst = (a1 + layout.sub_offsets[i]) as *mut u8;
            let fill = PARTICLE_MGR_SUBARRAYS[i].2;
            unsafe {
                std::ptr::write_bytes(dst, fill, layout.sub_sizes[i]);
            }
        }
    }
    ret
}

// ---------------------------------------------------------------------------
// Phase D Runtime: Async Queue Post-Call Allocator Wrapper (`sub_1400CBC10`)
// ---------------------------------------------------------------------------

unsafe extern "C" fn wrap_async_queue_init(a1: usize) -> usize {
    let base = TITLE_BASE.load(Ordering::Acquire);
    let target: Fn1 = unsafe { std::mem::transmute(base + ASYNC_QUEUE_CALL_TARGET_RVA) };
    let ret = unsafe { target(a1) };
    let new_sz = ASYNC_QUEUE_NEW_SIZE.load(Ordering::Acquire);
    let growth = new_sz.saturating_sub(ASYNC_QUEUE_SLOT_BASE_OFF);
    if a1 != 0 && growth >= 0x38 {
        let alloc_fn: Fn0 = unsafe { std::mem::transmute(base + ASYNC_QUEUE_ALLOC_RVA) };
        let total_slots = growth >> 3;
        for slot in 6..total_slots {
            let ptr = unsafe { alloc_fn() };
            let dst = (a1 + ASYNC_QUEUE_SLOT_BASE_OFF + slot * 8) as *mut usize;
            unsafe {
                *dst = ptr;
            }
        }
    }
    ret
}

// ---------------------------------------------------------------------------
// Phase E Runtime: Shadow-Slot Overflow Maps (`sub_1400CB530` / `sub_1400CBA90` / `sub_1400CBDE0`)
// ---------------------------------------------------------------------------

/// Concurrent overflow table for `PATCH_SHADOW_SLOT_5` (`slot >= 5`).
/// Maps `base_ptr -> Box<[u64; 6]>` (3 extra slots `5, 6, 7` x 2 banks `0, 1`), giving each
/// entry a stable heap address even across map growth.
pub struct ShadowSlot5Map {
    inner: RwLock<HashMap<usize, Box<[u64; 6]>>>,
}

impl ShadowSlot5Map {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    /// Returns a stable pointer to the overflow `u64` slot for `(base_ptr, slot, bank)`.
    /// Index formula matches `0x1400cb8dc`: `min((slot - 5) * 2 + bank, 5)`.
    pub fn lookup_or_insert(&self, base_ptr: usize, slot: usize, bank: usize) -> *mut u64 {
        let idx = slot
            .saturating_sub(5)
            .saturating_mul(2)
            .saturating_add(bank)
            .min(5);
        {
            let map = self.inner.read().unwrap_or_else(|e| e.into_inner());
            if let Some(arr) = map.get(&base_ptr) {
                let ptr = arr.as_ptr() as *mut u64;
                return unsafe { ptr.add(idx) };
            }
        }
        let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(base_ptr).or_insert_with(|| Box::new([0u64; 6]));
        let ptr = entry.as_mut_ptr();
        unsafe { ptr.add(idx) }
    }

    /// Zeroes all 6 overflow qwords for `base_ptr` if present (`sub_1400CBA90`).
    pub fn reset_base(&self, base_ptr: usize) -> bool {
        let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
        if let Some(arr) = map.get_mut(&base_ptr) {
            **arr = [0u64; 6];
            true
        } else {
            false
        }
    }
}

/// Concurrent overflow table for `PATCH_SHADOW_SLOT_80` (`index >= 0x50`).
/// Maps `(base_rdx, off_rax >> 4, idx_rcx) -> Box<[u8; 32]>` (`sub_1400CBDE0`).
pub struct ShadowSlot80Map {
    inner: RwLock<HashMap<(usize, usize, usize), Box<[u8; 32]>>>,
}

impl ShadowSlot80Map {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    /// Looks up or allocates the 32-byte entry for `(base_rdx, off_rax >> 4, idx_rcx)` and
    /// refreshes its 32 bytes from `*(usize*)(*(usize*)base_rdx + idx_rcx * 8)` when readable.
    ///
    /// # Safety
    /// When `copy_template` is `true`, `base_rdx` must point to a valid table pointer whose
    /// `idx_rcx` entry points to a readable 32-byte record.
    pub unsafe fn lookup_or_insert(
        &self,
        base_rdx: usize,
        off_rax: usize,
        idx_rcx: usize,
        copy_template: bool,
    ) -> *mut u8 {
        let key = (base_rdx, off_rax >> 4, idx_rcx);
        let dst_ptr = {
            let map = self.inner.read().unwrap_or_else(|e| e.into_inner());
            map.get(&key).map(|b| b.as_ptr() as *mut u8)
        }
        .unwrap_or_else(|| {
            let mut map = self.inner.write().unwrap_or_else(|e| e.into_inner());
            let entry = map.entry(key).or_insert_with(|| Box::new([0u8; 32]));
            entry.as_mut_ptr()
        });
        if copy_template && base_rdx >= 0x1_0000 {
            let tbl = unsafe { *(base_rdx as *const usize) };
            if tbl >= 0x1_0000 {
                let src = unsafe { *((tbl + idx_rcx * 8) as *const usize) };
                if src >= 0x1_0000 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(src as *const u8, dst_ptr, 32);
                    }
                }
            }
        }
        dst_ptr
    }
}

static SLOT5_OVERFLOW: OnceLock<ShadowSlot5Map> = OnceLock::new();
static SLOT80_OVERFLOW: OnceLock<ShadowSlot80Map> = OnceLock::new();

fn slot5_map() -> &'static ShadowSlot5Map {
    SLOT5_OVERFLOW.get_or_init(ShadowSlot5Map::new)
}

fn slot80_map() -> &'static ShadowSlot80Map {
    SLOT80_OVERFLOW.get_or_init(ShadowSlot80Map::new)
}

extern "C" fn shadow_slot5_lookup(base_ptr: usize, slot: usize, bank: usize) -> *mut u64 {
    slot5_map().lookup_or_insert(base_ptr, slot, bank)
}

extern "C" fn shadow_slot80_lookup(base_rdx: usize, off_rax: usize, idx_rcx: usize) -> *mut u8 {
    unsafe { slot80_map().lookup_or_insert(base_rdx, off_rax, idx_rcx, true) }
}

/// Bridge matching `0x1400ca5b0`: preserves flags, volatile GPRs, and `xmm0..xmm5`,
/// passes `(base_ptr=[rbp+0x28], slot=[rbp+0x20], bank=[rbp+0x18])` to `shadow_slot5_lookup`.
#[unsafe(naked)]
unsafe extern "C" fn slot5_bridge() {
    naked_asm!(
        "pushfq",
        "push rbp",
        "mov rbp, rsp",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "lea rsp, [rsp - 0x80]",
        "and rsp, -16",
        "movups xmmword ptr [rsp + 0x20], xmm0",
        "movups xmmword ptr [rsp + 0x30], xmm1",
        "movups xmmword ptr [rsp + 0x40], xmm2",
        "movups xmmword ptr [rsp + 0x50], xmm3",
        "movups xmmword ptr [rsp + 0x60], xmm4",
        "movups xmmword ptr [rsp + 0x70], xmm5",
        "mov rcx, qword ptr [rbp + 0x28]",
        "mov rdx, qword ptr [rbp + 0x20]",
        "mov r8,  qword ptr [rbp + 0x18]",
        "call {lookup}",
        "movups xmm0, xmmword ptr [rsp + 0x20]",
        "movups xmm1, xmmword ptr [rsp + 0x30]",
        "movups xmm2, xmmword ptr [rsp + 0x40]",
        "movups xmm3, xmmword ptr [rsp + 0x50]",
        "movups xmm4, xmmword ptr [rsp + 0x60]",
        "movups xmm5, xmmword ptr [rsp + 0x70]",
        "lea rsp, [rbp - 0x30]",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rbp",
        "popfq",
        "ret",
        lookup = sym shadow_slot5_lookup,
    );
}

/// Bridge matching `0x1400ca626` for `PATCH_SHADOW_SLOT_80`.
#[unsafe(naked)]
unsafe extern "C" fn slot80_bridge() {
    naked_asm!(
        "pushfq",
        "push rbp",
        "mov rbp, rsp",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "lea rsp, [rsp - 0x80]",
        "and rsp, -16",
        "movups xmmword ptr [rsp + 0x20], xmm0",
        "movups xmmword ptr [rsp + 0x30], xmm1",
        "movups xmmword ptr [rsp + 0x40], xmm2",
        "movups xmmword ptr [rsp + 0x50], xmm3",
        "movups xmmword ptr [rsp + 0x60], xmm4",
        "movups xmmword ptr [rsp + 0x70], xmm5",
        "mov rcx, qword ptr [rbp + 0x28]",
        "mov rdx, qword ptr [rbp + 0x20]",
        "mov r8,  qword ptr [rbp + 0x18]",
        "call {lookup}",
        "movups xmm0, xmmword ptr [rsp + 0x20]",
        "movups xmm1, xmmword ptr [rsp + 0x30]",
        "movups xmm2, xmmword ptr [rsp + 0x40]",
        "movups xmm3, xmmword ptr [rsp + 0x50]",
        "movups xmm4, xmmword ptr [rsp + 0x60]",
        "movups xmm5, xmmword ptr [rsp + 0x70]",
        "lea rsp, [rbp - 0x30]",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rbp",
        "popfq",
        "ret",
        lookup = sym shadow_slot80_lookup,
    );
}

// 6 `PATCH_SHADOW_SLOT_5` thunks (`0x1400ca6e0..0x1400ca7ba`)
#[unsafe(naked)]
unsafe extern "C" fn thunk_slot5_0() {
    naked_asm!(
        "cmp edi, 5",
        "jae 2f",
        "mov r12, qword ptr [r13 + rdi * 8]",
        "ret",
        "2:",
        "push rax",
        "push r13",
        "push rdi",
        "push 0",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov r12, qword ptr [rax]",
        "pop rax",
        "ret",
        bridge = sym slot5_bridge,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn thunk_slot5_1() {
    naked_asm!(
        "cmp edi, 5",
        "jae 2f",
        "mov qword ptr [r13 + rdi * 8], r12",
        "ret",
        "2:",
        "push rax",
        "push r13",
        "push rdi",
        "push 0",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov qword ptr [rax], r12",
        "pop rax",
        "ret",
        bridge = sym slot5_bridge,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn thunk_slot5_2() {
    naked_asm!(
        "pushfq",
        "cmp edi, 5",
        "jae 2f",
        "mov qword ptr [r13 + rdi * 8 + 0x28], 0",
        "popfq",
        "ret",
        "2:",
        "push rax",
        "push r13",
        "push rdi",
        "push 1",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov qword ptr [rax], 0",
        "pop rax",
        "popfq",
        "ret",
        bridge = sym slot5_bridge,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn thunk_slot5_3() {
    naked_asm!(
        "cmp r12d, 5",
        "jae 2f",
        "mov rbx, qword ptr [r14 + r12 * 8 + 0x28]",
        "ret",
        "2:",
        "push rax",
        "push r14",
        "push r12",
        "push 1",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov rbx, qword ptr [rax]",
        "pop rax",
        "ret",
        bridge = sym slot5_bridge,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn thunk_slot5_4() {
    naked_asm!(
        "cmp r12d, 5",
        "jae 2f",
        "mov qword ptr [r14 + r12 * 8 + 0x28], rbx",
        "ret",
        "2:",
        "push rax",
        "push r14",
        "push r12",
        "push 1",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov qword ptr [rax], rbx",
        "pop rax",
        "ret",
        bridge = sym slot5_bridge,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn thunk_slot5_5() {
    naked_asm!(
        "pushfq",
        "cmp r12d, 5",
        "jae 2f",
        "mov qword ptr [r14 + r12 * 8], 0",
        "popfq",
        "ret",
        "2:",
        "push rax",
        "push r14",
        "push r12",
        "push 0",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov qword ptr [rax], 0",
        "pop rax",
        "popfq",
        "ret",
        bridge = sym slot5_bridge,
    );
}

// 2 `PATCH_SHADOW_SLOT_80` thunks (`0x1400ca69c`, `0x1400ca6be`)
#[unsafe(naked)]
unsafe extern "C" fn thunk_slot80_0() {
    naked_asm!(
        "pushfq",
        "cmp eax, 0x50",
        "jae 2f",
        "mov rax, qword ptr [rax + rdx]",
        "mov r12, qword ptr [rax + rcx * 8]",
        "popfq",
        "ret",
        "2:",
        "push rdx",
        "push rax",
        "push rcx",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov r12, rax",
        "popfq",
        "ret",
        bridge = sym slot80_bridge,
    );
}

#[unsafe(naked)]
unsafe extern "C" fn thunk_slot80_1() {
    naked_asm!(
        "pushfq",
        "cmp eax, 0x50",
        "jae 2f",
        "mov rax, qword ptr [rax + rdx]",
        "mov r15, qword ptr [rax + rcx * 8]",
        "popfq",
        "ret",
        "2:",
        "push rdx",
        "push rax",
        "push rcx",
        "call {bridge}",
        "lea rsp, [rsp + 0x18]",
        "mov r15, rax",
        "popfq",
        "ret",
        bridge = sym slot80_bridge,
    );
}

// ---------------------------------------------------------------------------
// Phase E Runtime: Post-Call Dispatcher for 18 `SHADOW_DISPATCH_SITES` + `CALL_92_RVA`
// ---------------------------------------------------------------------------

const POST_CALL_ID_CALL92: usize = SHADOW_DISPATCH_SITES.len();

thread_local! {
    static POST_CALL_STACK: RefCell<Vec<(usize, usize, usize)>> = const { RefCell::new(Vec::new()) };
}

extern "C" fn post_call_enter(site_id: usize, orig_ret: usize, arg0: usize) -> usize {
    POST_CALL_STACK.with(|s| s.borrow_mut().push((site_id, orig_ret, arg0)));
    let base = TITLE_BASE.load(Ordering::Acquire);
    if site_id < SHADOW_DISPATCH_SITES.len() {
        base + SHADOW_DISPATCH_SITES[site_id].target_rva
    } else {
        base + CALL_92_TARGET_RVA
    }
}

extern "C" fn post_call_leave() -> usize {
    let Some((site_id, orig_ret, arg0)) = POST_CALL_STACK.with(|s| s.borrow_mut().pop()) else {
        return 0;
    };
    if site_id < SHADOW_DISPATCH_SITES.len() {
        unsafe { run_shadow_dispatch_post(arg0, site_id) };
    } else if site_id == POST_CALL_ID_CALL92 {
        slot5_map().reset_base(arg0);
    }
    orig_ret
}

/// Exact `sub_1400CFD60` post-call replication/init across extra recording slots.
unsafe fn run_shadow_dispatch_post(arg0: usize, site_id: usize) {
    let site = &SHADOW_DISPATCH_SITES[site_id];
    let extra_n = ACTIVE_EXTRA_COUNT.load(Ordering::Relaxed).min(EXTRA_TLS_SLOTS.len());
    if extra_n == 0 || site.offsets.is_empty() {
        return;
    }
    let base = TITLE_BASE.load(Ordering::Acquire);
    let target_fn: Fn1 = unsafe { std::mem::transmute(base + site.target_rva) };
    let base_bias: isize = -4 - isize::from(site.mode == 0);
    let arr_bases = ALL_ARR_BASES.get();

    for &off in site.offsets {
        let src = (arg0 as isize).wrapping_add(off) as usize;
        for (slot_i, &tls_slot) in EXTRA_TLS_SLOTS[..extra_n].iter().enumerate() {
            let slot_idx: isize = match site.mode {
                0 => (tls_slot as isize) + 1,
                1 => tls_slot as isize,
                _ => 5 + (slot_i as isize),
            };
            let dst = if site.kind == 1 {
                let Some(bases) = arr_bases else {
                    continue;
                };
                bases[site.global_array_idx] + site.elem_size * (slot_idx as usize)
            } else {
                (src as isize).wrapping_add((site.elem_size as isize) * (base_bias + slot_idx))
                    as usize
            };
            if site.copy_from_base {
                if src >= 0x1_0000 && dst >= 0x1_0000 {
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            src as *const u8,
                            dst as *mut u8,
                            site.elem_size,
                        );
                    }
                }
            } else {
                let _ = unsafe { target_fn(dst) };
            }
        }
    }
}

/// Exact `sub_1405B2FA0` post-call trampoline: saves argument registers, records `(site_id, ret, rcx)`,
/// jumps to target with replaced return address, then runs `post_call_leave` preserving `RAX` + `XMM0`.
#[unsafe(naked)]
unsafe extern "C" fn post_call_dispatch() {
    naked_asm!(
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "sub rsp, 0x68",
        "movups xmmword ptr [rsp + 0x20], xmm0",
        "movups xmmword ptr [rsp + 0x30], xmm1",
        "movups xmmword ptr [rsp + 0x40], xmm2",
        "movups xmmword ptr [rsp + 0x50], xmm3",
        "mov qword ptr [rsp + 0x60], r10",
        "mov r8, rcx",
        "mov rdx, qword ptr [rsp + 0x88]",
        "mov rcx, r11",
        "call {enter}",
        "movups xmm0, xmmword ptr [rsp + 0x20]",
        "movups xmm1, xmmword ptr [rsp + 0x30]",
        "movups xmm2, xmmword ptr [rsp + 0x40]",
        "movups xmm3, xmmword ptr [rsp + 0x50]",
        "mov r10, qword ptr [rsp + 0x60]",
        "add rsp, 0x68",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "lea r11, [rip + 2f]",
        "mov qword ptr [rsp], r11",
        "jmp rax",

        "2:",
        "sub rsp, 0x40",
        "mov qword ptr [rsp + 0x20], rax",
        "movups xmmword ptr [rsp + 0x28], xmm0",
        "call {leave}",
        "mov r11, rax",
        "mov rax, qword ptr [rsp + 0x20]",
        "movups xmm0, xmmword ptr [rsp + 0x28]",
        "add rsp, 0x40",
        "jmp r11",
        enter = sym post_call_enter,
        leave = sym post_call_leave,
    );
}

// ---------------------------------------------------------------------------
// Phase E Runtime: 4 Single-Function Hooks (`CC750`, `CFC00`, `CFF40`, `CB480`)
// ---------------------------------------------------------------------------

/// Clones `GLOBAL_ARRAYS[3]` template `[+0x30]` into extra slots `8*slot+8` and `8*slot+16`
/// (`sub_1400CC750` & `sub_1400CFC00`).
unsafe fn clone_arr3_extra_slots() {
    let arr3 = ARR3_BASE.load(Ordering::Acquire);
    let base = TITLE_BASE.load(Ordering::Acquire);
    let extra_n = ACTIVE_EXTRA_COUNT.load(Ordering::Relaxed).min(EXTRA_TLS_SLOTS.len());
    if arr3 == 0 || base == 0 || extra_n == 0 {
        return;
    }
    let template = unsafe { *((arr3 + 0x30) as *const usize) };
    if template < 0x1_0000 {
        return;
    }
    let alloc_fn: Fn1 = unsafe { std::mem::transmute(base + ARR3_EXTRA_ALLOC_RVA) };
    for &tls_slot in &EXTRA_TLS_SLOTS[..extra_n] {
        let s = tls_slot as usize;
        for add_off in [8usize, 16usize] {
            let entry_ptr = (arr3 + s * 8 + add_off) as *mut usize;
            let mut dst = unsafe { *entry_ptr };
            if dst == 0 {
                dst = unsafe { alloc_fn(ARR3_EXTRA_ALLOC_SIZE) };
            }
            if dst >= 0x1_0000 {
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        template as *const u8,
                        dst as *mut u8,
                        ARR3_EXTRA_ALLOC_SIZE,
                    );
                    *entry_ptr = dst;
                }
            }
        }
    }
}

unsafe extern "C" fn wrap_slot_viewports_maker(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
) -> usize {
    let orig: Fn4 =
        unsafe { std::mem::transmute(ORIG_SLOT_VIEWPORTS_MAKER.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    unsafe { clone_arr3_extra_slots() };
    ret
}

unsafe extern "C" fn wrap_slot_viewports_refresh(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
) -> usize {
    let orig: Fn4 =
        unsafe { std::mem::transmute(ORIG_SLOT_VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    unsafe { clone_arr3_extra_slots() };
    ret
}

/// Resets `GLOBAL_ARRAYS[47]` extra slots to `0xFF` after original array reset (`sub_1400CFF40`).
unsafe extern "C" fn wrap_array_reset(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_ARRAY_RESET.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    let arr47 = ARR47_BASE.load(Ordering::Acquire);
    let extra_n = ACTIVE_EXTRA_COUNT.load(Ordering::Relaxed).min(EXTRA_TLS_SLOTS.len());
    if arr47 != 0 && extra_n != 0 {
        let spec = &GLOBAL_ARRAYS[47];
        for &sub_off in spec.sub_offsets {
            for (idx, &tls_slot) in EXTRA_TLS_SLOTS[..extra_n].iter().enumerate() {
                let elem_idx = fill_slot_index(spec.slot_mode, idx, tls_slot);
                let dst = (arr47 + sub_off + spec.elem_stride * elem_idx) as *mut u8;
                unsafe {
                    std::ptr::write_bytes(dst, 0xFF, spec.elem_stride);
                }
            }
        }
    }
    ret
}

/// First-frame marker on `frame_run_render_phases` (`0x043c38a0`, `sub_1400CB480`).
unsafe extern "C" fn wrap_run_render_phases(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
) -> usize {
    if !RUN_RENDER_PHASES_LOGGED.swap(true, Ordering::AcqRel) {
        tracing::info!(
            threads = ACTIVE_THREADS.load(Ordering::Relaxed),
            max_tls = format_args!("{:#x}", MAX_TLS_SLOT.load(Ordering::Relaxed)),
            "Group 19: frame_run_render_phases active"
        );
    }
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_RUN_RENDER_PHASES.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2, a3, a4) }
}

// ---------------------------------------------------------------------------
// Pre-Verification Helpers
// ---------------------------------------------------------------------------

fn verify_expect(image: &[u8], label: &str, spec: &ExpectPatchSpec) -> Result<()> {
    let end = spec
        .rva
        .checked_add(spec.expect.len())
        .ok_or_else(|| anyhow::anyhow!("{label}: RVA overflow at {:#x}", spec.rva))?;
    if end > image.len() {
        bail!("{label}: RVA {:#x}..{end:#x} outside image ({:#x})", spec.rva, image.len());
    }
    let got = &image[spec.rva..end];
    if got != spec.expect {
        bail!(
            "{label}: bytes at {:#x} differ: got {got:02x?}, expected {:02x?}",
            spec.rva,
            spec.expect
        );
    }
    Ok(())
}

fn verify_call5(image: &[u8], label: &str, call_rva: usize, expect: &[u8; 5], target_rva: usize) -> Result<()> {
    if call_rva + 5 > image.len() {
        bail!("{label}: call RVA {call_rva:#x} outside image");
    }
    let got = &image[call_rva..call_rva + 5];
    if got != expect {
        bail!("{label}: bytes at {call_rva:#x} differ: got {got:02x?}, expected {expect:02x?}");
    }
    let rel = i32::from_le_bytes(expect[1..5].try_into().unwrap());
    let decoded_target = (call_rva as i64 + 5 + i64::from(rel)) as usize;
    if decoded_target != target_rva {
        bail!("{label}: call at {call_rva:#x} targets {decoded_target:#x}, expected {target_rva:#x}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Main Installer (`install`) — All 6 Phases (A–F), Fully Pre-Verified & Transactional
// ---------------------------------------------------------------------------

/// Installs Group 19 (`5 -> N` title recording threads, `N in 6..=8`) on the mapped RAGE 9
/// `1.0.2.1` image. Leaves async compute (`0x019f4f78`) untouched.
///
/// # Safety
/// Must be called once during single-threaded startup after `verify_rage_1021_mapped` and
/// `crate::tls::redirect`, before any title code executes.
pub unsafe fn install(base: usize, size: usize, threads: u32) -> Result<InstallReport> {
    let max_tls = max_tls_for_threads(threads)?;
    let extra_slots = active_extra_tls_slots(threads);
    let text_ranges = crate::rage_hook::executable_text_ranges();
    let pdata_ranges = crate::rage_hook::pdata_function_ranges();
    if text_ranges.is_empty() {
        bail!("Group 19: executable .text ranges unavailable");
    }

    // SAFETY: mapped title image, single-threaded startup.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };

    // =========================================================================
    // PRE-VERIFICATION STAGE (ZERO `.text` MUTATIONS UNTIL EVERY CHECK PASSES!)
    // =========================================================================

    // --- Verify Phase A: 52 Global Arrays + 4,224 RIP-relative xrefs ---
    for spec in &GLOBAL_ARRAYS {
        if spec.rva.checked_add(spec.orig_size).is_none_or(|e| e > size) {
            bail!("Phase A: GLOBAL_ARRAYS[{}] ({:#x}+{:#x}) outside image", spec.index, spec.rva, spec.orig_size);
        }
    }
    let (xrefs, _counts) = scan_global_array_xrefs(image, &text_ranges, &pdata_ranges)?;

    // --- Verify Phase B: 100 Per-Thread Setters prologues ---
    let mut setter_prologues: Vec<(usize, Vec<usize>)> = Vec::with_capacity(PER_THREAD_SETTERS.len());
    for s in &PER_THREAD_SETTERS {
        if !crate::rage_hook::is_executable_text_rva(s.rva, 16) {
            bail!("Phase B: setter[{}] ({:#x}) outside executable .text", s.index, s.rva);
        }
        let max_len = (size - s.rva).min(64);
        let (plen, rels) = measure_detour_prologue(&image[s.rva..s.rva + max_len], 5)
            .map_err(|e| anyhow::anyhow!("Phase B: setter[{}] ({:#x}) prologue decode failed: {e}", s.index, s.rva))?;
        setter_prologues.push((plen, rels));
    }

    // --- Verify Phase C: Particle Manager size, 9 field sites, ctor prologue ---
    let pm_layout = compute_particle_mgr_layout(max_tls);
    verify_expect(image, "Phase C particle_mgr size[0]", &PARTICLE_MGR_SIZE_PATCHES[0])?;
    verify_expect(image, "Phase C particle_mgr size[1]", &PARTICLE_MGR_SIZE_PATCHES[1])?;
    for &(site_rva, sub_idx) in &PARTICLE_MGR_FIELD_SITES {
        if site_rva + 4 > size {
            bail!("Phase C: particle field site {site_rva:#x} outside image");
        }
        let got = u32::from_le_bytes(image[site_rva..site_rva + 4].try_into().unwrap());
        let exp = PARTICLE_MGR_SUBARRAYS[sub_idx].0 as u32;
        if got != exp {
            bail!("Phase C: particle field site {site_rva:#x}: got {got:#x}, expected {exp:#x}");
        }
    }

    // --- Verify Phase D: Async queue size + call + 8 object size patches ---
    let async_q_size = compute_async_queue_size(max_tls);
    verify_expect(image, "Phase D async_queue size[0]", &PATCH_ASYNC_QUEUE_SIZE[0])?;
    verify_expect(image, "Phase D async_queue size[1]", &PATCH_ASYNC_QUEUE_SIZE[1])?;
    verify_call5(
        image,
        "Phase D async_queue call",
        ASYNC_QUEUE_CALL_RVA,
        &ASYNC_QUEUE_CALL_EXPECT,
        ASYNC_QUEUE_CALL_TARGET_RVA,
    )?;
    for (idx, p) in OBJECT_SIZE_PATCHES.iter().enumerate() {
        verify_expect(
            image,
            &format!("Phase D object_size[{idx}]"),
            &ExpectPatchSpec { rva: p.rva, expect: p.expect },
        )?;
    }

    // --- Verify Phase E: 18 shadow dispatch calls, 6 slot5, 2 slot80, CALL_92, 5 single functions ---
    for s in &SHADOW_DISPATCH_SITES {
        verify_call5(
            image,
            &format!("Phase E shadow_dispatch[{}]", s.index),
            s.call_rva,
            &s.expect_call,
            s.target_rva,
        )?;
    }
    for (idx, spec) in PATCH_SHADOW_SLOT_5.iter().enumerate() {
        verify_expect(image, &format!("Phase E shadow_slot5[{idx}]"), spec)?;
    }
    for (idx, spec) in PATCH_SHADOW_SLOT_80.iter().enumerate() {
        verify_expect(image, &format!("Phase E shadow_slot80[{idx}]"), spec)?;
    }
    verify_call5(
        image,
        "Phase E CALL_92",
        CALL_92_RVA,
        &CALL_92_EXPECT,
        CALL_92_TARGET_RVA,
    )?;
    let single_fn_rvas = [
        ("PARTICLE_MGR_CTOR", PARTICLE_MGR_CTOR_RVA),
        ("FN_SLOT_VIEWPORTS_MAKER", FN_SLOT_VIEWPORTS_MAKER_RVA),
        ("FN_SLOT_VIEWPORTS_REFRESH", FN_SLOT_VIEWPORTS_REFRESH_RVA),
        ("FN_ARRAY_RESET", FN_ARRAY_RESET_RVA),
        ("FN_RUN_RENDER_PHASES", FN_RUN_RENDER_PHASES_RVA),
    ];
    let mut single_fn_prologues: Vec<(usize, Vec<usize>)> = Vec::with_capacity(5);
    for (name, rva) in single_fn_rvas {
        if !crate::rage_hook::is_executable_text_rva(rva, 16) {
            bail!("Phase E: {name} ({rva:#x}) outside executable .text");
        }
        let max_len = (size - rva).min(64);
        let (plen, rels) = measure_detour_prologue(&image[rva..rva + max_len], 5)
            .map_err(|e| anyhow::anyhow!("Phase E: {name} ({rva:#x}) prologue decode failed: {e}"))?;
        single_fn_prologues.push((plen, rels));
    }

    // --- Verify Phase F: TLS writer/reader, 3 rank bounds, contexts slot mask, thread count ---
    verify_expect(image, "Phase F PATCH_SLOT_TLS_WRITER", &PATCH_SLOT_TLS_WRITER)?;
    verify_expect(image, "Phase F PATCH_SLOT_TLS_READER", &PATCH_SLOT_TLS_READER)?;
    for (idx, spec) in PATCH_RANK_BOUNDS.iter().enumerate() {
        verify_expect(image, &format!("Phase F PATCH_RANK_BOUNDS[{idx}]"), spec)?;
    }
    verify_expect(image, "Phase F PATCH_CONTEXTS_SLOT_MASK", &PATCH_CONTEXTS_SLOT_MASK)?;
    verify_expect(image, "Phase F PATCH_THREAD_COUNT", &PATCH_THREAD_COUNT)?;

    // =========================================================================
    // ALLOCATE NEAR REGIONS & PRE-COMPUTE ALL RELOCATED DISPLACEMENTS
    // =========================================================================

    let mut journal = PatchRollback::new();

    let (arr_offsets, arena_bytes) = compute_global_arena_layout(max_tls);
    let arena_ptr = alloc_near_region(base, size, arena_bytes)?;
    journal.track_alloc(arena_ptr.cast());
    let mut new_arr_addrs = [0usize; 52];
    for i in 0..52 {
        new_arr_addrs[i] = arena_ptr as usize + arr_offsets[i];
    }

    // Pre-verify every single `disp32` fits in `i32` before touching `.text`!
    let mut disp32_patches: Vec<(usize, i32)> = Vec::with_capacity(xrefs.len());
    for x in &xrefs {
        let old_disp = i32::from_le_bytes(
            image[x.disp32_rva..x.disp32_rva + 4].try_into().unwrap(),
        );
        let delta = (new_arr_addrs[x.arr_idx] as i64) - ((base + GLOBAL_ARRAYS[x.arr_idx].rva) as i64);
        let new_disp = i64::from(old_disp) + delta;
        let new_i32 = i32::try_from(new_disp).map_err(|_| {
            anyhow::anyhow!(
                "Phase A: relocated disp32 overflow at {:#x} for GLOBAL_ARRAYS[{}]",
                x.disp32_rva,
                x.arr_idx
            )
        })?;
        disp32_patches.push((x.disp32_rva, new_i32));
    }

    // Copy original array contents into arena & initialize `FillFf` slots (`[7]`, `[46]`, `[47]`).
    for spec in &GLOBAL_ARRAYS {
        let dst = new_arr_addrs[spec.index] as *mut u8;
        let src = (base + spec.rva) as *const u8;
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, spec.orig_size);
        }
        if spec.init_mode == ArrayInitMode::FillFf {
            for &sub_off in spec.sub_offsets {
                for (slot_i, &tls_slot) in extra_slots.iter().enumerate() {
                    let elem_idx = fill_slot_index(spec.slot_mode, slot_i, tls_slot);
                    let p = (new_arr_addrs[spec.index] + sub_off + spec.elem_stride * elem_idx)
                        as *mut u8;
                    unsafe {
                        std::ptr::write_bytes(p, 0xFF, spec.elem_stride);
                    }
                }
            }
        }
    }

    // Publish runtime state before any hooks can ever execute.
    TITLE_BASE.store(base, Ordering::Release);
    ACTIVE_THREADS.store(threads, Ordering::Release);
    ACTIVE_EXTRA_COUNT.store(extra_slots.len(), Ordering::Release);
    MAX_TLS_SLOT.store(u32::from(max_tls), Ordering::Release);
    TLS_SLOT_OFFSET_BYTES.store(
        (crate::tls::title_tls_index().unwrap_or(0) as usize) * 8,
        Ordering::Release,
    );
    for (sub_i, &sub_off) in GLOBAL_ARRAYS[40].sub_offsets.iter().enumerate() {
        ARR40_SUB_PTRS[sub_i].store(new_arr_addrs[40] + sub_off, Ordering::Release);
    }
    ARR3_BASE.store(new_arr_addrs[3], Ordering::Release);
    ARR47_BASE.store(new_arr_addrs[47], Ordering::Release);
    let _ = ALL_ARR_BASES.set(new_arr_addrs);
    let _ = PARTICLE_LAYOUT.set(pm_layout);
    ASYNC_QUEUE_NEW_SIZE.store(async_q_size, Ordering::Release);
    let _ = slot5_map();
    let _ = slot80_map();

    // Allocate near executable pool (32 KiB holds all stubs, trampolines & TLS thunks comfortably).
    let mut code_pool = NearCodePool::new(base, size, 32 * 1024)?;
    journal.track_alloc(code_pool.base.cast());

    // =========================================================================
    // COMMIT PHASE A: Rewrite All Global Array Xrefs in `.text` FIRST
    // =========================================================================
    for &(sec_lo, sec_hi) in &text_ranges {
        let sec_hi = sec_hi.min(size);
        let in_sec: Vec<(usize, i32)> = disp32_patches
            .iter()
            .copied()
            .filter(|&(rva, _)| rva >= sec_lo && rva + 4 <= sec_hi)
            .collect();
        unsafe { journal.write_section_disp32s(base, sec_lo, sec_hi, &in_sec)? };
    }

    // =========================================================================
    // COMMIT PHASE B: 100 Per-Thread State Setters (Reading Post-Phase-A Prologues!)
    // =========================================================================
    let setter_entries: Vec<SetterEntry> = PER_THREAD_SETTERS
        .iter()
        .map(|s| SetterEntry {
            orig_tramp: 0,
            dirty_flags: s.dirty_flags,
            _pad: 0,
        })
        .collect();
    let setter_entries_leak: &'static mut [SetterEntry] = Box::leak(setter_entries.into_boxed_slice());

    let mut setter_jumps: Vec<(usize, Vec<u8>)> = Vec::with_capacity(PER_THREAD_SETTERS.len());
    for (i, s) in PER_THREAD_SETTERS.iter().enumerate() {
        let (plen, ref rels) = setter_prologues[i];
        let fn_addr = base + s.rva;
        // Re-read bytes AFTER Phase A so any relocated global-array disp32 inside the prologue is preserved!
        let cur_pro = unsafe { std::slice::from_raw_parts(fn_addr as *const u8, plen) };
        let tramp_addr = code_pool.emit(16, &vec![0x90u8; plen + 14])?;
        let mut tramp_bytes = relocate_bytes(cur_pro, fn_addr, tramp_addr, rels)?;
        tramp_bytes.extend_from_slice(&encode_jmp_abs(fn_addr + plen));
        unsafe {
            std::ptr::copy_nonoverlapping(tramp_bytes.as_ptr(), tramp_addr as *mut u8, tramp_bytes.len());
        }
        setter_entries_leak[i].orig_tramp = tramp_addr;

        let entry_ptr = &setter_entries_leak[i] as *const SetterEntry as usize;
        let stub_bytes = encode_r11_dispatch_stub(entry_ptr, setter_dispatch as *const () as usize);
        let stub_addr = code_pool.emit(16, &stub_bytes)?;

        let mut jmp = vec![0x90u8; plen];
        jmp[0] = 0xE9;
        jmp[1..5].copy_from_slice(&encode_rel32(fn_addr + 5, stub_addr)?);
        setter_jumps.push((fn_addr, jmp));
    }

    // =========================================================================
    // BUILD PHASE C/D/E/F STUBS & TRAMPOLINES IN NEAR CODE POOL
    // =========================================================================

    // 5 single-function entry detours (reading post-Phase-A prologues!)
    let single_wrappers: [(usize, &'static AtomicUsize, usize); 5] = [
        (PARTICLE_MGR_CTOR_RVA, &ORIG_PARTICLE_MGR_CTOR, wrap_particle_mgr_ctor as *const () as usize),
        (FN_SLOT_VIEWPORTS_MAKER_RVA, &ORIG_SLOT_VIEWPORTS_MAKER, wrap_slot_viewports_maker as *const () as usize),
        (FN_SLOT_VIEWPORTS_REFRESH_RVA, &ORIG_SLOT_VIEWPORTS_REFRESH, wrap_slot_viewports_refresh as *const () as usize),
        (FN_ARRAY_RESET_RVA, &ORIG_ARRAY_RESET, wrap_array_reset as *const () as usize),
        (FN_RUN_RENDER_PHASES_RVA, &ORIG_RUN_RENDER_PHASES, wrap_run_render_phases as *const () as usize),
    ];
    let mut single_jumps: Vec<(usize, Vec<u8>)> = Vec::with_capacity(5);
    for (idx, &(rva, orig_slot, wrapper_addr)) in single_wrappers.iter().enumerate() {
        let (plen, ref rels) = single_fn_prologues[idx];
        let fn_addr = base + rva;
        let cur_pro = unsafe { std::slice::from_raw_parts(fn_addr as *const u8, plen) };
        let tramp_addr = code_pool.emit(16, &vec![0x90u8; plen + 14])?;
        let mut tramp_bytes = relocate_bytes(cur_pro, fn_addr, tramp_addr, rels)?;
        tramp_bytes.extend_from_slice(&encode_jmp_abs(fn_addr + plen));
        unsafe {
            std::ptr::copy_nonoverlapping(tramp_bytes.as_ptr(), tramp_addr as *mut u8, tramp_bytes.len());
        }
        orig_slot.store(tramp_addr, Ordering::Release);

        let jmp_stub = code_pool.emit(16, &encode_jmp_abs(wrapper_addr))?;
        let mut jmp = vec![0x90u8; plen];
        jmp[0] = 0xE9;
        jmp[1..5].copy_from_slice(&encode_rel32(fn_addr + 5, jmp_stub)?);
        single_jumps.push((fn_addr, jmp));
    }

    // Phase D: Async queue call-redirect stub
    let async_q_stub = code_pool.emit(16, &encode_jmp_abs(wrap_async_queue_init as *const () as usize))?;

    // Phase E: 18 `SHADOW_DISPATCH_SITES` + `CALL_92_RVA` post-call stubs
    let mut shadow_call_patches: Vec<(usize, [u8; 5])> = Vec::with_capacity(SHADOW_DISPATCH_SITES.len() + 1);
    for s in &SHADOW_DISPATCH_SITES {
        let stub = code_pool.emit(
            16,
            &encode_r11_dispatch_stub(s.index, post_call_dispatch as *const () as usize),
        )?;
        let site_addr = base + s.call_rva;
        let mut call5 = [0xE8u8, 0, 0, 0, 0];
        call5[1..5].copy_from_slice(&encode_rel32(site_addr + 5, stub)?);
        shadow_call_patches.push((site_addr, call5));
    }
    let call92_stub = code_pool.emit(
        16,
        &encode_r11_dispatch_stub(POST_CALL_ID_CALL92, post_call_dispatch as *const () as usize),
    )?;
    let mut call92_patch = [0xE8u8, 0, 0, 0, 0];
    call92_patch[1..5].copy_from_slice(&encode_rel32(base + CALL_92_RVA + 5, call92_stub)?);
    shadow_call_patches.push((base + CALL_92_RVA, call92_patch));

    // Phase E: 6 `PATCH_SHADOW_SLOT_5` + 2 `PATCH_SHADOW_SLOT_80` call-to-near-jump patches
    let slot5_thunks: [usize; 6] = [
        thunk_slot5_0 as *const () as usize,
        thunk_slot5_1 as *const () as usize,
        thunk_slot5_2 as *const () as usize,
        thunk_slot5_3 as *const () as usize,
        thunk_slot5_4 as *const () as usize,
        thunk_slot5_5 as *const () as usize,
    ];
    let mut inline_call_patches: Vec<(usize, Vec<u8>)> = Vec::with_capacity(10);
    for (spec, &thunk_fn) in PATCH_SHADOW_SLOT_5.iter().zip(&slot5_thunks) {
        let stub = code_pool.emit(16, &encode_jmp_abs(thunk_fn))?;
        let site_addr = base + spec.rva;
        let mut buf = vec![0x90u8; spec.expect.len()];
        buf[0] = 0xE8;
        buf[1..5].copy_from_slice(&encode_rel32(site_addr + 5, stub)?);
        inline_call_patches.push((site_addr, buf));
    }
    let slot80_thunks: [usize; 2] = [
        thunk_slot80_0 as *const () as usize,
        thunk_slot80_1 as *const () as usize,
    ];
    for (spec, &thunk_fn) in PATCH_SHADOW_SLOT_80.iter().zip(&slot80_thunks) {
        let stub = code_pool.emit(16, &encode_jmp_abs(thunk_fn))?;
        let site_addr = base + spec.rva;
        let mut buf = vec![0x90u8; spec.expect.len()];
        buf[0] = 0xE8;
        buf[1..5].copy_from_slice(&encode_rel32(site_addr + 5, stub)?);
        inline_call_patches.push((site_addr, buf));
    }

    // Phase F: TLS writer & TLS reader thunks
    let tls_writer_thunk = code_pool.emit(16, &build_tls_writer_thunk())?;
    let mut tls_writer_call = vec![0x90u8; PATCH_SLOT_TLS_WRITER.expect.len()];
    tls_writer_call[0] = 0xE8;
    tls_writer_call[1..5]
        .copy_from_slice(&encode_rel32(base + PATCH_SLOT_TLS_WRITER.rva + 5, tls_writer_thunk)?);
    inline_call_patches.push((base + PATCH_SLOT_TLS_WRITER.rva, tls_writer_call));

    let tls_reader_thunk = code_pool.emit(16, &build_tls_reader_thunk())?;
    let mut tls_reader_call = vec![0x90u8; PATCH_SLOT_TLS_READER.expect.len()];
    tls_reader_call[0] = 0xE8;
    tls_reader_call[1..5]
        .copy_from_slice(&encode_rel32(base + PATCH_SLOT_TLS_READER.rva + 5, tls_reader_thunk)?);
    inline_call_patches.push((base + PATCH_SLOT_TLS_READER.rva, tls_reader_call));

    // Flip near code pool RW -> RX before patching any branch/call in `.text`!
    code_pool.make_executable()?;

    // =========================================================================
    // COMMIT PHASE B–F `.text` WRITES (All Journaled for Rollback on Error)
    // =========================================================================

    // Phase B: 100 setter jumps
    for (addr, jmp) in &setter_jumps {
        unsafe { journal.write_code(*addr, jmp)? };
    }

    // Phase C: Particle manager size + 9 field offsets
    let pm_size_bytes = (pm_layout.new_size as u32).to_le_bytes();
    for spec in &PARTICLE_MGR_SIZE_PATCHES {
        let mut patched = spec.expect.to_vec();
        let n = patched.len();
        patched[n - 4..n].copy_from_slice(&pm_size_bytes);
        unsafe { journal.write_code(base + spec.rva, &patched)? };
    }
    for &(site_rva, sub_idx) in &PARTICLE_MGR_FIELD_SITES {
        let off_bytes = (pm_layout.sub_offsets[sub_idx] as u32).to_le_bytes();
        unsafe { journal.write_code(base + site_rva, &off_bytes)? };
    }

    // Phase D: Async queue size + call redirect + 8 object size patches
    let aq_size_bytes = (async_q_size as u32).to_le_bytes();
    for spec in &PATCH_ASYNC_QUEUE_SIZE {
        let mut patched = spec.expect.to_vec();
        let n = patched.len();
        patched[n - 4..n].copy_from_slice(&aq_size_bytes);
        unsafe { journal.write_code(base + spec.rva, &patched)? };
    }
    let mut aq_call = [0xE8u8, 0, 0, 0, 0];
    aq_call[1..5].copy_from_slice(&encode_rel32(base + ASYNC_QUEUE_CALL_RVA + 5, async_q_stub)?);
    unsafe { journal.write_code(base + ASYNC_QUEUE_CALL_RVA, &aq_call)? };
    for p in &OBJECT_SIZE_PATCHES {
        let mut patched = p.expect.to_vec();
        let n = patched.len();
        patched[n - 4..n].copy_from_slice(&p.new_size.to_le_bytes());
        unsafe { journal.write_code(base + p.rva, &patched)? };
    }

    // Phase E: 5 single-function entry jumps + 18 shadow dispatch calls + CALL_92 + 8 slot5/80 + 2 TLS calls
    for (addr, jmp) in &single_jumps {
        unsafe { journal.write_code(*addr, jmp)? };
    }
    for (addr, call5) in &shadow_call_patches {
        unsafe { journal.write_code(*addr, call5)? };
    }
    for (addr, patch) in &inline_call_patches {
        unsafe { journal.write_code(*addr, patch)? };
    }

    // Phase F: 3 rank bounds, contexts slot mask, thread count (async compute `0x019f4f78` left UNTOUCHED!)
    let rank_bound = compute_rank_bound(threads);
    for spec in &PATCH_RANK_BOUNDS {
        let mut patched = spec.expect.to_vec();
        *patched.last_mut().unwrap() = rank_bound;
        unsafe { journal.write_code(base + spec.rva, &patched)? };
    }
    let mut mask_patched = PATCH_CONTEXTS_SLOT_MASK.expect.to_vec();
    *mask_patched.last_mut().unwrap() = compute_contexts_slot_mask(threads);
    unsafe { journal.write_code(base + PATCH_CONTEXTS_SLOT_MASK.rva, &mask_patched)? };

    let mut count_patched = PATCH_THREAD_COUNT.expect.to_vec();
    let cn = count_patched.len();
    count_patched[cn - 4..cn].copy_from_slice(&threads.to_le_bytes());
    unsafe { journal.write_code(base + PATCH_THREAD_COUNT.rva, &count_patched)? };

    journal.commit();

    Ok(InstallReport {
        threads,
        max_tls_slot: max_tls,
        arrays_relocated: GLOBAL_ARRAYS.len(),
        array_xrefs_patched: TOTAL_EXPECTED_ARRAY_XREFS,
        setters_hooked: PER_THREAD_SETTERS.len(),
        shadow_sites_hooked: SHADOW_DISPATCH_SITES.len(),
        particle_mgr_size: pm_layout.new_size,
        async_queue_size: async_q_size,
    })
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subrender_8t_tables::PATCH_ASYNC_COMPUTE_SWITCH;

    #[test]
    fn table_integrity_52_arrays_4224_xrefs_100_setters() {
        assert_eq!(GLOBAL_ARRAYS.len(), 52);
        let sum_xrefs: u32 = GLOBAL_ARRAYS.iter().map(|g| g.expected_xrefs).sum();
        assert_eq!(sum_xrefs, TOTAL_EXPECTED_ARRAY_XREFS);
        assert_eq!(sum_xrefs, 4224);

        for (i, g) in GLOBAL_ARRAYS.iter().enumerate() {
            assert_eq!(g.index, i, "GLOBAL_ARRAYS index mismatch at {i}");
            assert!(g.orig_size > 0 && g.elem_stride > 0);
            assert!(!g.sub_offsets.is_empty());
        }

        // Verify FillFf arrays are exactly [7], [46], [47]
        let fill_ff_indices: Vec<usize> = GLOBAL_ARRAYS
            .iter()
            .filter(|g| g.init_mode == ArrayInitMode::FillFf)
            .map(|g| g.index)
            .collect();
        assert_eq!(fill_ff_indices, vec![7, 46, 47]);

        // Verify GLOBAL_ARRAYS[40] sub_offsets and [9]/[10] extra metadata
        assert_eq!(GLOBAL_ARRAYS[40].rva, 0x08fcf880);
        assert_eq!(GLOBAL_ARRAYS[40].sub_offsets, &[0x0, 0x18, 0x30]);
        assert_eq!(GLOBAL_ARRAYS[9].fixed_disp32_checks.len(), 3);
        assert_eq!(GLOBAL_ARRAYS[10].extra_xref_rvas, &[0x05338d1a]);

        // Verify 100 setters, 13 with non-zero dirty_flags (`0x800`, `0x410`, `0x100`, `0x618`, `0x20`)
        assert_eq!(PER_THREAD_SETTERS.len(), 100);
        let dirty_count = PER_THREAD_SETTERS
            .iter()
            .filter(|s| s.dirty_flags != 0)
            .count();
        assert_eq!(dirty_count, 13);
        for (i, s) in PER_THREAD_SETTERS.iter().enumerate() {
            assert_eq!(s.index, i);
        }

        // Verify async compute switch is distinct from TLS slot writer
        assert_eq!(PATCH_ASYNC_COMPUTE_SWITCH.rva, 0x019f4f78);
        assert_eq!(PATCH_SLOT_TLS_WRITER.rva, 0x043c41db);
        assert_ne!(PATCH_ASYNC_COMPUTE_SWITCH.rva, PATCH_SLOT_TLS_WRITER.rva);

        // Verify all 18 shadow dispatch calls encode valid rel32 to target_rva
        assert_eq!(SHADOW_DISPATCH_SITES.len(), 18);
        for s in &SHADOW_DISPATCH_SITES {
            assert_eq!(s.expect_call[0], 0xE8);
            let rel = i32::from_le_bytes(s.expect_call[1..5].try_into().unwrap());
            let decoded = (s.call_rva as i64 + 5 + i64::from(rel)) as usize;
            assert_eq!(decoded, s.target_rva, "shadow site {} target mismatch", s.index);
        }
    }

    #[test]
    fn array_size_alignment_and_stride_formulas_for_n_6_7_8() {
        assert!(max_tls_for_threads(5).is_err());
        assert!(max_tls_for_threads(9).is_err());
        assert_eq!(max_tls_for_threads(6).unwrap(), 0x15);
        assert_eq!(max_tls_for_threads(7).unwrap(), 0x16);
        assert_eq!(max_tls_for_threads(8).unwrap(), 0x17);
        assert_eq!(active_extra_tls_slots(6), &[0x15]);
        assert_eq!(active_extra_tls_slots(7), &[0x15, 0x16]);
        assert_eq!(active_extra_tls_slots(8), &[0x15, 0x16, 0x17]);

        for n in 6..=8u32 {
            let max_tls = max_tls_for_threads(n).unwrap();
            // Base6PlusTls: GLOBAL_ARRAYS[0] orig=0x30 (6*8), stride=8 -> (max_tls + 2) * 8
            assert_eq!(
                compute_array_new_size(&GLOBAL_ARRAYS[0], max_tls),
                (max_tls as usize + 2) * 8
            );
            // GLOBAL_ARRAYS[3] orig=0x38 (7*8), stride=8 -> (max_tls + 3) * 8, so 8*max_tls+16 fits!
            let arr3_sz = compute_array_new_size(&GLOBAL_ARRAYS[3], max_tls);
            assert_eq!(arr3_sz, (max_tls as usize + 3) * 8);
            assert!(8 * (max_tls as usize) + 16 + 8 <= arr3_sz);

            // Base5PlusTls: GLOBAL_ARRAYS[2] orig=0x23f0 (5*0x730), stride=0x730 -> (max_tls + 1) * 0x730
            assert_eq!(
                compute_array_new_size(&GLOBAL_ARRAYS[2], max_tls),
                (max_tls as usize + 1) * 0x730
            );
            // Fixed16From5: GLOBAL_ARRAYS[13] orig=0x28 (5*8), stride=8 -> 16 * 8 = 0x80
            assert_eq!(compute_array_new_size(&GLOBAL_ARRAYS[13], max_tls), 16 * 8);
            // Fixed16From5Alt: GLOBAL_ARRAYS[51] orig=0x14 (5*4), stride=4 -> 16 * 4 = 0x40
            assert_eq!(compute_array_new_size(&GLOBAL_ARRAYS[51], max_tls), 16 * 4);

            // Arena offsets preserve 64-byte alignment congruence (orig_rva & 0x3F) and never overlap!
            let (offsets, total) = compute_global_arena_layout(max_tls);
            assert!(total > 0);
            for i in 0..52 {
                assert_eq!(offsets[i] & 0x3F, GLOBAL_ARRAYS[i].rva & 0x3F);
                let sz = compute_array_new_size(&GLOBAL_ARRAYS[i], max_tls);
                let end = offsets[i] + sz;
                assert!(end <= total);
                if i + 1 < 52 {
                    assert!(end <= offsets[i + 1], "overlap between array {i} and {}", i + 1);
                }
            }
        }
    }

    #[test]
    fn particle_mgr_layout_offsets_for_n_6_7_8() {
        // N=6 -> max_tls=0x15 (21), slots=22:
        // off0 = 0x2b7b0, sz0 = 88 (0x58), align8 = 0x58 -> off1 = 0x2b808
        // sz1 = 88 (0x58), align8 = 0x58 -> off2 = 0x2b860
        // sz2 = 22 (0x16), align8 = 0x18 -> 0x2b878 -> align16 = 0x2b880
        let l6 = compute_particle_mgr_layout(0x15);
        assert_eq!(l6.slots, 22);
        assert_eq!(l6.sub_offsets, [0x2b7b0, 0x2b808, 0x2b860]);
        assert_eq!(l6.sub_sizes, [88, 88, 22]);
        assert_eq!(l6.new_size, 0x2b880);

        // N=7 -> max_tls=0x16 (22), slots=23:
        // sz0 = 92 (0x5c) -> align8 = 0x60 -> off1 = 0x2b810
        // sz1 = 92 (0x5c) -> align8 = 0x60 -> off2 = 0x2b870
        // sz2 = 23 (0x17) -> align8 = 0x18 -> 0x2b888 -> align16 = 0x2b890
        let l7 = compute_particle_mgr_layout(0x16);
        assert_eq!(l7.slots, 23);
        assert_eq!(l7.sub_offsets, [0x2b7b0, 0x2b810, 0x2b870]);
        assert_eq!(l7.sub_sizes, [92, 92, 23]);
        assert_eq!(l7.new_size, 0x2b890);

        // N=8 -> max_tls=0x17 (23), slots=24:
        // sz0 = 96 (0x60) -> off1 = 0x2b810
        // sz1 = 96 (0x60) -> off2 = 0x2b870
        // sz2 = 24 (0x18) -> 0x2b888 -> align16 = 0x2b890
        let l8 = compute_particle_mgr_layout(0x17);
        assert_eq!(l8.slots, 24);
        assert_eq!(l8.sub_offsets, [0x2b7b0, 0x2b810, 0x2b870]);
        assert_eq!(l8.sub_sizes, [96, 96, 24]);
        assert_eq!(l8.new_size, 0x2b890);
        assert_eq!(l8.new_size % 16, 0);
    }

    #[test]
    fn async_queue_growth_and_slot_bounds_for_n_6_7_8() {
        // (0x830 + 8 * max_tls + 31) & !15
        assert_eq!(compute_async_queue_size(0x15), 0x8f0);
        assert_eq!(compute_async_queue_size(0x16), 0x8f0);
        assert_eq!(compute_async_queue_size(0x17), 0x900);
        for max_tls in [0x15u8, 0x16, 0x17] {
            let sz = compute_async_queue_size(max_tls);
            assert_eq!(sz % 16, 0);
            let growth = sz - ASYNC_QUEUE_SLOT_BASE_OFF;
            assert!(growth >= 0x38);
            let total_slots = growth >> 3;
            assert!(total_slots > max_tls as usize);
        }

        // Slot bitmask & rank bounds
        assert_eq!(compute_contexts_slot_mask(6), 0x3f);
        assert_eq!(compute_contexts_slot_mask(7), 0x7f);
        assert_eq!(compute_contexts_slot_mask(8), 0xff);

        assert_eq!(compute_rank_bound(6), 5);
        assert_eq!(compute_rank_bound(7), 6);
        assert_eq!(compute_rank_bound(8), 7);
    }

    #[test]
    fn tls_remap_thunks_exact_bytes_and_live_execution() {
        let writer = build_tls_writer_thunk();
        assert_eq!(
            writer,
            vec![
                0xC6, 0x80, 0x10, 0x11, 0x00, 0x00, 0x01, // mov byte [rax+0x1110], 1
                0x40, 0x80, 0xFE, 0x05, // cmp sil, 5
                0x72, 0x04, // jb +4
                0x40, 0x80, 0xC6, 0x10, // add sil, 0x10
                0x40, 0x88, 0xB0, 0x94, 0x12, 0x00, 0x00, // mov byte [rax+0x1294], sil
                0xC3, // ret
            ]
        );

        let reader = build_tls_reader_thunk();
        assert_eq!(
            reader,
            vec![
                0x44, 0x0F, 0xB6, 0x90, 0x94, 0x12, 0x00, 0x00, // movzx r10d, byte [rax+0x1294]
                0x41, 0x80, 0xFA, 0x15, // cmp r10b, 0x15
                0x72, 0x04, // jb +4
                0x41, 0x83, 0xEA, 0x10, // sub r10d, 0x10
                0xC3, // ret
            ]
        );

        // Execute both generated thunks live on a fake TLS block to prove exact register semantics!
        let page = unsafe {
            VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as *mut u8
        };
        assert!(!page.is_null());
        let w_addr = page as usize;
        let r_addr = w_addr + 64;
        unsafe {
            std::ptr::copy_nonoverlapping(writer.as_ptr(), w_addr as *mut u8, writer.len());
            std::ptr::copy_nonoverlapping(reader.as_ptr(), r_addr as *mut u8, reader.len());
            let mut old = 0u32;
            assert_ne!(VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), page.cast(), 4096);
        }

        let mut fake_tls = vec![0u8; 0x1300];
        for worker_idx in 0u8..8 {
            fake_tls[TLS_ACTIVE_FLAG_OFFSET] = 0;
            fake_tls[TLS_SLOT_BYTE_OFFSET] = 0xAA;
            let tls_ptr = fake_tls.as_mut_ptr() as usize;
            let expected_stored = if worker_idx >= 5 { worker_idx + 0x10 } else { worker_idx };
            let read_back: u32;
            unsafe {
                std::arch::asm!(
                    "call {w}",
                    w = in(reg) w_addr,
                    in("rax") tls_ptr,
                    inout("rsi") worker_idx as usize => _,
                    clobber_abi("C"),
                );
                assert_eq!(fake_tls[TLS_ACTIVE_FLAG_OFFSET], 1, "active flag must stay 1!");
                assert_eq!(fake_tls[TLS_SLOT_BYTE_OFFSET], expected_stored);

                let out_r10: usize;
                std::arch::asm!(
                    "call {r}",
                    r = in(reg) r_addr,
                    in("rax") tls_ptr,
                    out("r10") out_r10,
                    clobber_abi("C"),
                );
                read_back = out_r10 as u32;
            }
            assert_eq!(read_back, u32::from(worker_idx), "roundtrip remap failed for slot {worker_idx}");
        }

        unsafe {
            VirtualFree(page.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn overflow_maps_insert_lookup_and_reset() {
        let map5 = ShadowSlot5Map::new();
        let base_a = 0x1111_0000usize;
        let base_b = 0x2222_0000usize;

        // Distinct slots 5, 6, 7 x banks 0, 1 map to 6 distinct stable qwords per base
        let mut ptrs = Vec::new();
        for slot in 5..=7usize {
            for bank in 0..=1usize {
                let p = map5.lookup_or_insert(base_a, slot, bank);
                unsafe {
                    *p = ((slot as u64) << 8) | (bank as u64);
                }
                ptrs.push((slot, bank, p));
            }
        }
        // Trigger many inserts on other bases to force HashMap reallocation; pointers must stay valid!
        for k in 1..64usize {
            let p = map5.lookup_or_insert(base_b + k * 0x100, 5, 0);
            unsafe {
                *p = k as u64;
            }
        }
        for &(slot, bank, p) in &ptrs {
            let p2 = map5.lookup_or_insert(base_a, slot, bank);
            assert_eq!(p, p2);
            assert_eq!(unsafe { *p2 }, ((slot as u64) << 8) | (bank as u64));
        }

        // Reset zeroes all 6 qwords for base_a without touching base_b
        assert!(map5.reset_base(base_a));
        assert!(!map5.reset_base(0xDEAD_BEEF));
        for &(slot, bank, _) in &ptrs {
            let p = map5.lookup_or_insert(base_a, slot, bank);
            assert_eq!(unsafe { *p }, 0);
        }
        assert_eq!(unsafe { *map5.lookup_or_insert(base_b + 0x100, 5, 0) }, 1);

        // Slot >= 8 clamps safely to index 5 (same slot as (7, 1))
        assert_eq!(
            map5.lookup_or_insert(base_a, 99, 1),
            map5.lookup_or_insert(base_a, 7, 1)
        );

        // ShadowSlot80Map: key (base, off >> 4, idx), copies 32-byte template
        let map80 = ShadowSlot80Map::new();
        let template_rec: [u8; 32] = core::array::from_fn(|i| (i as u8) ^ 0x5A);
        let entry_table: [usize; 4] = [0, 0, template_rec.as_ptr() as usize, 0];
        let tbl_ptr_holder: usize = entry_table.as_ptr() as usize;
        let base_rdx = (&tbl_ptr_holder as *const usize) as usize;

        let p1 = unsafe { map80.lookup_or_insert(base_rdx, 0x50, 2, true) };
        let p2 = unsafe { map80.lookup_or_insert(base_rdx, 0x54, 2, false) }; // same `off >> 4 == 5`!
        let p3 = unsafe { map80.lookup_or_insert(base_rdx, 0x60, 2, true) }; // different `off >> 4 == 6`
        assert_eq!(p1, p2);
        assert_ne!(p1, p3);
        assert_eq!(unsafe { std::slice::from_raw_parts(p1, 32) }, &template_rec);
        assert_eq!(unsafe { std::slice::from_raw_parts(p3, 32) }, &template_rec);
    }

    #[test]
    fn x64_decoder_handles_rip_rel_with_imm_vex_and_relocation() {
        // `mov byte ptr [rip+0x0516ce91], 0x1f` (7 bytes, disp32 at +2, imm8 at +6)
        let d = decode_x64_insn(PATCH_CONTEXTS_SLOT_MASK.expect, 0).unwrap();
        assert_eq!(d.len, 7);
        assert_eq!(d.disp, Some(DispKind::RipMem(2)));

        // `mov dword ptr [rip+0x05879d7a], 5` (10 bytes, disp32 at +2, imm32 at +6)
        let d2 = decode_x64_insn(PATCH_THREAD_COUNT.expect, 0).unwrap();
        assert_eq!(d2.len, 10);
        assert_eq!(d2.disp, Some(DispKind::RipMem(2)));

        // VEX2 `vmovaps xmm0, [rip+0x123456]` (`c5 f8 28 05 56 34 12 00`)
        let vex = [0xC5, 0xF8, 0x28, 0x05, 0x56, 0x34, 0x12, 0x00];
        let dv = decode_x64_insn(&vex, 0).unwrap();
        assert_eq!(dv.len, 8);
        assert_eq!(dv.disp, Some(DispKind::RipMem(4)));

        // VEX3 0F3A imm8 `vpermq ymm0, [rip+0x10], 0x1b` (`c4 e3 fd 00 05 10 00 00 00 1b`)
        let vex3 = [0xC4, 0xE3, 0xFD, 0x00, 0x05, 0x10, 0x00, 0x00, 0x00, 0x1B];
        let dv3 = decode_x64_insn(&vex3, 0).unwrap();
        assert_eq!(dv3.len, 10);
        assert_eq!(dv3.disp, Some(DispKind::RipMem(5)));

        // Prologue measurement + relocation shifts disp32 accurately
        let (plen, rels) = measure_detour_prologue(PATCH_CONTEXTS_SLOT_MASK.expect, 5).unwrap();
        assert_eq!(plen, 7);
        assert_eq!(rels, vec![2]);
        let relocated = relocate_bytes(PATCH_CONTEXTS_SLOT_MASK.expect, 0x1_4247_0ce4, 0x1_4247_1ce4, &rels).unwrap();
        let new_disp = i32::from_le_bytes(relocated[2..6].try_into().unwrap());
        assert_eq!(new_disp, 0x0516_ce91 - 0x1000);
        assert_eq!(relocated[6], 0x1F);
    }

    #[test]
    fn patch_rollback_restores_original_bytes_on_abort() {
        let page = unsafe {
            VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as *mut u8
        };
        assert!(!page.is_null());
        let orig = [0x48u8, 0x89, 0x5C, 0x24, 0x08, 0x57, 0x48, 0x83, 0xEC, 0x20];
        unsafe {
            std::ptr::copy_nonoverlapping(orig.as_ptr(), page, orig.len());
            let mut old = 0u32;
            assert_ne!(VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old), 0);
        }

        // Write without committing -> Drop must restore exact original bytes.
        {
            let mut journal = PatchRollback::new();
            unsafe {
                journal.write_code(page as usize, &[0xCC; 10]).unwrap();
                assert_eq!(std::slice::from_raw_parts(page, 10), &[0xCC; 10]);
            }
        }
        assert_eq!(unsafe { std::slice::from_raw_parts(page, 10) }, &orig);

        unsafe {
            VirtualFree(page.cast(), 0, MEM_RELEASE);
        }
    }
}
