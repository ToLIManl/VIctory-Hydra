//! Synthetic DXIL validity, instruction-count, and GPU/WARP parity tests for
//! the three default-OFF Wave W3 shader-tax switches (`w3_med3_fract`,
//! `w3_finite_max_min`, and `w3_wide_loads`).

use super::bitcode::census::{self, Census, KINDS};
use super::host::{Dispatch, Host, Root, View};
use super::{HostShader, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

const fn sgpr(n: u8) -> u16 {
    n as u16
}

const fn vgpr(n: u8) -> u16 {
    256 + n as u16
}

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn sop2(op: u8, sdst: u8, src0: u8, src1: u8) -> u32 {
    0x8000_0000
        | (op as u32 & 0x7F) << 23
        | (sdst as u32 & 0x7F) << 16
        | (src1 as u32) << 8
        | src0 as u32
}

const fn s_load_dwordx4(dst: u8, base: u8, byte_off: u32) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
        (125 << 25) | (byte_off & 0x1F_FFFF),
    ]
}

const fn s_buffer_load(op: u8, dst: u8, srsrc: u8, soff: u8, byte_off: u32) -> [u32; 2] {
    [
        0x3D << 26 | (op as u32) << 18 | (dst as u32) << 6 | ((srsrc as u32) >> 1),
        ((soff as u32) << 25) | (byte_off & 0x1F_FFFF),
    ]
}

const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop2(op: u8, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
    ((op as u32) << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (src0 as u32 & 0x1FF)
}

const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [
        0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
        (src0 as u32 & 0x1FF) | ((src1 as u32 & 0x1FF) << 9) | ((src2 as u32 & 0x1FF) << 18),
    ]
}

const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

fn validate_dxil(dxil: &[u8]) {
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = dxil.to_vec();
        let ours = copy[4..20].to_vec();
        v.validate(&mut copy).expect("DXIL validation failed");
        assert_eq!(copy[4..20], ours[..], "DXIL container digest mismatch");
    }
}

fn lower_counted(native: &NativeProgram) -> (HostShader, Census) {
    census::counting(|| {
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res =
            resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, native).expect("io::raise");
        let lowered = lower::lower(&lower::Parts {
            native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower");
        validate_dxil(&lowered.dxil);
        let counts = census::take(&lowered.dxil).expect("census recorded");
        let shader = HostShader {
            stage: native.stage,
            dxil: lowered.dxil,
            user_data: lowered.user_data,
            samplers: lowered.samplers,
            static_samplers: Vec::new(),
            root_cbvs: lowered.root_cbvs,
            root_srvs: lowered.root_srvs,
            root_uavs: lowered.root_uavs,
            root_indexed_views: res.root_indexed_views,
            code_table: lowered.code_table,
            ray_queries: lowered.ray_queries,
            half_views: Vec::new(),
            half_accesses: 0,
            slot_views: Vec::new(),
        };
        (shader, counts)
    })
}

fn census_count(c: &Census, kind: &str) -> u32 {
    c.counts[KINDS.iter().position(|k| *k == kind).expect("known census kind")]
}

fn make_valu_native(body: &[u32]) -> NativeProgram {
    let mut words = Vec::new();
    words.push(s_mov_b32(5, 0x80)); // s5 = 0
    words.extend_from_slice(&s_load_dwordx4(8, 4, 0));
    for i in 0..4u8 {
        words.push(vop1(0x001, i + 1, sgpr(i))); // v_mov_b32 v(i+1), s(i)
    }
    words.extend_from_slice(body);
    words.extend_from_slice(&buffer_store_dword(0, 8, 0));
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 12,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn run_valu_on_hosts(shader: &HostShader, cases: &[[u32; 4]]) -> Vec<(String, u32)> {
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else {
            continue;
        };
        let (root, pso) = host.compute_pipeline(shader).expect("compute_pipeline");
        for (i, &inputs) in cases.iter().enumerate() {
            let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) => inputs[u.dword as usize],
                    (RootType::Table, 1) => 0,
                    other => panic!("unexpected user data {other:?}"),
                };
            }
            let got = host
                .dispatch(
                    &root,
                    &pso,
                    &Dispatch {
                        roots: vec![(0, Root::Constants(ud))],
                        views: &[View::RawUav(1)],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .expect("dispatch")[0][0];
            out.push((format!("{label}:{i}"), got));
        }
    }
    out
}

