//! Typed buffer accesses that move 16-bit halves.
//!
//! On the console a typed buffer access converts by its view's format, and
//! `_d16` only packs two 16-bit results a register: through a 16-bit
//! integer view (the title keeps the face network's tensors in
//! `R16G16B16A16_UINT` and `R16_UINT` buffers) each channel's 16 bits move
//! as they are, and the code reads them as halves. A format load of whole
//! dwords whose result the code reads only as one half float likewise
//! reads a 16-bit integer view (the head program's reads of the network's
//! output): through a float view it would get a converted float, which the
//! code does not take apart. Such accesses are lowered as unsigned integer
//! accesses through an unsigned handle, and the place their descriptor is
//! loaded from is named for the host (`Lowered::half_views` / Wave 3 S8
//! `victory-gpu/src/halves.rs`), which shows a 16-bit float or signed view
//! there as its unsigned twin.

use std::collections::{BTreeSet, HashSet};

use super::{Fields, Inst, Lower, Operand, Readers, Reg, Role, RootType, Source};
use crate::ir::{Program, Value};

/// [`Lower::read_only_as_halves`] backed by prebuilt [`Readers`] index (O(uses)
/// instead of scanning every block in the program per value).
pub(super) fn read_only_as_halves_with(p: &Program, readers: &Readers, value: Value) -> bool {
    let mut used = false;
    let mut seen = HashSet::from([value]);
    let mut todo = vec![value];
    while let Some(value) = todo.pop() {
        if let Some(phis) = readers.phis.get(&value) {
            for &phi in phis {
                if seen.insert(phi) {
                    todo.push(phi);
                }
            }
        }
        if let Some(sites) = readers.insts.get(&value) {
            let mut prev = None;
            for &(b, idx) in sites {
                if prev == Some((b, idx)) {
                    continue;
                }
                prev = Some((b, idx));
                let i = &p.blocks[b].insts[idx];
                let operands = crate::ir::operand_reads(p, i);
                let regs: Vec<Reg> = i
                    .reads
                    .iter()
                    .filter(|r| r.1 == value && operands.contains(&r.0))
                    .map(|r| r.0)
                    .collect();
                if regs.is_empty() {
                    continue;
                }
                used = true;
                let Fields::Valu(v) = &i.fields else {
                    return false;
                };
                match i.name() {
                    "v_cvt_f32_f16" => {}
                    "v_fma_mix_f32" | "v_fma_mixlo_f16" | "v_fma_mixhi_f16" => {
                        let whole = v.src.iter().enumerate().any(|(k, op)| {
                            matches!(*op, Operand::Vector { reg, .. } if regs.contains(&Reg::V(reg)))
                                && v.opsel_hi >> k & 1 == 0
                        });
                        if whole {
                            return false;
                        }
                    }
                    _ => return false,
                }
            }
        }
    }
    used
}

impl<'a> Lower<'a> {
    /// The table descriptor `src` is, as (root parameter, dword in the
    /// table), when the code loads it from a fixed place in a table: the
    /// load's own place (the traced offset plus the first dword read), not
    /// the start of the range its used-resource entry describes. `None` for
    /// a descriptor picked at run time, built in the code, or chosen by
    /// control flow.
    pub(super) fn table_place(&self, src: &Source) -> Option<(u8, u32)> {
        let Source::Loaded { load, first } = src else {
            return None;
        };
        let a = self.scalar.get(load)?;
        let rp = self.x.native.layout.get(a.param)?;
        (rp.root == RootType::Table && a.dynamic.is_none())
            .then(|| (rp.slot, a.offset / 4 + u32::from(*first)))
    }

    /// Whether every use of `value`, a typed buffer load's result, reads
    /// one 16-bit half of it as a half float: a `v_cvt_f32_f16` source, or
    /// a `v_fma_mix*` source whose `op_sel_hi` bit is set. A use is a read
    /// as an operand ([`crate::ir::operand_reads`]: a later write of the
    /// register under EXEC reads the old value only to keep it in the lanes
    /// it leaves alone); a phi carries the value on, and its own uses
    /// count. False without a use.
    pub(super) fn read_only_as_halves(&self, value: Value) -> bool {
        let p = self.x.p;
        let r = self.value_readers.get_or_init(|| Readers::build(p));
        read_only_as_halves_with(p, r, value)
    }

