//! Loops that count to a literal: a loop whose one back edge is taken on a
//! compare of a counter with a constant, where the counter starts at a
//! constant and is stepped by a constant once a pass, ends after a number
//! of passes the code states. The lowering leaves the iteration limit
//! (`lower::LOOP_LIMIT`) off such a loop: the limit is for a loop whose end
//! depends on data, and it cut these short where the title counts past it
//! (three pixel programs that take 1,024 samples a pixel were left after
//! 128: a run's loop report).
//!
//! The shape, on the IR's values: the header has one back edge, from a
//! block that ends in `s_cbranch_scc0` or `s_cbranch_scc1`; SCC there is
//! made by `s_cmp_*` or `s_cmpk_*` (32 bits) of a value with a constant
//! (in either operand order, including a constant loaded into an SGPR);
//! that value is one of the header's joins plus a constant (through
//! `s_add_*`, `s_sub_*`, `s_addk_i32` of constants and plain `s_mov_b32`
//! copies: a loop the title's compiler unrolled steps its counter several
//! times a pass), and the join takes a constant from every entry and itself
//! plus a constant from the back edge. The values are SSA, so each is that
//! function of the join wherever its instruction stands in the loop; a
//! scalar instruction runs in every thread that reaches it
//! (`structure::Structured::guards`), so every thread makes the same
//! passes.

use std::collections::HashMap;

use crate::gfx10::{Fields, Operand};
use crate::ir::{Exit, Inst, Program, Reg, VCC, Value};

/// The most passes a count is followed for. A loop that counts further is
/// not told from one that does not end, and keeps the limit.
pub(super) const FOLLOWED: u32 = 1 << 20;

#[derive(Clone, Copy)]
enum Rel {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

impl Rel {
    fn swapped(self) -> Self {
        match self {
            Rel::Eq => Rel::Eq,
            Rel::Ne => Rel::Ne,
            Rel::Gt => Rel::Lt,
            Rel::Ge => Rel::Le,
            Rel::Lt => Rel::Gt,
            Rel::Le => Rel::Ge,
        }
    }
}

fn holds(rel: Rel, signed: bool, a: u32, b: u32) -> bool {
    let order = if signed { (a as i32).cmp(&(b as i32)) } else { a.cmp(&b) };
    match rel {
        Rel::Eq => order.is_eq(),
        Rel::Ne => order.is_ne(),
        Rel::Gt => order.is_gt(),
        Rel::Ge => order.is_ge(),
        Rel::Lt => order.is_lt(),
        Rel::Le => order.is_le(),
    }
}

fn immediate(op: Operand) -> Option<u32> {
    match op {
        // (the integers 0 to 64 and -1 to -16; not the floats and the flags)
        Operand::Const(c @ 128..=208) => crate::resource::inline(c),
        Operand::Literal(n) => Some(n),
        _ => None,
    }
}

fn scalar_val(inst: &Inst, op: Operand) -> Option<Value> {
    match op {
        Operand::Scalar { code, dwords: 1 } if code < VCC => inst.read(Reg::S(code)),
        _ => None,
    }
}

/// A program's values by the instruction that makes each.
pub(super) struct Counted<'a> {
    p: &'a Program,
    made: HashMap<Value, (usize, usize)>,
}

impl<'a> Counted<'a> {
    pub(super) fn new(p: &'a Program) -> Self {
        let mut made = HashMap::new();
        for (b, block) in p.blocks.iter().enumerate() {
            for (i, inst) in block.insts.iter().enumerate() {
                for &(_, v) in &inst.writes {
                    made.insert(v, (b, i));
                }
            }
        }
        Self { p, made }
    }