#[test]
fn w3_med3_fract_reduces_instructions_and_preserves_legacy_zero_times_nan() {
    const V_MED3_F32: u16 = 0x157;
    const V_ADD_F32: u8 = 0x03;
    const V_SUB_F32: u8 = 0x04;
    const V_MUL_LEGACY_F32: u8 = 0x07;
    const V_FRACT_F32: u16 = 0x020;
    const ZERO: u16 = 128;
    const HALF: u16 = 240; // 0.5f32 inline constant
    const ONE: u16 = 242;

    // v5 = med3(v1, 0.0, 1.0)         -- bounded in [0, 1] (`bounded(..., 12)` finite!)
    // v8 = v5 - 0.5                   -- proven finite -> fract(v8) takes 2-op `FMin(Frc, 0x3F7F_FFFF)`!
    // v8 = fract(v8)
    // v6 = fract(v2)                  -- unproven input -> preserves `fract(NaN) = NaN` & `fract(Inf) = NaN`!
    // v7 = mul_legacy(v3, v4)         -- MUST still turn 0.0 * NaN into +0.0!
    // v0 = v8 + v6 + v7
    let mut body = Vec::new();
    body.extend_from_slice(&vop3(V_MED3_F32, 5, vgpr(1), ZERO, ONE));
    body.push(vop2(V_SUB_F32, 8, HALF, 5)); // v_sub_f32 v8, 0.5, v5 -> v5=0.5+1e-8 gives -1e-8!
    body.push(vop1(V_FRACT_F32, 8, vgpr(8)));
    body.push(vop1(V_FRACT_F32, 6, vgpr(2)));
    body.push(vop2(V_MUL_LEGACY_F32, 7, vgpr(3), 4));
    body.push(vop2(V_ADD_F32, 5, vgpr(8), 6));
    body.push(vop2(V_ADD_F32, 0, vgpr(5), 7));

    let native = make_valu_native(&body);
    let (default_s, default_c) = lower_counted(&native);
    let (off_s, _) = super::with_w3_med3_fract(false, || lower_counted(&native));
    assert_eq!(
        off_s.dxil, default_s.dxil,
        "w3_med3_fract=0 must produce bit-identical DXIL to unset default"
    );

    let (on_s, on_c) = super::with_w3_med3_fract(true, || lower_counted(&native));
    let before = census_count(&default_c, "total");
    let after = census_count(&on_c, "total");
    assert!(
        after + 7 <= before,
        "w3_med3_fract=1 must cut med3+bounded-fract bloat significantly: before={before}, after={after}"
    );
    // Legacy mul's 0.0 * NaN guard select must still be present (select >= 1).
    assert!(
        census_count(&on_c, "select") >= 1,
        "w3_med3_fract=1 must NOT strip v_mul_legacy_f32's 0 * NaN guard"
    );

    let cases = [
        // Case 0: v1=NaN -> med3=0.0, v8=fract(0.5)=0.5; v2=0.25 -> fract=0.25; mul_legacy(0.0, NaN)=+0.0 -> 0.75!
        [0x7FC0_0000, 0.25f32.to_bits(), 0.0f32.to_bits(), 0x7FC0_0000],
        // Case 1: v1=2.5 -> med3=1.0, v8=fract(-0.5)=0.5; v2=1.5 -> fract=0.5; mul_legacy(-0.0, Inf)=+0.0 -> 1.0!
        [2.5f32.to_bits(), 1.5f32.to_bits(), (-0.0f32).to_bits(), f32::INFINITY.to_bits()],
        // Case 2: v1=0.5+1e-7 -> v8=fract(-1e-7)<1.0 (proven-finite 2-op FMin!); v2=-1e-8 -> fract=0x3F7F_FFFF!
        [(0.5f32 + 1.0e-8_f32).to_bits(), (-1.0e-8_f32).to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits()],
        // Case 3: v1=0.5 -> v8=fract(0)=0; v2=-2^-25 -> fract(-2^-25) = 0x3F7F_FFFF (< 1.0)!
        [0.5f32.to_bits(), (-2.0_f32.powi(-25)).to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits()],
        // Case 4: v2 = NaN -> fract(NaN) MUST stay NaN (not swallowed to 0.99999994)!
        [0.5f32.to_bits(), f32::NAN.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits()],
        // Case 5: v2 = +Inf -> fract(+Inf) MUST stay NaN (not swallowed to 0.99999994)!
        [0.5f32.to_bits(), f32::INFINITY.to_bits(), 0.0f32.to_bits(), 0.0f32.to_bits()],
    ];
    let want = run_valu_on_hosts(&default_s, &cases);
    let got = run_valu_on_hosts(&on_s, &cases);
    assert_eq!(got.len(), want.len());
    for ((g_label, g_bits), (_, w_bits)) in got.iter().zip(&want) {
        if g_label.ends_with(":4") || g_label.ends_with(":5") {
            assert!(
                f32::from_bits(*g_bits).is_nan() && f32::from_bits(*w_bits).is_nan(),
                "{g_label}: fract(NaN/Inf) must propagate NaN, got {g_bits:#010x}"
            );
        } else {
            assert_eq!(g_bits, w_bits, "{g_label}: mismatch");
            if g_label.ends_with(":3") {
                assert_eq!(*g_bits, 0x3F7F_FFFF, "{g_label}: fract(-2^-25) must clamp to 0x3F7F_FFFF");
            }
        }
    }

    // Exclusion check on `w3_med3_fract`: RT container markers (`RayMiss` / `ScreenProbes_TraceRays`)
    // and `WIDE_SKIP_DEFAULT` keep exact baseline lowering.
    let (rt_off, _) = lower::with_container_rt(true, || {
        super::with_w3_med3_fract(false, || lower_counted(&native))
    });
    let (rt_on, _) = lower::with_container_rt(true, || {
        super::with_w3_med3_fract(true, || lower_counted(&native))
    });
    assert_eq!(
        rt_off.dxil, rt_on.dxil,
        "RT / RayMiss / ScreenProbes containers must be excluded from w3_med3_fract=1"
    );
}

