//! Static data of the title's moved out of its image, with room behind it.
//!
//! A table the title's code indexes has the size its build gave it, and its
//! neighbours in `.data` begin where it ends. To give it more elements it
//! is moved: a block of ours near the image takes its bytes, zeroes follow
//! them, and every instruction that addresses the table is aimed at the
//! block. The elements the title knows keep their places relative to each
//! other, so code that names one of them by its own address (an unrolled
//! loop over all of them) is as right as it was.
//!
//! What addresses a table is found in the code itself, not listed by the
//! caller: x86-64 code reaches static data through a RIP-relative operand,
//! so every 32-bit field of the code that, read as such a displacement,
//! lands in a moved range is a candidate, and the instruction around it
//! (decoded from the start of its function, which the image's function
//! table gives) says whether it is one. The caller says how many
//! references each range has in the build it was written for; with another
//! count nothing is moved. The same holds if anything else could reach a
//! range: an absolute pointer the image's relocations name, or an operand
//! that carries the range's offset from the image base as a displacement.
//!
//! Ported from `larp-loader/src/relocate.rs` using a zero-dependency Zen 2
//! x86-64 instruction decoder (no `iced-x86` crate required).

use std::ops::Range;

#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::GetCurrentProcess;

// ---------------------------------------------------------------------------
// Zero-Dependency Zen 2 x86-64 Instruction Decoder (shared with `replay.rs`)
// ---------------------------------------------------------------------------

/// Relative displacement of a near/short branch instruction, relative to the
/// start of the instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BranchDisp {
    Rel8(usize),
    Rel32(usize),
}

/// Control-flow classification matching `iced_x86::FlowControl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flow {
    Next,
    CallDirect(usize),
    ConditionalBranch(BranchDisp),
    UnconditionalBranch(BranchDisp),
    Return { is_ret: bool },
    OtherControl,
}

/// 32-bit memory displacement inside an instruction, relative to its start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemDisp {
    /// `[rip + disp32]` (Mod=00, RM=101).
    RipRel(usize),
    /// Non-RIP 32-bit memory displacement (`[base + disp32]`, `[base + idx*s + disp32]`,
    /// or `[idx*s + disp32]` / `[disp32]`). `has_base_or_index` is `false` only for
    /// SIB `[disp32]` with no base and no index (`mod=00, rm=4, sib_base=5, sib_index=4, X=0`).
    Disp32 { disp_off: usize, has_base_or_index: bool },
}

/// Decoded x86-64 instruction summary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DecodedInsn {
    pub len: usize,
    pub mem_disp: Option<MemDisp>,
    pub flow: Flow,
}

impl DecodedInsn {
    /// Computes the target address of a `ConditionalBranch` or `UnconditionalBranch`
    /// given the instruction's runtime/RVA start address `ip` and bytes `bytes` (starting at the instruction).
    pub(crate) fn branch_target(&self, ip: usize, bytes: &[u8]) -> Option<usize> {
        let disp = match self.flow {
            Flow::ConditionalBranch(d) | Flow::UnconditionalBranch(d) => d,
            _ => return None,
        };
        let next = ip.wrapping_add(self.len);
        match disp {
            BranchDisp::Rel8(off) => {
                let rel = *bytes.get(off)? as i8 as isize;
                Some(next.wrapping_add_signed(rel))
            }
            BranchDisp::Rel32(off) => {
                let raw: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
                let rel = i32::from_le_bytes(raw) as isize;
                Some(next.wrapping_add_signed(rel))
            }
        }
    }
}

fn decode_modrm(code: &[u8], pos: usize, rex_x: bool) -> Option<(usize, Option<MemDisp>)> {
    let modrm = *code.get(pos)?;
    let md = modrm >> 6;
    let rm = modrm & 0x07;
    if md == 0b11 {
        return Some((1, None));
    }
    let mut len = 1usize;
    let mut mem_disp = None;

    if rm == 0b100 {
        let sib = *code.get(pos + len)?;
        len += 1;
        let sib_base = sib & 0x07;
        let sib_index = (sib >> 3) & 0x07;
        if md == 0b00 && sib_base == 0b101 {
            let has_index = sib_index != 0b100 || rex_x;
            mem_disp = Some(MemDisp::Disp32 {
                disp_off: pos + len,
                has_base_or_index: has_index,
            });
            len += 4;
        }
    }
    match md {
        0b00 if rm == 0b101 => {
            mem_disp = Some(MemDisp::RipRel(pos + len));
            len += 4;
        }
        0b01 => len += 1,
        0b10 => {
            mem_disp = Some(MemDisp::Disp32 {
                disp_off: pos + len,
                has_base_or_index: true,
            });
            len += 4;
        }
        _ => {}
    }
    (pos + len <= code.len()).then_some((len, mem_disp))
}

#[inline]
fn adjust_mem_disp(d: MemDisp, start: usize) -> MemDisp {
    match d {
        MemDisp::RipRel(off) => MemDisp::RipRel(off - start),
        MemDisp::Disp32 { disp_off, has_base_or_index } => {
            MemDisp::Disp32 { disp_off: disp_off - start, has_base_or_index }
        }
    }
}