    fn inst(&self, v: Value) -> Option<&'a Inst> {
        let &(b, i) = self.made.get(&v)?;
        Some(&self.p.blocks[b].insts[i])
    }

    /// `v`, or the value it is a plain copy of (`s_mov_b32` of a register).
    fn source(&self, mut v: Value) -> Value {
        for _ in 0..8 {
            let Some(inst) = self.inst(v) else { break };
            let Fields::Sop { src, .. } = &inst.fields else { break };
            let ("s_mov_b32", [Operand::Scalar { dwords: 1, .. }], [(Reg::S(_), from)]) =
                (inst.name(), src.as_slice(), inst.reads.as_slice())
            else {
                break;
            };
            v = *from;
        }
        v
    }

    /// An operand of `inst` that is a literal, inline integer, or an SGPR holding a constant.
    fn op_constant(&self, inst: &Inst, op: Operand) -> Option<u32> {
        if let Some(k) = immediate(op) {
            return Some(k);
        }
        self.constant(scalar_val(inst, op)?)
    }

    /// A 32-bit scalar compare of a register with a constant (in either operand order,
    /// including a constant SGPR): the relation, whether it is signed, the constant, and
    /// the register's value.
    fn compare(&self, inst: &Inst) -> Option<(Rel, bool, u32, Value)> {
        let name = inst.name();
        let (immediate_form, rest) = match name.strip_prefix("s_cmpk_") {
            Some(rest) => (true, rest),
            None => (false, name.strip_prefix("s_cmp_")?),
        };
        let (rel, ty) = rest.split_once('_')?;
        let signed = match ty {
            "i32" => true,
            "u32" => false,
            _ => return None,
        };
        let rel = match rel {
            "eq" => Rel::Eq,
            "lg" => Rel::Ne,
            "gt" => Rel::Gt,
            "ge" => Rel::Ge,
            "lt" => Rel::Lt,
            "le" => Rel::Le,
            _ => return None,
        };
        let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
        match (immediate_form, src.as_slice(), imm) {
            (true, [op @ Operand::Scalar { dwords: 1, .. }], Some(k)) => {
                let bound = if signed {
                    *k as i16 as i32 as u32
                } else {
                    u32::from(*k)
                };
                Some((rel, signed, bound, scalar_val(inst, *op)?))
            }
            (false, [a, b], _) => match (self.op_constant(inst, *a), self.op_constant(inst, *b)) {
                (None, Some(k)) => Some((rel, signed, k, scalar_val(inst, *a)?)),
                (Some(k), None) => Some((rel.swapped(), signed, k, scalar_val(inst, *b)?)),
                _ => None,
            },
            _ => None,
        }
    }

    /// A register stepped by a constant (inline, literal, or constant SGPR): the value
    /// stepped and the step.
    fn stepped(&self, inst: &Inst) -> Option<(Value, u32)> {
        let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
        let (from, step) = match (inst.name(), src.as_slice(), imm) {
            ("s_add_i32" | "s_add_u32", [a, b], _) => {
                match (self.op_constant(inst, *a), self.op_constant(inst, *b)) {
                    (None, Some(k)) => (scalar_val(inst, *a)?, k),
                    (Some(k), None) => (scalar_val(inst, *b)?, k),
                    _ => return None,
                }
            }
            ("s_sub_i32" | "s_sub_u32", [a, b], _) => {
                let k = self.op_constant(inst, *b)?;
                (scalar_val(inst, *a)?, k.wrapping_neg())
            }
            ("s_addk_i32", [], Some(k)) => {
                let [(Reg::S(_), from)] = inst.reads.as_slice() else { return None };
                (*from, *k as i16 as i32 as u32)
            }
            _ => return None,
        };
        (step != 0).then_some((from, step))
    }

    /// `v` as a value plus a constant: the value under its constant steps
    /// and plain copies.
    fn plus(&self, v: Value) -> (Value, u32) {
        let (mut v, mut by) = (self.source(v), 0u32);
        for _ in 0..64 {
            let Some((from, step)) = self.inst(v).and_then(|i| self.stepped(i)) else { break };
            by = by.wrapping_add(step);
            v = self.source(from);
        }
        (v, by)
    }

    /// The constant `v` is, where one instruction says so (through `s_mov_b32` copies).
    fn constant(&self, v: Value) -> Option<u32> {
        let inst = self.inst(self.source(v))?;
        let Fields::Sop { src, imm, .. } = &inst.fields else { return None };
        match (inst.name(), src.as_slice(), imm) {
            ("s_mov_b32", [k], _) => immediate(*k),
            ("s_movk_i32", [], Some(k)) => Some(*k as i16 as i32 as u32),
            _ => None,
        }
    }

    /// The passes the loop at `header` makes each time it is entered, if it
    /// counts to a literal (the module's comment). `back` tells the
    /// header's predecessors that are back edges.
    pub(super) fn passes(&self, header: usize, back: impl Fn(usize) -> bool) -> Option<u32> {
        let h = &self.p.blocks[header];
        let mut latches = h.preds.iter().enumerate().filter(|&(_, &q)| back(q));
        let (at, &latch) = latches.next()?;
        if latches.next().is_some() {
            return None;
        }
        let l = &self.p.blocks[latch];
        let Exit::Branch { taken, not_taken } = l.exit else { return None };
        if (taken == header) == (not_taken == header) {
            return None;
        }
        let branch = l.insts.last()?;
        let on = match branch.name() {
            "s_cbranch_scc1" => true,
            "s_cbranch_scc0" => false,
            _ => return None,
        };
        // The back edge is taken while the compare gives this.
        let stays = on == (taken == header);
        let scc = branch.reads.iter().find(|r| r.0 == Reg::Scc)?.1;
        let (rel, signed, k, tested) = self.compare(self.inst(scc)?)?;
        // The join the test reads, and what the back edge gives it.
        let (join, ahead) = self.plus(tested);
        let join = h.phis.iter().find(|f| f.value == join)?;
        if join.args.len() != h.preds.len() {
            return None;
        }
        let (mut start, mut step) = (None, 0);
        for (i, &arg) in join.args.iter().enumerate() {
            if i == at {
                let (from, by) = self.plus(arg);
                if from != join.value || by == 0 {
                    return None;
                }
                step = by;
            } else {
                let c = self.constant(arg)?;
                if start.is_some_and(|s| s != c) {
                    return None;
                }
                start = Some(c);
            }
        }
        let mut c = start?;
        for n in 1..=FOLLOWED {
            if holds(rel, signed, c.wrapping_add(ahead), k) != stays {
                return Some(n);
            }
            c = c.wrapping_add(step);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir;

    fn words_to_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    // SOP1: s_mov_b32 sdst, src0
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }
    // SOP2: s_add_u32 sdst, src0, src1 (op 0x00)
    const fn s_add_u32(sdst: u8, src0: u8, src1: u8) -> u32 {
        0x8000_0000 | (sdst as u32) << 16 | (src1 as u32) << 8 | src0 as u32
    }
    // SOPC: s_cmp_lt_u32 src0, src1 (op 0x0A)
    const fn s_cmp_lt_u32(src0: u8, src1: u8) -> u32 {
        0xBF0A_0000 | (src1 as u32) << 8 | src0 as u32
    }
    // SOPC: s_cmp_gt_u32 src0, src1 (op 0x08)
    const fn s_cmp_gt_u32(src0: u8, src1: u8) -> u32 {
        0xBF08_0000 | (src1 as u32) << 8 | src0 as u32
    }
    // SOPP: s_cbranch_scc1 simm16 (op 5)
    const fn s_cbranch_scc1(rel_dwords: i16) -> u32 {
        0xBF85_0000 | (rel_dwords as u16) as u32
    }
    const S_ENDPGM: u32 = 0xBF81_0000;

    /// A 1,024-iteration loop whose counter is copied through `s_mov_b32` before
    /// incrementing and comparing: `trips::constant_trip` misses the copy, while
    /// `Counted::passes` chases `s_mov_b32` and proves the exact 1,024 passes
    /// (restoring 1,024-sample pixel loops past the 128-iteration cap).
    #[test]
    fn counted_chases_s_mov_b32_copies_past_1024_samples() {
        let code = words_to_bytes(&[
            s_mov_b32(0, 128),          // 0x00: s0 = 0
            // header (0x04):
            s_mov_b32(1, 0),            // 0x04: s1 = s0 (copy!)
            s_add_u32(2, 1, 129),       // 0x08: s2 = s1 + 1
            s_mov_b32(0, 2),            // 0x0c: s0 = s2 (copy!)
            s_cmp_lt_u32(0, 255),       // 0x10: s0 < lit(1024)
            1024,                       // 0x14: literal 1024
            s_cbranch_scc1(-6),         // 0x18: -> 0x04 (offset = 0x1c - 24 = 0x04)
            S_ENDPGM,                   // 0x1c
        ]);
        let p = ir::build(&code, false, 4).expect("ir::build");
        let counted = Counted::new(&p);
        let header = p.blocks.iter().position(|b| b.offset == 4).expect("loop header");
        let passes = counted.passes(header, |q| q >= header);
        assert_eq!(passes, Some(1024));
    }

    /// Swapped compare operand order (`const > counter`) with the bound loaded into
    /// a constant SGPR (from `trips.rs`, preserved in the merged `Counted`).
    #[test]
    fn counted_handles_swapped_compare_and_constant_sgpr_bound() {
        let code = words_to_bytes(&[
            s_mov_b32(0, 128),          // 0x00: s0 = 0
            s_mov_b32(4, 255),          // 0x04: s4 = 2048
            2048,                       // 0x08: literal 2048
            s_mov_b32(5, 4),            // 0x0c: s5 = s4 (copy of constant bound!)
            // header (0x10):
            s_add_u32(0, 0, 130),       // 0x10: s0 += 2
            s_cmp_gt_u32(5, 0),         // 0x14: s5 > s0 (swapped!)
            s_cbranch_scc1(-3),         // 0x18: -> 0x10
            S_ENDPGM,                   // 0x1c
        ]);
        let p = ir::build(&code, false, 4).expect("ir::build");
        let counted = Counted::new(&p);
        let header = p.blocks.iter().position(|b| b.offset == 0x10).expect("loop header");
        let passes = counted.passes(header, |q| q >= header);
        assert_eq!(passes, Some(1024));
    }

    /// A loop exceeding `FOLLOWED` (1 << 20) returns `None` so it keeps the safety limit.
    #[test]
    fn counted_rejects_past_followed_ceiling() {
        let code = words_to_bytes(&[
            s_mov_b32(0, 128),          // 0x00: s0 = 0
            // header (0x04):
            s_add_u32(0, 0, 129),       // 0x04: s0 += 1
            s_cmp_lt_u32(0, 255),       // 0x08: s0 < lit(FOLLOWED + 10)
            FOLLOWED + 10,              // 0x0c
            s_cbranch_scc1(-4),         // 0x10: -> 0x04
            S_ENDPGM,                   // 0x14
        ]);
        let p = ir::build(&code, false, 4).expect("ir::build");
        let counted = Counted::new(&p);
        let header = p.blocks.iter().position(|b| b.offset == 4).expect("loop header");
        assert_eq!(counted.passes(header, |q| q >= header), None);
    }

    /// End-to-end check: a 1,024-iteration pixel loop with `s_mov_b32` copy-chasing
    /// lowers cleanly with `VICTORY_LS_SHADERS=1` without inserting an artificial
    /// 128-iteration cap/abort block, while `VICTORY_LS_SHADERS=0` keeps the cap.
    #[test]
    fn counted_removes_128_iter_ps_cap_when_ls_shaders_enabled() {
        use crate::emit::lower::{Parts, lower};
        use crate::native::{HwStage, NativeProgram, StageIo};
        use crate::{io, resource, structure};

        let code = words_to_bytes(&[
            s_mov_b32(0, 128),          // s0 = 0
            s_mov_b32(1, 0),            // s1 = s0 (copy!)
            s_add_u32(2, 1, 129),       // s2 = s1 + 1
            s_mov_b32(0, 2),            // s0 = s2 (copy!)
            s_cmp_lt_u32(0, 255),       // s0 < 1024
            1024,
            s_cbranch_scc1(-6),
            S_ENDPGM,
        ]);
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 4,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                input_addr: 0,
                inputs: Vec::new(),
                patches: Vec::new(),
                db_shader_control: 0,
            },
            code,
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let io = io::raise(&p, &native).expect("io::raise");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let parts = Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let off = super::super::with_ls_shaders(false, || lower(&parts)).expect("lower off");
        let on = super::super::with_ls_shaders(true, || lower(&parts)).expect("lower on");
        // With `VICTORY_LS_SHADERS=1`, the loop counter phi & abort compare are eliminated,
        // producing strictly smaller DXIL than the capped `VICTORY_LS_SHADERS=0` path.
        assert!(
            on.dxil.len() < off.dxil.len(),
            "expected uncapped counted DXIL ({}) to be smaller than capped ({})",
            on.dxil.len(),
            off.dxil.len(),
        );
    }
}