    /// Whether `inst` is a format load of whole dwords (not d16) whose
    /// every channel is read only as halves ([`Self::read_only_as_halves`]).
    /// Not a `tbuffer` load: its format is the instruction's, not the
    /// view's, and it is lowered as a raw read with that format's
    /// conversion.
    pub(super) fn format_load_read_as_halves(&self, inst: &Inst) -> bool {
        let Fields::Buffer {
            data: Some(Operand::Vector { reg, .. }),
            ..
        } = inst.fields
        else {
            return false;
        };
        let count = match inst.name().strip_prefix("buffer_load_format_") {
            Some("x") => 1,
            Some("xy") => 2,
            Some("xyz") => 3,
            Some("xyzw") => 4,
            _ => return false,
        };
        (0..count).all(|k| {
            inst.write(Reg::V(reg + k))
                .is_some_and(|v| self.read_only_as_halves(v))
        })
    }

    /// Whether `inst` moves 16-bit halves through its view: a d16 typed
    /// buffer access, or a format load read only as halves.
    pub(super) fn moves_halves(&self, inst: &Inst) -> bool {
        let name = inst.name();
        (name.starts_with("buffer_") && name.contains("_format_d16_"))
            || self.format_load_read_as_halves(inst)
    }

    /// The table places ([`Self::table_place`]) every access through which
    /// moves halves ([`Self::moves_halves`]). A place the program reaches
    /// otherwise too is left out (a format load of numbers beside one of
    /// halves, a raw or scalar load, a descriptor chosen by control flow),
    /// and so is every place of a table the program also picks from at run
    /// time: what the program makes of such a view is not halves alone.
    #[allow(dead_code)]
    pub(super) fn places_read_as_halves(&self) -> BTreeSet<(u8, u32)> {
        let mut halves = BTreeSet::new();
        let mut other = BTreeSet::new();
        let mut picked = HashSet::new();
        for d in &self.x.res.descriptors {
            if d.role == Role::Sampler {
                continue;
            }
            let inst = self
                .x
                .p
                .blocks
                .get(d.site.0)
                .and_then(|b| b.insts.get(d.site.1));
            let half =
                matches!(d.source, Source::Loaded { .. }) && inst.is_some_and(|i| self.moves_halves(i));
            for leaf in d.source.leaves() {
                let Source::Loaded { load, .. } = leaf else {
                    continue;
                };
                let Some(a) = self.scalar.get(load) else {
                    continue;
                };
                if a.dynamic.is_some() {
                    if let Some(rp) = self.x.native.layout.get(a.param)
                        && rp.root == RootType::Table
                    {
                        picked.insert(rp.slot);
                    }
                } else if let Some(place) = self.table_place(leaf) {
                    if half {
                        halves.insert(place);
                    } else {
                        other.insert(place);
                    }
                }
            }
        }
        halves.retain(|p| !other.contains(p) && !picked.contains(&p.0));
        halves
    }