/// Decodes one 64-bit x86-64 instruction starting at `code[0]`.
///
/// Covers legacy prefixes, REX, 2/3-byte VEX (AVX/AVX2/FMA3/BMI1/BMI2), EVEX,
/// XOP, 1-byte `00..FF`, 2-byte `0F 00..FF`, 3-byte `0F 38 xx` & `0F 3A xx`,
/// x87 `D8..DF`, and AMD Zen 2 / SSE4a instructions.
pub(crate) fn decode_insn(code: &[u8]) -> Option<DecodedInsn> {
    if code.is_empty() {
        return None;
    }
    let max_end = code.len().min(15);
    let mut i = 0usize;
    let mut has_66 = false;
    let mut has_67 = false;
    let mut has_f0 = false;
    let mut has_f2 = false;
    let mut has_f3 = false;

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
            0xF0 => {
                has_f0 = true;
                i += 1;
            }
            0xF2 => {
                has_f2 = true;
                i += 1;
            }
            0xF3 => {
                has_f3 = true;
                i += 1;
            }
            0x2E | 0x36 | 0x3E | 0x26 | 0x64 | 0x65 => i += 1,
            _ => break,
        }
    }
    if i >= max_end {
        return None;
    }

    // 2-byte VEX (`0xC5`) and 3-byte VEX (`0xC4`).
    // Legacy SIMD/LOCK prefixes (66/F2/F3/F0) before VEX are #UD in x86-64.
    if code[i] == 0xC5 || code[i] == 0xC4 {
        if has_66 || has_f2 || has_f3 || has_f0 {
            return None;
        }
        let (map, rex_x) = if code[i] == 0xC5 {
            if i + 2 >= max_end {
                return None;
            }
            i += 2;
            (1u8, false)
        } else {
            if i + 3 >= max_end {
                return None;
            }
            let b1 = code[i + 1];
            let m = b1 & 0x1F;
            let x = (b1 & 0x40) == 0;
            i += 3;
            (m, x)
        };
        let op = code[i];
        i += 1;
        // `vzeroupper` / `vzeroall` (VEX.0F 77): no ModRM, no imm.
        if map == 1 && op == 0x77 {
            return Some(DecodedInsn { len: i, mem_disp: None, flow: Flow::Next });
        }
        let (m_len, mem_disp) = decode_modrm(code, i, rex_x)?;
        i += m_len;
        let imm = match map {
            1 => match op {
                0x70..=0x73 | 0xC2 | 0xC4 | 0xC5 | 0xC6 => 1,
                _ => 0,
            },
            2 => 0,
            3 => 1,
            _ => return None,
        };
        i += imm;
        if i > max_end {
            return None;
        }
        return Some(DecodedInsn {
            len: i,
            mem_disp: mem_disp.map(|d| adjust_mem_disp(d, 0)),
            flow: Flow::Next,
        });
    }

    // EVEX (`0x62`).
    if code[i] == 0x62 {
        if has_66 || has_f2 || has_f3 || has_f0 || i + 4 >= max_end {
            return None;
        }
        let b1 = code[i + 1];
        let map = b1 & 0x07;
        let rex_x = (b1 & 0x40) == 0;
        if map == 0 || map > 3 {
            return None;
        }
        i += 4;
        let op = code[i];
        i += 1;
        let (m_len, mem_disp) = decode_modrm(code, i, rex_x)?;
        i += m_len;
        let imm = match map {
            1 => match op {
                0x70..=0x73 | 0xC2 | 0xC4 | 0xC5 | 0xC6 => 1,
                _ => 0,
            },
            2 => 0,
            3 => 1,
            _ => return None,
        };
        i += imm;
        if i > max_end {
            return None;
        }
        return Some(DecodedInsn {
            len: i,
            mem_disp: mem_disp.map(|d| adjust_mem_disp(d, 0)),
            flow: Flow::Next,
        });
    }

    // REX prefix (`0x40..=0x4F`).
    let mut rex_w = false;
    let mut rex_x = false;
    while i < max_end && (0x40..=0x4F).contains(&code[i]) {
        rex_w = (code[i] & 0x08) != 0;
        rex_x = (code[i] & 0x02) != 0;
        i += 1;
    }
    if i >= max_end {
        return None;
    }

    let op = code[i];
    i += 1;
    let iz = if has_66 && !rex_w { 2usize } else { 4usize };
    let mut mem_disp = None;
    let mut flow = Flow::Next;

    match op {
        // 0-byte operands
        0x50..=0x5F
        | 0x6C..=0x6F
        | 0x90..=0x99
        | 0x9B..=0x9F
        | 0xA4..=0xA7
        | 0xAA..=0xAF
        | 0xC9
        | 0xD7
        | 0xEC..=0xEF
        | 0xF4
        | 0xF5
        | 0xF8..=0xFD => {}

        // Returns
        0xC3 | 0xCB => {
            flow = Flow::Return { is_ret: true };
        }
        0xC2 | 0xCA => {
            i += 2;
            flow = Flow::Return { is_ret: true };
        }
        0xCF => {
            flow = Flow::Return { is_ret: false };
        }

        // Interrupts / traps
        0xCC | 0xF1 => {
            flow = Flow::OtherControl;
        }
        0xCD => {
            i += 1;
            flow = Flow::OtherControl;
        }

        // `enter imm16, imm8`
        0xC8 => {
            i += 3;
        }

        // imm8 (no ModRM)
        0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C | 0x6A | 0xA8 | 0xB0..=0xB7
        | 0xE4..=0xE7 => {
            i += 1;
        }

        // Short relative conditional branches (`rel8`)
        0x70..=0x7F | 0xE0..=0xE3 => {
            flow = Flow::ConditionalBranch(BranchDisp::Rel8(i));
            i += 1;
        }
        // Short relative unconditional jump (`rel8`)
        0xEB => {
            flow = Flow::UnconditionalBranch(BranchDisp::Rel8(i));
            i += 1;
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
        0xE8 => {
            flow = Flow::CallDirect(i);
            i += 4;
        }
        0xE9 => {
            flow = Flow::UnconditionalBranch(BranchDisp::Rel32(i));
            i += 4;
        }

        // ModRM + 0 imm (including x87 `0xD8..=0xDF`, shift by 1/cl `0xD0..=0xD3`)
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
        | 0xD8..=0xDF => {
            let (m_len, d) = decode_modrm(code, i, rex_x)?;
            mem_disp = d;
            i += m_len;
        }

        // Grp4 `0xFE` (`/0` inc, `/1` dec)
        0xFE => {
            let reg = (*code.get(i)? >> 3) & 7;
            if reg > 1 {
                return None;
            }
            let (m_len, d) = decode_modrm(code, i, rex_x)?;
            mem_disp = d;
            i += m_len;
        }

        // Grp5 `0xFF` (`/0` inc, `/1` dec, `/2,/3` indirect call, `/4,/5` indirect jmp, `/6` push)
        0xFF => {
            let reg = (*code.get(i)? >> 3) & 7;
            match reg {
                0 | 1 | 6 => {}
                2..=5 => flow = Flow::OtherControl,
                _ => return None,
            }
            let (m_len, d) = decode_modrm(code, i, rex_x)?;
            mem_disp = d;
            i += m_len;
        }

        // `0x8F`: `/0` = `pop r/m64`, else AMD XOP
        0x8F => {
            let b1 = *code.get(i)?;
            let reg = (b1 >> 3) & 7;
            let map = b1 & 0x1F;
            if reg == 0 {
                let (m_len, d) = decode_modrm(code, i, rex_x)?;
                mem_disp = d;
                i += m_len;
            } else if (8..=10).contains(&map) {
                if i + 3 > max_end {
                    return None;
                }
                let xop_x = (b1 & 0x40) == 0;
                i += 3; // 2 XOP payload bytes + opcode
                let (m_len, d) = decode_modrm(code, i, xop_x)?;
                mem_disp = d;
                i += m_len + match map {
                    8 => 1,
                    10 => 4,
                    _ => 0,
                };
            } else {
                return None;
            }
        }

        // ModRM + imm8 (`0x82` is invalid in 64-bit mode)
        0x6B | 0x80 | 0x83 | 0xC0 | 0xC1 | 0xC6 => {
            let (m_len, d) = decode_modrm(code, i, rex_x)?;
            mem_disp = d;
            i += m_len + 1;
        }

        // ModRM + iz
        0x69 | 0x81 | 0xC7 => {
            let (m_len, d) = decode_modrm(code, i, rex_x)?;
            mem_disp = d;
            i += m_len + iz;
        }

        // Unary Grp3 `0xF6` (imm8 if `/0` or `/1`)
        0xF6 => {
            let reg = (*code.get(i)? >> 3) & 7;
            let (m_len, d) = decode_modrm(code, i, rex_x)?;
            mem_disp = d;
            i += m_len + usize::from(reg <= 1);
        }

        // Unary Grp3 `0xF7` (iz if `/0` or `/1`)
        0xF7 => {
            let reg = (*code.get(i)? >> 3) & 7;
            let (m_len, d) = decode_modrm(code, i, rex_x)?;
            mem_disp = d;
            i += m_len + if reg <= 1 { iz } else { 0 };
        }

        // 2-byte escape `0x0F`
        0x0F => {
            let op2 = *code.get(i)?;
            i += 1;
            match op2 {
                // 3-byte `0F 38 xx`: ModRM + 0 imm
                0x38 => {
                    if i >= max_end {
                        return None;
                    }
                    i += 1;
                    let (m_len, d) = decode_modrm(code, i, rex_x)?;
                    mem_disp = d;
                    i += m_len;
                }
                // 3-byte `0F 3A xx`: ModRM + imm8
                0x3A => {
                    if i >= max_end {
                        return None;
                    }
                    i += 1;
                    let (m_len, d) = decode_modrm(code, i, rex_x)?;
                    mem_disp = d;
                    i += m_len + 1;
                }
                // 0-byte operands
                0x05 => {
                    flow = Flow::OtherControl; // syscall
                }
                0x07 => {
                    flow = Flow::Return { is_ret: false }; // sysret
                }
                0x0B => {
                    flow = Flow::OtherControl; // ud2
                }
                0x06
                | 0x08
                | 0x09
                | 0x30..=0x35
                | 0x37
                | 0x77
                | 0xA0..=0xA2
                | 0xA8..=0xAA
                | 0xC8..=0xCF => {}
                // `Jcc rel32`
                0x80..=0x8F => {
                    flow = Flow::ConditionalBranch(BranchDisp::Rel32(i));
                    i += 4;
                }
                // ModRM + imm8
                0x0F | 0x70..=0x73 | 0xA4 | 0xAC | 0xBA | 0xC2 | 0xC4..=0xC6 => {
                    let (m_len, d) = decode_modrm(code, i, rex_x)?;
                    mem_disp = d;
                    i += m_len + 1;
                }
                // AMD SSE4a `66/F2 0F 78` (`extrq`/`insertq` imm8, imm8) vs `0F 78` (`vmread`)
                0x78 => {
                    let modrm = *code.get(i)?;
                    let (m_len, d) = decode_modrm(code, i, rex_x)?;
                    mem_disp = d;
                    i += m_len + if (has_66 || has_f2) && (modrm >> 6) == 3 { 2 } else { 0 };
                }
                // `ud1` / `ud0`
                0xB9 | 0xFF => {
                    let (m_len, d) = decode_modrm(code, i, rex_x)?;
                    mem_disp = d;
                    i += m_len;
                    flow = Flow::OtherControl;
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
                | 0xAD..=0xB8
                | 0xBB..=0xC1
                | 0xC3
                | 0xC7
                | 0xD0..=0xFE => {
                    let (m_len, d) = decode_modrm(code, i, rex_x)?;
                    mem_disp = d;
                    i += m_len;
                }
                _ => return None,
            }
        }

        _ => return None,
    }

    if i > max_end {
        return None;
    }
    Some(DecodedInsn {
        len: i,
        mem_disp: mem_disp.map(|d| adjust_mem_disp(d, 0)),
        flow,
    })
}

// ---------------------------------------------------------------------------
// Data Relocation (`search`, `move_data`, `function_ends`)
// ---------------------------------------------------------------------------

/// A range of the image's data to move.
#[derive(Debug, Clone, Copy)]
pub struct Moved {
    /// Where it is in the image, and its length there.
    pub rva: u32,
    pub len: u32,
    /// The bytes it gets in the block of ours, `len` or more: the rest is
    /// zeroes behind it.
    pub room: u32,
    /// How many instructions of the build address it.
    pub sites: u32,
    /// Instructions that reach it from an address outside it: the offset in
    /// the image of each one's RIP-relative operand's instruction. Each
    /// must use the address it forms for this range and nothing else.
    pub extra: &'static [u32],
    /// Displacements that reach it from a register holding an address
    /// outside it (`[object + index * n + disp]`, the object staying where
    /// it is): the offset in the image of each 32-bit field, and its value.
    pub fields: &'static [(u32, i32)],
}

#[derive(Debug, thiserror::Error)]
pub enum MoveError {
    #[error("the image's headers cannot be read")]
    Headers,
    #[error("range {0} (title+{1:#x}) has {2} references in this image, not {3}")]
    Sites(usize, u32, u32, u32),
    #[error("an absolute pointer at title+{0:#x} points into range {1}")]
    Pointer(u32, usize),
    #[error("the operand at title+{0:#x} may address range {1} from the image base")]
    ImageRelative(u32, usize),
    #[error("the instruction at title+{0:#x} named for range {1} has no RIP-relative operand")]
    Extra(u32, usize),
    #[error("no room near the image for {0:#x} bytes")]
    NoRoom(usize),
    #[error("the block of ours is out of reach of the reference at title+{0:#x}")]
    Reach(u32),
    #[error("the code at title+{0:#x} cannot be made writable")]
    Protect(u32),
}

/// What the image's headers say that the search needs.
struct Layout {
    /// Executable sections, as offsets in the image.
    code: Vec<Range<u32>>,
    /// The function table: (begin, end), sorted.
    functions: Vec<(u32, u32)>,
    /// Offsets in the image of its absolute 64-bit pointers.
    pointers: Vec<u32>,
}

/// # Safety
/// `base` is a mapped PE32+ image.
unsafe fn layout(base: usize) -> Option<Layout> {
    // SAFETY: the headers of a mapped image, each read inside its first
    // page or where the headers say a directory lies.
    unsafe {
        let u16_at = |at: usize| ((base + at) as *const u16).read_unaligned();
        let u32_at = |at: usize| ((base + at) as *const u32).read_unaligned();
        if u16_at(0) != 0x5A4D {
            return None;
        }
        let pe = u32_at(0x3C) as usize;
        if u32_at(pe) != 0x4550 || u16_at(pe + 24) != 0x20B {
            return None;
        }
        let sections = u16_at(pe + 6) as usize;
        let optional = pe + 24;
        let first = optional + u16_at(pe + 20) as usize;
        let directory = |i: usize| (u32_at(optional + 112 + 8 * i), u32_at(optional + 112 + 8 * i + 4));
        let mut code = Vec::new();
        for s in 0..sections {
            let at = first + 40 * s;
            if u32_at(at + 36) & 0x2000_0000 != 0 {
                code.push(u32_at(at + 12)..u32_at(at + 12) + u32_at(at + 8));
            }
        }
        let (table, size) = directory(3);
        let mut functions: Vec<(u32, u32)> = (0..size as usize / 12)
            .map(|i| (u32_at(table as usize + 12 * i), u32_at(table as usize + 12 * i + 4)))
            .filter(|&(b, e)| b < e)
            .collect();
        functions.sort_unstable();
        let (relocations, size) = directory(5);
        let mut pointers = Vec::new();
        let mut at = relocations as usize;
        let end = at + size as usize;
        while at + 8 <= end {
            let (page, block) = (u32_at(at), u32_at(at + 4) as usize);
            if block < 8 {
                break;
            }
            for e in (at + 8..at + block).step_by(2) {
                let entry = u16_at(e);
                // IMAGE_REL_BASED_DIR64
                if entry >> 12 == 10 {
                    pointers.push(page + (entry & 0xFFF) as u32);
                }
            }
            at += block;
        }
        Some(Layout { code, functions, pointers })
    }
}

/// The range of `ranges` (sorted by offset) that holds `rva`.
fn holder(ranges: &[(u32, u32, usize)], rva: u32) -> Option<usize> {
    let i = ranges.partition_point(|&(begin, ..)| begin <= rva);
    let (begin, len, index) = *ranges.get(i.checked_sub(1)?)?;
    (rva - begin < len).then_some(index)
}

/// A reference found in the code: the displacement field (its offset in
/// the image), and the range it lands in.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub field: u32,
    pub range: usize,
}