#[test]
fn w3_finite_max_min_cuts_zero_sign_chains_and_excludes_rt_and_exact64() {
    const V_MIN_F32: u16 = 0x10F;
    const V_MAX_F32: u16 = 0x110;
    const V_MAX3_F32: u16 = 0x154;
    const ZERO: u16 = 128;

    // v5 = max(v1, 0.0); v6 = min(v2, v3); v0 = max3(v5, v6, v4)
    let mut body = Vec::new();
    body.extend_from_slice(&vop3(V_MAX_F32, 5, vgpr(1), ZERO, 0));
    body.extend_from_slice(&vop3(V_MIN_F32, 6, vgpr(2), vgpr(3), 0));
    body.extend_from_slice(&vop3(V_MAX3_F32, 0, vgpr(5), vgpr(6), vgpr(4)));

    let native = make_valu_native(&body);
    let (default_s, default_c) = lower_counted(&native);
    let (off_s, _) = super::with_w3_finite_max_min(false, || lower_counted(&native));
    assert_eq!(
        off_s.dxil, default_s.dxil,
        "w3_finite_max_min=0 must produce bit-identical DXIL to unset default"
    );

    let (on_s, on_c) = super::with_w3_finite_max_min(true, || lower_counted(&native));
    let before = census_count(&default_c, "total");
    let after = census_count(&on_c, "total");
    assert!(
        after + 23 <= before && census_count(&on_c, "select") == 0,
        "w3_finite_max_min=1 must eliminate all 4 zero-sign fixup chains: before={before}, after={after}"
    );

    let cases = [
        [(-2.0f32).to_bits(), 3.0f32.to_bits(), 1.5f32.to_bits(), 0.5f32.to_bits()],
        [0x7FC0_0000, (-1.0f32).to_bits(), 4.0f32.to_bits(), (-3.0f32).to_bits()],
        [2.25f32.to_bits(), 0x7FC0_0000, 0.5f32.to_bits(), 1.25f32.to_bits()],
    ];
    let want = run_valu_on_hosts(&default_s, &cases);
    let got = run_valu_on_hosts(&on_s, &cases);
    assert_eq!(got, want, "w3_finite_max_min=1 must match finite and NaN semantics");

    // Exclusion 1: SSR / WIDE_SKIP_DEFAULT / exact64 shaders stay untouched.
    let (skip_off, _) = lower::with_program("71883e40620a567a", || {
        super::with_w3_finite_max_min(false, || lower_counted(&native))
    });
    let (skip_on, _) = lower::with_program("71883e40620a567a", || {
        super::with_w3_finite_max_min(true, || lower_counted(&native))
    });
    assert_eq!(
        skip_off.dxil, skip_on.dxil,
        "SSR / exact64 skip-list shaders must keep exact zero-sign max/min lowering"
    );

    // Exclusion 2: BVH / RT shaders containing `image_bvh*_intersect_ray` stay untouched.
    let mut bvh_words = super::intersect_tests::program(true, super::intersect_tests::Descriptor::Table);
    let end = bvh_words.pop().unwrap();
    assert_eq!(end, S_ENDPGM);
    // Insert a `v_max_f32 v13, v13, 0.0` before store/endpgm: must NOT lose its sign chain!
    let tail_store = [bvh_words.pop().unwrap(), bvh_words.pop().unwrap()];
    bvh_words.extend_from_slice(&vop3(V_MAX_F32, 13, vgpr(13), ZERO, 0));
    bvh_words.push(tail_store[1]);
    bvh_words.push(tail_store[0]);
    bvh_words.push(S_ENDPGM);
    let bvh_native = super::intersect_tests::native(&bvh_words);
    let (bvh_off, _) = super::with_w3_finite_max_min(false, || lower_counted(&bvh_native));
    let (bvh_on, _) = super::with_w3_finite_max_min(true, || lower_counted(&bvh_native));
    assert_eq!(
        bvh_off.dxil, bvh_on.dxil,
        "BVH / RT shaders must be excluded from w3_finite_max_min=1"
    );
}