    /// The place `src`, read by `inst`, moves halves through, if it is one
    /// of [`Self::places_read_as_halves`] and `inst` moves halves.
    #[allow(dead_code)]
    pub(super) fn half_place(&self, src: &Source, inst: &Inst) -> Option<(u8, u32)> {
        self.table_place(src)
            .filter(|p| self.halves_only.contains(p) && self.moves_halves(inst))
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Lower, Parts};
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    };
    use crate::{io, ir, resource, structure};

    fn words_to_bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    // SOP1: s_mov_b32 sdst, src0
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }
    // SMEM: s_load_dwordx4 s[dst:dst+3], s[base:base+1], byte_off (soffset = null = 125)
    const fn s_load_dwordx4(dst: u8, base: u8, byte_off: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            (125 << 25) | (byte_off & 0x1F_FFFF),
        ]
    }
    // MUBUF: buffer_load_format_x vdata, vindex, s[srsrc:srsrc+3], 0 idxen (op 0x00)
    const fn buffer_load_format_x(vdata: u8, vindex: u8, srsrc: u8) -> [u32; 2] {
        [
            0x38 << 26 | (1 << 13), // idxen = 1, op = 0 (buffer_load_format_x)
            (0x80 << 24) | (((srsrc as u32 >> 2) & 0x1F) << 16) | ((vdata as u32) << 8) | (vindex as u32),
        ]
    }
    // VOP1: v_cvt_f32_f16 vdst, vsrc0 (op 0x0B)
    const fn v_cvt_f32_f16(vdst: u8, vsrc0: u8) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | 0x0B << 9 | (256 + vsrc0 as u32)
    }
    // VOP2: v_add_f32 vdst, vsrc0, vsrc1 (op 0x03)
    const fn v_add_f32(vdst: u8, vsrc0: u8, vsrc1: u8) -> u32 {
        (0x03u32 << 25) | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (256 + vsrc0 as u32)
    }
    const S_ENDPGM: u32 = 0xBF81_0000;

    fn make_cs(words: &[u32]) -> NativeProgram {
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                slot: 3,
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
            }],
            used: vec![UsedResource {
                root: RootType::Table,
                user_data: 0,
                table_offset_dwords: 0,
                lower_bound: 0,
                slot: 3,
                kind: ResourceType::Srv,
                dwords: 4,
                stride: 2,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1, // 2 user SGPRs
                threads: [64, 1, 1],
            }),
            code: words_to_bytes(words),
        }
    }

    #[test]
    fn halves_detects_format_load_consumed_only_by_cvt_f32_f16() {
        let mut w = Vec::new();
        w.push(s_mov_b32(1, 0x80)); // s1 = 0 (high half of table address)
        w.extend_from_slice(&s_load_dwordx4(4, 0, 32)); // table slot 3, dword 8
        w.extend_from_slice(&buffer_load_format_x(1, 0, 4));
        w.push(v_cvt_f32_f16(2, 1));
        w.push(S_ENDPGM);
        let native = make_cs(&w);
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
        let bad = Default::default();
        let l = Lower::new(&parts, &bad);
        let places = l.places_read_as_halves();
        assert!(places.contains(&(3, 8)), "expected table place (3, 8) in halves, got {places:?}");
    }

    #[test]
    fn halves_excludes_format_load_used_as_full_float() {
        let mut w = Vec::new();
        w.push(s_mov_b32(1, 0x80)); // s1 = 0 (high half of table address)
        w.extend_from_slice(&s_load_dwordx4(4, 0, 32));
        w.extend_from_slice(&buffer_load_format_x(1, 0, 4));
        w.push(v_add_f32(2, 1, 1));
        w.push(S_ENDPGM);
        let native = make_cs(&w);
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
        let bad = Default::default();
        let l = Lower::new(&parts, &bad);
        let places = l.places_read_as_halves();
        assert!(places.is_empty(), "full-float use must not be treated as halves: {places:?}");
    }

    #[test]
    fn readers_indexed_halves_matches_full_scan() {
        let mut w = Vec::new();
        w.push(s_mov_b32(1, 0x80));
        w.extend_from_slice(&s_load_dwordx4(4, 0, 32));
        w.extend_from_slice(&buffer_load_format_x(1, 0, 4));
        w.push(v_cvt_f32_f16(2, 1));
        w.push(v_add_f32(3, 2, 2));
        w.push(S_ENDPGM);
        let native = make_cs(&w);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let readers = super::super::Readers::build(&p);
        let mut saw_true = false;
        let mut saw_false = false;
        for b in &p.blocks {
            for inst in &b.insts {
                for &(_, v) in &inst.writes {
                    let indexed = super::read_only_as_halves_with(&p, &readers, v);
                    saw_true |= indexed;
                    saw_false |= !indexed;
                }
            }
        }
        assert!(saw_true && saw_false);
    }
}