/// Decodes `[begin, end)` of the image and calls `each` with every
/// instruction (`(rva, insn, insn_bytes)`). Padding between functions is
/// skipped, and after bytes that are no instruction the decoding goes on
/// one byte further (code outside the function table lies between its
/// functions with nothing to say where it starts).
///
/// # Safety
/// The range is mapped code of the image at `base`.
unsafe fn decode(base: usize, begin: u32, end: u32, mut each: impl FnMut(u32, DecodedInsn, &[u8])) {
    // SAFETY: by contract.
    let bytes = unsafe {
        std::slice::from_raw_parts((base + begin as usize) as *const u8, (end - begin) as usize)
    };
    let mut at = 0usize;
    while at < bytes.len() {
        if bytes[at] == 0xCC {
            at += 1;
            continue;
        }
        let mut pos = at;
        while pos < bytes.len() {
            let Some(ins) = decode_insn(&bytes[pos..]) else {
                break;
            };
            let ins_bytes = &bytes[pos..pos + ins.len];
            each(begin + pos as u32, ins, ins_bytes);
            pos += ins.len;
        }
        at = if pos > at { pos } else { at + 1 };
    }
}

/// Every reference of the image's code to the ranges of `moved`, checked
/// against the counts `moved` gives, with the lowest and highest offset the
/// ranges span and the image's executable sections.
///
/// # Safety
/// `base` is a PE32+ image laid out as mapped.
pub unsafe fn search(
    base: usize,
    moved: &[Moved],
) -> Result<(Vec<Site>, u32, u32, Vec<Range<u32>>), MoveError> {
    // SAFETY: a mapped image, by contract.
    let layout = unsafe { layout(base) }.ok_or(MoveError::Headers)?;
    let mut ranges: Vec<(u32, u32, usize)> =
        moved.iter().enumerate().map(|(i, m)| (m.rva, m.len, i)).collect();
    ranges.sort_unstable();
    let (lowest, highest) = match (ranges.first(), ranges.last()) {
        (Some(first), Some(last)) => (first.0, last.0 + last.1),
        _ => return Ok((Vec::new(), 0, 0, layout.code)),
    };

    for &at in &layout.pointers {
        // SAFETY: a relocated pointer of the image.
        let to = unsafe { ((base + at as usize) as *const u64).read_unaligned() };
        if let Some(range) =
            to.checked_sub(base as u64).and_then(|rva| holder(&ranges, u32::try_from(rva).ok()?))
        {
            return Err(MoveError::Pointer(at, range));
        }
    }

    // Candidates: fields that as a RIP-relative displacement (with the
    // 0, 1, 2 or 4 bytes of an immediate behind them) or as an offset from
    // the image base land in a range.
    let mut candidates: Vec<u32> = Vec::new();
    for section in &layout.code {
        // SAFETY: a section of the mapped image.
        let code = unsafe {
            std::slice::from_raw_parts((base + section.start as usize) as *const u8, section.len())
        };
        for (i, w) in code.windows(4).enumerate() {
            let value = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
            let next = section.start.wrapping_add(i as u32 + 4).wrapping_add(value);
            // One compare for the common case: nowhere near.
            if next.wrapping_sub(lowest.wrapping_sub(4)) >= highest - lowest + 4
                && value.wrapping_sub(lowest) >= highest - lowest
            {
                continue;
            }
            if [0u32, 1, 2, 4]
                .iter()
                .any(|&tail| holder(&ranges, next.wrapping_add(tail)).is_some())
                || holder(&ranges, value).is_some()
            {
                candidates.push(section.start + i as u32);
            }
        }
    }

    // The instructions around them, function by function.
    let mut sites: Vec<Site> = Vec::new();
    let mut counts = vec![0u32; moved.len()];
    let mut done_until = 0u32;
    let mut c = 0;
    while c < candidates.len() {
        let at = candidates[c];
        if at < done_until {
            c += 1;
            continue;
        }
        let Some(section) = layout.code.iter().find(|s| s.contains(&at)) else {
            c += 1;
            continue;
        };
        let i = layout.functions.partition_point(|&(begin, _)| begin <= at);
        let (begin, end) = match i.checked_sub(1).map(|i| layout.functions[i]) {
            Some((begin, end)) if at < end => (begin, end),
            before => (
                before.map_or(section.start, |(_, end)| end.max(section.start)),
                layout.functions.get(i).map_or(section.end, |&(begin, _)| begin.min(section.end)),
            ),
        };
        let mut image_relative = None;
        // SAFETY: code of the mapped image.
        unsafe {
            decode(base, begin, end, |rva, ins, ins_bytes| {
                match ins.mem_disp {
                    Some(MemDisp::RipRel(disp_off)) => {
                        let raw: [u8; 4] = ins_bytes[disp_off..disp_off + 4].try_into().unwrap();
                        let disp = i32::from_le_bytes(raw);
                        let to = (rva as u64 + ins.len as u64).wrapping_add_signed(disp as i64);
                        if let Some(range) =
                            u32::try_from(to).ok().and_then(|to| holder(&ranges, to))
                        {
                            sites.push(Site { field: rva + disp_off as u32, range });
                            counts[range] += 1;
                        }
                    }
                    Some(MemDisp::Disp32 { disp_off, has_base_or_index: true }) => {
                        let raw: [u8; 4] = ins_bytes[disp_off..disp_off + 4].try_into().unwrap();
                        let displacement = u32::from_le_bytes(raw);
                        if let Some(range) = holder(&ranges, displacement) {
                            image_relative.get_or_insert((rva, range));
                        }
                    }
                    _ => {}
                }
            });
        }
        if let Some((rva, range)) = image_relative {
            return Err(MoveError::ImageRelative(rva, range));
        }
        done_until = end;
        c += 1;
    }

    for (i, m) in moved.iter().enumerate() {
        if counts[i] != m.sites {
            return Err(MoveError::Sites(i, m.rva, counts[i], m.sites));
        }
    }

    // The instructions that reach a range from outside it, as the caller
    // names them.
    let mut outside: Vec<Site> = Vec::new();
    for (range, m) in moved.iter().enumerate() {
        for &at in m.extra {
            // SAFETY: an instruction of the mapped image, by the table.
            let bytes = unsafe { std::slice::from_raw_parts((base + at as usize) as *const u8, 15) };
            let field = decode_insn(bytes).and_then(|ins| match ins.mem_disp {
                Some(MemDisp::RipRel(disp_off)) => Some(at + disp_off as u32),
                _ => None,
            });
            outside.push(Site { field: field.ok_or(MoveError::Extra(at, range))?, range });
        }
        for &(field, value) in m.fields {
            // SAFETY: four bytes of the mapped image, by the table.
            if unsafe { ((base + field as usize) as *const i32).read_unaligned() } != value {
                return Err(MoveError::Extra(field, range));
            }
            outside.push(Site { field, range });
        }
    }
    sites.append(&mut outside);
    Ok((sites, lowest, highest, layout.code))
}