#[test]
fn w3_wide_loads_coalesces_scalar_raw_loads_root_global_loads_and_dynamic_cbvs() {
    const V_ADD_U32: u16 = 0x125;

    // Part A: 4 separate scalar `s_buffer_load_dword` at constant offsets 0, 4, 8, 12
    // + dynamic 16B-aligned CBV `s_buffer_load_dwordx4` (`s6 = s0 << 4`).
    let mut words = Vec::new();
    words.push(s_mov_b32(3, 0x80)); // s[2:3] = descriptor table at s2 (user_data 2)
    words.extend_from_slice(&s_load_dwordx4(8, 2, 0));   // SRV raw buffer at table+0 (slot 0)
    words.extend_from_slice(&s_load_dwordx4(12, 2, 32)); // CBV at table+32 (slot 1)
    words.extend_from_slice(&s_load_dwordx4(16, 2, 64)); // UAV raw buffer at table+64 (slot 2)
    // Four scalar 4-byte SRV loads at 0, 4, 8, 12 -> coalesced to 1 rawBufferLoad(mask=0xf)!
    for k in 0..4u8 {
        words.extend_from_slice(&s_buffer_load(0x08, 20 + k, 8, 125, u32::from(k) * 4));
    }
    // Dynamic 16-byte-aligned CBV load: s6 = s0 << 4; s_buffer_load_dwordx4 s[24:27], s[12:15], s6
    words.push(sop2(0x1e, 6, 0, 0x84));
    words.extend_from_slice(&s_buffer_load(0x0a, 24, 12, 6, 0));
    // Global root SRV `global_load_dwordx4 v[1:4], v1, s[4:5]` (`s[4:5]` = root SRV at user_data 2..3)
    words.push(vop1(0x001, 1, 0x80)); // v1 = 0
    words.extend_from_slice(&[0xDC38_8000, 0x0104_0001]); // global_load_dwordx4 v[1:4], v1, s[4:5]

    // Sum all 12 loaded dwords into v0 and store to UAV.
    words.push(vop1(0x001, 0, sgpr(20)));
    for s in [21u8, 22, 23, 24, 25, 26, 27] {
        words.extend_from_slice(&vop3(V_ADD_U32, 0, vgpr(0), sgpr(s), 0));
    }
    for v in [1u8, 2, 3, 4] {
        words.extend_from_slice(&vop3(V_ADD_U32, 0, vgpr(0), vgpr(v), 0));
    }
    words.extend_from_slice(&buffer_store_dword(0, 16, 0));
    words.push(S_ENDPGM);

    let native = NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 2,
                slot: 1,
            },
            RootParam {
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 4,
                slot: 2,
            },
        ],
        used: vec![
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 2,
                slot: 1,
            },
            UsedResource {
                kind: ResourceType::Cbv,
                root: RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 2,
                slot: 1,
            },
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 16,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 2,
                slot: 1,
            },
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Descriptor,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 1,
                dwords: 2,
                user_data: 4,
                slot: 2,
            },
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 6 << 1, // user SGPRs s0..s5 (s0=const, s2=table, s[4:5]=root SRV)
            threads: [1, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };

    let (default_s, default_c) = lower_counted(&native);
    let (off_s, _) = super::with_w3_wide_loads(false, || lower_counted(&native));
    assert_eq!(
        off_s.dxil, default_s.dxil,
        "w3_wide_loads=0 must produce bit-identical DXIL to unset default"
    );

    let (on_s, on_c) = super::with_w3_wide_loads(true, || lower_counted(&native));
    let total_before = census_count(&default_c, "total");
    let total_after = census_count(&on_c, "total");
    let mem_before = census_count(&default_c, "buffer_load") + census_count(&default_c, "cbuffer_load");
    let mem_after = census_count(&on_c, "buffer_load") + census_count(&on_c, "cbuffer_load");
    let sel_before = census_count(&default_c, "select");
    let sel_after = census_count(&on_c, "select");

    assert!(
        mem_after + 6 <= mem_before,
        "w3_wide_loads=1 must coalesce 4 scalar SRV loads + 4 global root loads + 4 CBV loads: mem_before={mem_before}, mem_after={mem_after}"
    );
    assert!(
        sel_after + 12 <= sel_before && total_after + 25 <= total_before,
        "w3_wide_loads=1 must drop dynamic 16B CBV select chains and total ops: before={total_before} (sel={sel_before}), after={total_after} (sel={sel_after})"
    );

    // End-to-end GPU + WARP parity check across row 0 and row 1 of the CBV.
    let _one = super::valu_tests::ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let srv_data = [10u32, 20, 30, 40];
    let cbv_data = [100u32, 200, 300, 400, 1000, 2000, 3000, 4000];
    let root_srv_data = [1u32, 2, 3, 4];
    for (_, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = Host::new(warp) else {
            continue;
        };
        let (r_off, p_off) = host.compute_pipeline(&default_s).expect("off pipeline");
        let (r_on, p_on) = host.compute_pipeline(&on_s).expect("on pipeline");
        for (row, want_cbv_sum) in [(0u32, 1000u32), (1u32, 10_000u32)] {
            let run_one = |shader: &HostShader, root, pso| {
                let srv_idx = shader
                    .root_srvs
                    .iter()
                    .position(|&s| s == 2)
                    .expect("root SRV slot 2 bound");
                let root_srv_param = (1 + shader.root_cbvs.len() + srv_idx) as u32;
                let mut ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => row,
                        (RootType::Table, 1) => 0,
                        other => panic!("unexpected user data {other:?}"),
                    };
                }
                host.dispatch(
                    root,
                    pso,
                    &Dispatch {
                        roots: vec![
                            (0, Root::Constants(ud)),
                            (
                                root_srv_param,
                                Root::View {
                                    srv: true,
                                    data: root_srv_data.to_vec(),
                                },
                            ),
                        ],
                        views: &[
                            View::RawRange {
                                data: &srv_data,
                                first: 0,
                                count: 4,
                                uav: false,
                            },
                            View::Cbv(&cbv_data),
                            View::RawUav(1),
                        ],
                        samplers: &[],
                        groups: [1, 1, 1],
                    },
                )
                .expect("dispatch")[0][0]
            };
            let got_off = run_one(&default_s, &r_off, &p_off);
            let got_on = run_one(&on_s, &r_on, &p_on);
            let expected = (10 + 20 + 30 + 40) + want_cbv_sum + (1 + 2 + 3 + 4);
            assert_eq!(got_off, expected);
            assert_eq!(got_on, expected);
        }
    }

    // Safety check ([DEFECT-S3]):
    // 1) Scalar rawBufferLoads straddling a 16-byte boundary (`12, 16, 20, 24`) must NOT merge
    //    `12` (row 0) with `16, 20, 24` (row 1); `16, 20, 24` merge within row 1 only.
    // 2) Out-of-bounds constant CBV loads (`offset = 65536`, row `4096 >= 4096`) must fold to `0`
    //    and pass `dxil.dll` validation without `CBuffer access out of bound`.
    let mut edge_words = Vec::new();
    edge_words.push(s_mov_b32(3, 0x80));
    edge_words.extend_from_slice(&s_load_dwordx4(8, 2, 0));   // SRV raw buffer
    edge_words.extend_from_slice(&s_load_dwordx4(12, 2, 32)); // CBV
    edge_words.extend_from_slice(&s_load_dwordx4(16, 2, 64)); // UAV raw buffer
    for (idx, byte_off) in [12u32, 16, 20, 24].into_iter().enumerate() {
        edge_words.extend_from_slice(&s_buffer_load(0x08, 20 + idx as u8, 8, 125, byte_off));
    }
    // Constant OOB CBV load at 65536 (`0x10000`) via SGPR `s6 = 1 << 16`:
    edge_words.push(sop2(0x1e, 6, 0x81, 0x90)); // s6 = 1 << 16 = 65536
    edge_words.extend_from_slice(&s_buffer_load(0x0a, 24, 12, 6, 0));
    edge_words.push(vop1(0x001, 0, sgpr(20)));
    for s in [21u8, 22, 23, 24, 25, 26, 27] {
        edge_words.extend_from_slice(&vop3(V_ADD_U32, 0, vgpr(0), sgpr(s), 0));
    }
    edge_words.extend_from_slice(&buffer_store_dword(0, 16, 0));
    edge_words.push(S_ENDPGM);

    let mut edge_native = native.clone();
    edge_native.used.truncate(3);
    edge_native.layout.truncate(2);
    edge_native.code = edge_words.iter().flat_map(|w| w.to_le_bytes()).collect();
    let (edge_on, edge_c) = super::with_w3_wide_loads(true, || lower_counted(&edge_native));
    // Validated by `lower_counted` -> `validate::validate(&shader.dxil).expect(...)`!
    assert!(!edge_on.dxil.is_empty());
    // Row 0 (`12`) stays separate from Row 1 (`16, 20, 24`), so 2 rawBufferLoads remain and OOB CBV folds to 0.
    assert_eq!(
        census_count(&edge_c, "buffer_load"),
        2,
        "loads at 12 and 16..24 must not coalesce across a 16-byte row boundary"
    );
    assert_eq!(
        census_count(&edge_c, "cbuffer_load"),
        1,
        "constant OOB CBV load at 65536 must fold to 0 (leaving only the 1 entry user_data cbufferLoadLegacy)"
    );
}