/// Moves each range of `moved` to memory of ours near the image and aims
/// the code that addresses it there. Returns where each range now is. On an
/// error nothing was changed, but for `Protect`: a code section that cannot
/// be made writable after others were, which leaves those aimed.
///
/// # Safety
/// `base` is the title's image, mapped, of the build `moved` was written
/// for; no title code runs yet, and none has run that could have kept an
/// address inside a range.
#[cfg(windows)]
pub unsafe fn move_data(base: usize, moved: &[Moved]) -> Result<Vec<usize>, MoveError> {
    // SAFETY: by contract.
    let (sites, lowest, highest, code) = unsafe { search(base, moved) }?;
    if moved.is_empty() {
        return Ok(Vec::new());
    }

    // The block: each range's bytes, zeroes behind them.
    // A range keeps its address modulo 64: the code stores to some of them
    // with instructions that fault on an address not aligned.
    let span = |m: &Moved| ((m.rva & 63) as usize + m.room.max(m.len) as usize).next_multiple_of(64);
    let total: usize = moved.iter().map(span).sum();
    let block = crate::tls::near_block(base + lowest as usize, (highest - lowest) as usize, total)
        .map_err(|_| MoveError::NoRoom(total))? as usize;
    let mut homes = Vec::with_capacity(moved.len());
    let mut next = block;
    for m in moved {
        homes.push(next + (m.rva & 63) as usize);
        next += span(m);
    }
    let aimed: Vec<(u32, i32)> = sites
        .iter()
        .map(|s| {
            let delta = homes[s.range] as i64 - (base + moved[s.range].rva as usize) as i64;
            // SAFETY: a displacement field of the image's code, found above.
            let old = unsafe { ((base + s.field as usize) as *const i32).read_unaligned() };
            i32::try_from(old as i64 + delta)
                .map(|new| (s.field, new))
                .map_err(|_| MoveError::Reach(s.field))
        })
        .collect::<Result<_, _>>()?;

    // SAFETY: the image's code, made writable section by section for the
    // fields found in it and given its protection back; the ranges' bytes
    // copied before any instruction can address the block; no title code
    // runs, by contract.
    unsafe {
        for (m, &home) in moved.iter().zip(&homes) {
            std::ptr::copy_nonoverlapping(
                (base + m.rva as usize) as *const u8,
                home as *mut u8,
                m.len as usize,
            );
        }
        for section in &code {
            let start = base + section.start as usize;
            let mut old = 0u32;
            if VirtualProtect(start as *const _, section.len(), PAGE_EXECUTE_READWRITE, &mut old)
                == 0
            {
                return Err(MoveError::Protect(section.start));
            }
            for &(field, new) in aimed.iter().filter(|(field, _)| section.contains(field)) {
                ((base + field as usize) as *mut i32).write_unaligned(new);
            }
            VirtualProtect(start as *const _, section.len(), old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), start as *const _, section.len());
        }
    }
    tracing::debug!(
        ranges = moved.len(),
        references = aimed.len(),
        block = format_args!("{block:#x}"),
        bytes = total,
        "title data: moved"
    );
    Ok(homes)
}

/// The end of each function of `starts` (offsets in the image), from the
/// image's function table, or for a leaf function (which the table does
/// not have) from its first `ret`; `None` where neither gives one.
///
/// # Safety
/// `base` is a mapped PE32+ image.
pub unsafe fn function_ends(base: usize, starts: &[u32]) -> Vec<Option<u32>> {
    // SAFETY: by contract.
    let Some(layout) = (unsafe { layout(base) }) else { return vec![None; starts.len()] };
    starts
        .iter()
        .map(|&start| {
            let i = layout.functions.partition_point(|&(begin, _)| begin < start);
            layout
                .functions
                .get(i)
                .filter(|&&(begin, _)| begin == start)
                .map(|&(_, end)| end)
                .or_else(|| {
                    // A leaf function has no entry: it ends with its first
                    // `ret`, if no function of the table lies in between.
                    let limit = layout
                        .functions
                        .get(i)
                        .map_or(u32::MAX, |&(begin, _)| begin)
                        .min(start.saturating_add(256));
                    layout
                        .functions
                        .get(i.wrapping_sub(1))
                        .is_none_or(|&(_, end)| end <= start)
                        .then_some(())?;
                    // SAFETY: mapped code of the image, by the caller's word
                    // that a function starts here.
                    let bytes = unsafe {
                        std::slice::from_raw_parts(
                            (base + start as usize) as *const u8,
                            (limit - start) as usize,
                        )
                    };
                    let mut pos = 0usize;
                    while pos < bytes.len() {
                        let ins = decode_insn(&bytes[pos..])?;
                        pos += ins.len;
                        if matches!(ins.flow, Flow::Return { is_ret: true }) {
                            return Some(start + pos as u32);
                        }
                    }
                    None
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_handles_rip_rel_vex_call_and_tls_redirected_prologue() {
        // 1. `lea rax, [rip + 0x123456]` -> 7 bytes, RipRel at +3
        let lea_rip = [0x48, 0x8D, 0x05, 0x56, 0x34, 0x12, 0x00];
        let d = decode_insn(&lea_rip).unwrap();
        assert_eq!(d.len, 7);
        assert_eq!(d.mem_disp, Some(MemDisp::RipRel(3)));
        assert_eq!(d.flow, Flow::Next);

        // 2. `mov dword ptr [rip + 0x05879D7A], 5` (count store) -> 10 bytes, RipRel at +2
        let mov_rip_imm = [0xC7, 0x05, 0x7A, 0x9D, 0x87, 0x05, 0x05, 0x00, 0x00, 0x00];
        let d = decode_insn(&mov_rip_imm).unwrap();
        assert_eq!(d.len, 10);
        assert_eq!(d.mem_disp, Some(MemDisp::RipRel(2)));
        assert_eq!(d.flow, Flow::Next);

        // 3. `mov byte ptr [rip + 0x08F4E9DA], 1` (async_compute switch) -> 7 bytes, RipRel at +2
        let mov_byte_rip = [0xC6, 0x05, 0xDA, 0xE9, 0xF4, 0x08, 0x01];
        let d = decode_insn(&mov_byte_rip).unwrap();
        assert_eq!(d.len, 7);
        assert_eq!(d.mem_disp, Some(MemDisp::RipRel(2)));

        // 4. VEX2 `vmovaps xmm0, [rip + 0x100]` -> C5 F8 28 05 00 01 00 00 (8 bytes, RipRel at +4)
        let vex2_rip = [0xC5, 0xF8, 0x28, 0x05, 0x00, 0x01, 0x00, 0x00];
        let d = decode_insn(&vex2_rip).unwrap();
        assert_eq!(d.len, 8);
        assert_eq!(d.mem_disp, Some(MemDisp::RipRel(4)));
        assert_eq!(d.flow, Flow::Next);

        // 5. VEX3 map 3 `vpermilps xmm0, [rip + 0x40], 0x1B` -> C4 E3 79 04 05 40 00 00 00 1B (10 bytes, RipRel at +5)
        let vex3_rip_imm = [0xC4, 0xE3, 0x79, 0x04, 0x05, 0x40, 0x00, 0x00, 0x00, 0x1B];
        let d = decode_insn(&vex3_rip_imm).unwrap();
        assert_eq!(d.len, 10);
        assert_eq!(d.mem_disp, Some(MemDisp::RipRel(5)));

        // 6. VEX `vzeroupper` -> C5 F8 77 (3 bytes, no ModRM)
        let vzeroupper = [0xC5, 0xF8, 0x77];
        assert_eq!(decode_insn(&vzeroupper).unwrap().len, 3);

        // 7. TLS-redirected `setter[37]` start: `call rel32; nop dword [rax+0]`
        let tls_call = [0xE8, 0x10, 0x20, 0x00, 0x00, 0x0F, 0x1F, 0x40, 0x00];
        let d0 = decode_insn(&tls_call).unwrap();
        assert_eq!(d0.len, 5);
        assert_eq!(d0.flow, Flow::CallDirect(1));
        let d1 = decode_insn(&tls_call[5..]).unwrap();
        assert_eq!(d1.len, 4);
        assert_eq!(d1.flow, Flow::Next);

        // 8. Non-RIP SIB `[disp32]` (no base, no index) vs `[r12 + disp32]` vs `[rax + rcx*4 + disp32]`
        // `mov rax, [0x12345678]` -> 48 8B 04 25 78 56 34 12 (has_base_or_index = false)
        let abs_disp = [0x48, 0x8B, 0x04, 0x25, 0x78, 0x56, 0x34, 0x12];
        assert_eq!(
            decode_insn(&abs_disp).unwrap().mem_disp,
            Some(MemDisp::Disp32 { disp_off: 4, has_base_or_index: false })
        );
        // `mov rax, [r12*1 + 0x12345678]` -> 4A 8B 04 25 78 56 34 12 (REX.X=1 -> has_base_or_index = true)
        let r12_idx_disp = [0x4A, 0x8B, 0x04, 0x25, 0x78, 0x56, 0x34, 0x12];
        assert_eq!(
            decode_insn(&r12_idx_disp).unwrap().mem_disp,
            Some(MemDisp::Disp32 { disp_off: 4, has_base_or_index: true })
        );

        // 9. Indirect call/jmp (`FF /2`, `FF /4`) must be OtherControl, not Next.
        let ind_call = [0xFF, 0x15, 0x00, 0x00, 0x00, 0x00]; // call [rip+0]
        assert_eq!(decode_insn(&ind_call).unwrap().flow, Flow::OtherControl);
        let ind_jmp = [0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]; // jmp [rip+0]
        assert_eq!(decode_insn(&ind_jmp).unwrap().flow, Flow::OtherControl);

        // 10. Branch targets: short `je -5` and near `jne +0x100`
        let je_back = [0x74, 0xFB]; // rel8 = -5; next = 0x1002 -> target = 0x0FFD
        let dj = decode_insn(&je_back).unwrap();
        assert_eq!(dj.branch_target(0x1000, &je_back), Some(0x0FFD));
        let jne_fwd = [0x0F, 0x85, 0x00, 0x01, 0x00, 0x00];
        let dn = decode_insn(&jne_fwd).unwrap();
        assert_eq!(dn.branch_target(0x2000, &jne_fwd), Some(0x2106));
    }

    /// Builds a minimal mapped PE32+ image in memory (`0x4000` bytes: headers at 0x0,
    /// `.text` at `0x1000..0x2000`, `.data` at `0x2000..0x3000`, `.pdata`/`.reloc` at `0x3000..0x4000`).
    fn build_synthetic_pe(
        code: &[u8],
        pdata: &[(u32, u32)],
        reloc_dir64_rvas: &[u32],
    ) -> Vec<u8> {
        let mut img = vec![0u8; 0x4000];
        let w16 = |buf: &mut [u8], at: usize, v: u16| buf[at..at + 2].copy_from_slice(&v.to_le_bytes());
        let w32 = |buf: &mut [u8], at: usize, v: u32| buf[at..at + 4].copy_from_slice(&v.to_le_bytes());

        // DOS header
        w16(&mut img, 0, 0x5A4D);
        let pe = 0x80usize;
        w32(&mut img, 0x3C, pe as u32);
        // PE signature + COFF header (1 section, SizeOfOptionalHeader = 0xF0)
        w32(&mut img, pe, 0x4550);
        w16(&mut img, pe + 6, 1);
        w16(&mut img, pe + 20, 0xF0);
        // Optional header PE32+
        let opt = pe + 24;
        w16(&mut img, opt, 0x20B);
        // Directory 3 (.pdata) at RVA 0x3000
        let pdata_rva = 0x3000u32;
        let pdata_size = (pdata.len() * 12) as u32;
        w32(&mut img, opt + 112 + 8 * 3, pdata_rva);
        w32(&mut img, opt + 112 + 8 * 3 + 4, pdata_size);
        for (i, &(b, e)) in pdata.iter().enumerate() {
            let at = pdata_rva as usize + i * 12;
            w32(&mut img, at, b);
            w32(&mut img, at + 4, e);
        }
        // Directory 5 (.reloc) at RVA 0x3400
        if !reloc_dir64_rvas.is_empty() {
            let reloc_rva = 0x3400u32;
            let page = reloc_dir64_rvas[0] & !0xFFF;
            let block_len = (8 + reloc_dir64_rvas.len() * 2).next_multiple_of(4);
            w32(&mut img, opt + 112 + 8 * 5, reloc_rva);
            w32(&mut img, opt + 112 + 8 * 5 + 4, block_len as u32);
            w32(&mut img, reloc_rva as usize, page);
            w32(&mut img, reloc_rva as usize + 4, block_len as u32);
            for (i, &rva) in reloc_dir64_rvas.iter().enumerate() {
                let entry = (10u16 << 12) | ((rva & 0xFFF) as u16);
                w16(&mut img, reloc_rva as usize + 8 + i * 2, entry);
            }
        }
        // Section header 0: `.text` executable at 0x1000, VirtualSize = 0x1000
        let sec = opt + 0xF0;
        w32(&mut img, sec + 8, 0x1000);
        w32(&mut img, sec + 12, 0x1000);
        w32(&mut img, sec + 36, 0x6000_0020);
        img[0x1000..0x1000 + code.len()].copy_from_slice(code);
        img
    }

    #[test]
    fn search_and_function_ends_match_larp_semantics() {
        // Table in `.data` at RVA 0x2018 (len 0x28, non-zero mod 64 = 24).
        // Function 1 (`0x1000..0x1010`, in `.pdata`):
        //   0x1000: lea rax, [rip + (0x2018 - 0x1007)] (7 bytes)
        //   0x1007: mov eax, [rip + (0x2020 - 0x100D)] (6 bytes)
        //   0x100D: ret                                (1 byte)
        // Function 2 (leaf at `0x1020`, NOT in `.pdata`):
        //   0x1020: xor eax, eax; ret (3 bytes -> ends at 0x1023)
        let mut code = vec![0xCCu8; 0x40];
        let d1 = (0x2018i32 - 0x1007i32).to_le_bytes();
        code[0..3].copy_from_slice(&[0x48, 0x8D, 0x05]);
        code[3..7].copy_from_slice(&d1);
        let d2 = (0x2020i32 - 0x100Di32).to_le_bytes();
        code[7..9].copy_from_slice(&[0x8B, 0x05]);
        code[9..13].copy_from_slice(&d2);
        code[13] = 0xC3;
        code[0x20..0x23].copy_from_slice(&[0x31, 0xC0, 0xC3]);

        let img = build_synthetic_pe(&code, &[(0x1000, 0x1010)], &[]);
        let base = img.as_ptr() as usize;

        // 1. `function_ends` finds both `.pdata` function and leaf function by first `ret`.
        let ends = unsafe { function_ends(base, &[0x1000, 0x1020]) };
        assert_eq!(ends, vec![Some(0x1010), Some(0x1023)]);

        // 2. `search` finds both RIP-relative references and rejects wrong expected count.
        let moved_ok = [Moved { rva: 0x2018, len: 0x28, room: 0x100, sites: 2, extra: &[], fields: &[] }];
        let (sites, lo, hi, secs) = unsafe { search(base, &moved_ok) }.unwrap();
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0].field, 0x1003);
        assert_eq!(sites[1].field, 0x1009);
        assert_eq!((lo, hi), (0x2018, 0x2040));
        assert_eq!(secs.len(), 1);

        let moved_bad_count = [Moved { rva: 0x2018, len: 0x28, room: 0x100, sites: 3, extra: &[], fields: &[] }];
        assert!(matches!(unsafe { search(base, &moved_bad_count) }, Err(MoveError::Sites(0, 0x2018, 2, 3))));

        // 3. `.reloc` DIR64 pointer into the moved range MUST be rejected with `MoveError::Pointer`.
        let mut img_reloc = build_synthetic_pe(&code, &[(0x1000, 0x1010)], &[0x2800]);
        let ptr_val = (img_reloc.as_ptr() as u64) + 0x2020;
        img_reloc[0x2800..0x2808].copy_from_slice(&ptr_val.to_le_bytes());
        assert!(matches!(
            unsafe { search(img_reloc.as_ptr() as usize, &moved_ok) },
            Err(MoveError::Pointer(0x2800, 0))
        ));

        // 4. Image-relative non-RIP `[rcx + 0x2018]` MUST be rejected with `MoveError::ImageRelative`.
        let mut code_imgrel = code.clone();
        // `mov eax, [rcx + 0x2018]` at 0x1010 (`8B 81 18 20 00 00`)
        code_imgrel[0x10..0x16].copy_from_slice(&[0x8B, 0x81, 0x18, 0x20, 0x00, 0x00]);
        let img_rel = build_synthetic_pe(&code_imgrel, &[(0x1000, 0x1018)], &[]);
        assert!(matches!(
            unsafe { search(img_rel.as_ptr() as usize, &moved_ok) },
            Err(MoveError::ImageRelative(0x1010, 0))
        ));
    }
}
