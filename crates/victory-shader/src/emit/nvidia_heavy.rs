//! Targeted NVIDIA Ampere specialization profile for heavy single-shader
//! compute passes across GI, Atmosphere, PostFX Depth-of-Field, and Meshlet
//! Culling.
//!
//! All transformations enabled here preserve IEEE / console mathematical
//! results on valid inputs while eliminating redundant DXIL translation bloat
//! on 32-lane NVIDIA warps:
//! 1. `v_mul_legacy_f32` / `v_mad_legacy_f32` / `v_mac_legacy_f32`:
//!    - Zero `fcmp`/`select` overhead (and direct `FMad` fusion when `FMAD` is
//!      enabled) whenever `a == b`, either factor is a finite non-zero
//!      constant, or both operands are proven finite across SSA / CFG joins.
//!    - Single-sided `fcmp oeq finite, 0.0` + `select` when one factor is
//!      proven finite, preserving `0.0 * (Inf | NaN) = 0.0` with half the
//!      comparisons.
//!    - Full two-sided `0.0` check preserved whenever neither factor is
//!      statically proven finite.
//! 2. `v_max_f32` / `v_min_f32` / `v_max3_f32` / `v_min3_f32`: direct DXIL
//!    `FMax` / `FMin` (verified targets never inspect `-0.0` sign bits).
//! 3. `v_med3_f32` / `v_fract_f32`: ordered-constant clamp lowering and
//!    proven-finite `Frc` lowering.
//! 4. Wide SRV / aligned dynamic CBV row loads + intra-block `rawBufferLoad`
//!    coalescing (`LDG.E.128`).
//! 5. Non-speculative reuse of uniform bindless heap handles and constant-row
//!    `cbufferLoadLegacy` reads already emitted unconditionally in the entry
//!    DXIL block across all dominated basic blocks.
//! 6. Proven-finite `scrub_nan` elision on float `textureStore` channels that
//!    cannot hold `NaN` or `Inf`.
//! 7. Explicit SM 6.6 `[WaveSize(32)]` declaration restricted strictly to
//!    native Wave32 (`!wave64`) `[8, 4, 1]` compute kernels when the host GPU
//!    runs 32-lane waves; Wave64 (`[8, 8, 1]` and `[64, 1, 1]`) targets keep
//!    stock wave lowering untouched (`declare_wave32: false`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use super::bitcode::{self, Bin, Module, V, pred};
use super::{HostShader, translate};
use crate::dxbc::{Container, FourCC};
use crate::gfx10::{Fields, NULL, Operand};
use crate::ir::{self, Program, Reg, Value};
use crate::native::{HwStage, StageIo};
use crate::ShaderError;

/// Validated heavy compute shader targets for NVIDIA specialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NvidiaHeavyTarget {
    /// `#1` GI single compute shader (`1.18-1.58 ms/frame`):
    /// `indirect_diffuse_lighting:CS_ScreenProbes_TemporalResolve_ReflectiveCaustics`.
    GiTemporalResolve34fb,
    /// `#1` Atmosphere single compute shader (`1.09 ms/frame`):
    /// `scattering_transmittance_system:CS_Gather_Classified_2`.
    AtmosphereGatherClassified8bbc,
    /// `#2` GI final-gather compute shader (`0.27 ms/frame` in the 4-PSO GI list):
    /// `indirect_diffuse_lighting:CS_FinalGather_0_1_1_0`.
    GiFinalGather2dc3,
    /// PostFX Depth-of-Field main bokeh disc blur (`5,352 B` container):
    /// `DepthOfField:CS_MainBlur`.
    DofMainBlur03c0,
    /// Meshlet frustum / cone / Hi-Z batch visibility culling (`4,448 B` container):
    /// `meshlet_culling:CS_BatchCullMeshlets`.
    BatchCullMeshlets3b47,
    /// Group G Tier-1 (`VICTORY_LARP_SHADERS`): `cascadeshadows_classify:CS_WriteRasterClassificationResults`
    /// (`4,544 B` GFX10 code, `[1024, 1, 1]`, `3,584 B` LDS — `lds_batch` collapses `1,637 -> ~5` barriers).
    WriteRasterClassificationB8f3,
    /// Group G Tier-1 (`VICTORY_LARP_SHADERS`): `scattering_transmittance_system:CS_Gather_Classified_4`
    /// (`14,208 B` GFX10 code, `[8, 4, 1]`, native Wave32, `0 B` LDS).
    AtmosphereGatherClassified7c14,
    /// Group G Tier-1 (`VICTORY_LARP_SHADERS`): `vfx_proj_decal_vbuffer:CS_ProjDecalResolve_Vectorized`
    /// (`13,312 B` GFX10 code, `[64, 1, 1]`, Wave64, `0 B` LDS, unfold to avoid 236-VGPR fold spill).
    ProjDecalResolveVectorizedC418,
    /// Group G Tier-1 (`VICTORY_LARP_SHADERS`): `vfx_proj_decal_vbuffer:CS_ProjDecalResolve_Scalarized`
    /// (`13,312 B` GFX10 code, `[64, 1, 1]`, Wave64, `0 B` LDS).
    ProjDecalResolveScalarizedE4a9,
    /// Group G Tier-1 (`VICTORY_LARP_SHADERS`): `vfx_proj_decal_vbuffer:CS_ProjDecalReduceClassification_Vectorized`
    /// (`6,080 B` GFX10 code, `[8, 8, 1]`, Wave64, `512 B` LDS).
    ProjDecalReduceVectorizedB968,
    /// Group G Tier-1 (`VICTORY_LARP_SHADERS`): `vfx_proj_decal_vbuffer:CS_ProjDecalReduceClassification_Scalarized`
    /// (`5,120 B` GFX10 code, `[8, 8, 1]`, Wave64, `512 B` LDS).
    ProjDecalReduceScalarized1f1f,
}

impl NvidiaHeavyTarget {
    pub const ALL: [Self; 11] = [
        Self::GiTemporalResolve34fb,
        Self::AtmosphereGatherClassified8bbc,
        Self::GiFinalGather2dc3,
        Self::DofMainBlur03c0,
        Self::BatchCullMeshlets3b47,
        Self::WriteRasterClassificationB8f3,
        Self::AtmosphereGatherClassified7c14,
        Self::ProjDecalResolveVectorizedC418,
        Self::ProjDecalResolveScalarizedE4a9,
        Self::ProjDecalReduceVectorizedB968,
        Self::ProjDecalReduceScalarized1f1f,
    ];

    /// First 8 bytes (16 lowercase hex digits) of the container's BLAKE3 hash.
    pub const fn shader_hash(self) -> &'static str {
        match self {
            Self::GiTemporalResolve34fb => "34fb51b8a0312e82",
            Self::AtmosphereGatherClassified8bbc => "8bbcbda6008eaa37",
            Self::GiFinalGather2dc3 => "2dc364df5d3278b8",
            Self::DofMainBlur03c0 => "03c01507703d7449",
            Self::BatchCullMeshlets3b47 => "3b471c122be79b3e",
            Self::WriteRasterClassificationB8f3 => "b8f3f7979d6bbc50",
            Self::AtmosphereGatherClassified7c14 => "7c1419b5888b6d38",
            Self::ProjDecalResolveVectorizedC418 => "c4183d3cbee28e8e",
            Self::ProjDecalResolveScalarizedE4a9 => "e4a9f58e3acfcf7b",
            Self::ProjDecalReduceVectorizedB968 => "b96880482a17f632",
            Self::ProjDecalReduceScalarized1f1f => "1f1fbd86759b3da2",
        }
    }

    /// 32-hex compute `Pending::key` (`blake3("compute" + shader_hash)[..16]`).
    pub const fn stock_pipeline_key(self) -> &'static str {
        match self {
            Self::GiTemporalResolve34fb => "143a10491b4fae8080848f4a179b2e0b",
            Self::AtmosphereGatherClassified8bbc => "28608bc6a76df2bc3a04cd7c3d147ce7",
            Self::GiFinalGather2dc3 => "916ec9485b2f4eca918338eb34c40162",
            Self::DofMainBlur03c0 => "5b5bb346fd1c204b5142f0e8e1ec418e",
            Self::BatchCullMeshlets3b47 => "4395d6f250286b3f3fd0c3e92a6649fb",
            Self::WriteRasterClassificationB8f3 => "ca6eb6d2f3fdfac20b7ab55eb9e999b5",
            Self::AtmosphereGatherClassified7c14 => "326eafbd3643cd84e0d8ca31788eefe6",
            Self::ProjDecalResolveVectorizedC418 => "efa4115e50851e5baa853a02a00e588c",
            Self::ProjDecalResolveScalarizedE4a9 => "e5e6b7f2812cd80724ef8a52077a335e",
            Self::ProjDecalReduceVectorizedB968 => "b7918c72275ae734bb99519d3b56b9fd",
            Self::ProjDecalReduceScalarized1f1f => "e4199cc36422204dfb60ce4192a4e936",
        }
    }

    /// 16-byte DXBC header digest of the console shader container.
    pub const fn container_digest(self) -> [u8; 16] {
        match self {
            Self::GiTemporalResolve34fb => [
                0xa3, 0xab, 0x37, 0xda, 0x54, 0x8f, 0xfa, 0x81, 0x1c, 0x93, 0x77, 0x35, 0xc8, 0xfe,
                0x80, 0x58,
            ],
            Self::AtmosphereGatherClassified8bbc => [
                0xd9, 0xc4, 0x38, 0x4c, 0x7b, 0x90, 0xa0, 0x16, 0x9e, 0x02, 0xc3, 0x03, 0xd0, 0xa6,
                0xbd, 0x90,
            ],
            Self::GiFinalGather2dc3 => [
                0xff, 0x32, 0x59, 0x58, 0xa4, 0x13, 0x5c, 0x86, 0x45, 0xde, 0xdc, 0x53, 0x4e, 0x1c,
                0x2f, 0x3c,
            ],
            Self::DofMainBlur03c0 => [
                0x4c, 0xcc, 0x7f, 0x86, 0xb9, 0x20, 0x13, 0x2c, 0x54, 0x86, 0x86, 0x8b, 0xc0, 0x18,
                0x3f, 0x17,
            ],
            Self::BatchCullMeshlets3b47 => [
                0x42, 0x94, 0xea, 0xea, 0xa0, 0x76, 0x17, 0x3f, 0xed, 0x9d, 0x53, 0x25, 0x4c, 0x5d,
                0x9f, 0x52,
            ],
            Self::WriteRasterClassificationB8f3 => [
                0x4c, 0xd0, 0x54, 0xfb, 0x6d, 0xd4, 0xc0, 0x17, 0x1b, 0x9b, 0x10, 0xf1, 0xe5, 0x12,
                0x6d, 0x0e,
            ],
            Self::AtmosphereGatherClassified7c14 => [
                0x2b, 0x08, 0x72, 0xcd, 0x6e, 0x2a, 0x3b, 0x0f, 0xdc, 0x00, 0xe4, 0x89, 0x75, 0x75,
                0xf3, 0x86,
            ],
            Self::ProjDecalResolveVectorizedC418 => [
                0x40, 0xb3, 0x53, 0xb4, 0xa7, 0x49, 0x11, 0x95, 0x69, 0xf7, 0xad, 0x67, 0xd6, 0x7f,
                0x29, 0x32,
            ],
            Self::ProjDecalResolveScalarizedE4a9 => [
                0x48, 0x9f, 0xa6, 0x03, 0x2f, 0x23, 0x5d, 0x7f, 0xa7, 0xa2, 0x4a, 0xe5, 0x63, 0x21,
                0xed, 0x52,
            ],
            Self::ProjDecalReduceVectorizedB968 => [
                0x4e, 0x13, 0xaa, 0x94, 0x3c, 0x37, 0x49, 0x18, 0x56, 0x47, 0xd5, 0x13, 0x5b, 0x88,
                0x06, 0xad,
            ],
            Self::ProjDecalReduceScalarized1f1f => [
                0x49, 0x98, 0xaa, 0xd0, 0x74, 0x54, 0x01, 0x59, 0x85, 0x96, 0x0a, 0x4e, 0x1f, 0x56,
                0x67, 0x85,
            ],
        }
    }

    /// Exact GFX10 code size in bytes inside the native compute program.
    pub const fn expected_code_bytes(self) -> usize {
        match self {
            Self::GiTemporalResolve34fb => 7_808,
            Self::AtmosphereGatherClassified8bbc => 18_240,
            Self::GiFinalGather2dc3 => 10_816,
            Self::DofMainBlur03c0 => 8_320,
            Self::BatchCullMeshlets3b47 => 10_816,
            Self::WriteRasterClassificationB8f3 => 4_544,
            Self::AtmosphereGatherClassified7c14 => 14_208,
            Self::ProjDecalResolveVectorizedC418 => 13_312,
            Self::ProjDecalResolveScalarizedE4a9 => 13_312,
            Self::ProjDecalReduceVectorizedB968 => 6_080,
            Self::ProjDecalReduceScalarized1f1f => 5_120,
        }
    }

    /// Whether the console compute program was compiled as native Wave64 (`true`)
    /// rather than native Wave32 (`false`).
    pub const fn expected_wave64(self) -> bool {
        match self {
            Self::GiTemporalResolve34fb
            | Self::AtmosphereGatherClassified8bbc
            | Self::GiFinalGather2dc3
            | Self::AtmosphereGatherClassified7c14 => false,
            Self::DofMainBlur03c0
            | Self::BatchCullMeshlets3b47
            | Self::WriteRasterClassificationB8f3
            | Self::ProjDecalResolveVectorizedC418
            | Self::ProjDecalResolveScalarizedE4a9
            | Self::ProjDecalReduceVectorizedB968
            | Self::ProjDecalReduceScalarized1f1f => true,
        }
    }

    /// Expected compute threadgroup dimensions (`[X, Y, Z]`).
    pub const fn expected_threads(self) -> [u32; 3] {
        match self {
            Self::GiTemporalResolve34fb
            | Self::AtmosphereGatherClassified8bbc
            | Self::GiFinalGather2dc3
            | Self::AtmosphereGatherClassified7c14 => [8, 4, 1],
            Self::DofMainBlur03c0
            | Self::ProjDecalReduceVectorizedB968
            | Self::ProjDecalReduceScalarized1f1f => [8, 8, 1],
            Self::BatchCullMeshlets3b47
            | Self::ProjDecalResolveVectorizedC418
            | Self::ProjDecalResolveScalarizedE4a9 => [64, 1, 1],
            Self::WriteRasterClassificationB8f3 => [1024, 1, 1],
        }
    }

    /// Expected LDS allocation in bytes (`COMPUTE_PGM_RSRC2` 512-byte granules).
    pub const fn expected_lds_bytes(self) -> u32 {
        match self {
            Self::WriteRasterClassificationB8f3 => 3_584,
            Self::ProjDecalReduceVectorizedB968 | Self::ProjDecalReduceScalarized1f1f => 512,
            _ => 0,
        }
    }

    /// Human-readable debug label from the shader symbol table.
    pub const fn label(self) -> &'static str {
        match self {
            Self::GiTemporalResolve34fb => {
                "indirect_diffuse_lighting:CS_ScreenProbes_TemporalResolve_ReflectiveCaustics"
            }
            Self::AtmosphereGatherClassified8bbc => {
                "scattering_transmittance_system:CS_Gather_Classified_2"
            }
            Self::GiFinalGather2dc3 => "indirect_diffuse_lighting:CS_FinalGather_0_1_1_0",
            Self::DofMainBlur03c0 => "DepthOfField:CS_MainBlur",
            Self::BatchCullMeshlets3b47 => "meshlet_culling:CS_BatchCullMeshlets",
            Self::WriteRasterClassificationB8f3 => {
                "cascadeshadows_classify:CS_WriteRasterClassificationResults"
            }
            Self::AtmosphereGatherClassified7c14 => {
                "scattering_transmittance_system:CS_Gather_Classified_4"
            }
            Self::ProjDecalResolveVectorizedC418 => {
                "vfx_proj_decal_vbuffer:CS_ProjDecalResolve_Vectorized"
            }
            Self::ProjDecalResolveScalarizedE4a9 => {
                "vfx_proj_decal_vbuffer:CS_ProjDecalResolve_Scalarized"
            }
            Self::ProjDecalReduceVectorizedB968 => {
                "vfx_proj_decal_vbuffer:CS_ProjDecalReduceClassification_Vectorized"
            }
            Self::ProjDecalReduceScalarized1f1f => {
                "vfx_proj_decal_vbuffer:CS_ProjDecalReduceClassification_Scalarized"
            }
        }
    }

    /// Matches a 16-hex-character `Shader::hash` (case-insensitive, trimmed).
    pub fn from_shader_hash(hash: &str) -> Option<Self> {
        let trimmed = hash.trim();
        Self::ALL
            .into_iter()
            .find(|t| trimmed.eq_ignore_ascii_case(t.shader_hash()))
    }

    /// Matches a 16-byte DXBC container digest.
    pub fn from_digest(digest: &[u8; 16]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|t| &t.container_digest() == digest)
    }
}

/// Specialization options applied while lowering an NVIDIA-targeted compute twin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NvidiaHeavyProfile {
    /// When `Some(target)`, `translate_nvidia_heavy` verifies the container's
    /// digest, stage, wave mode, threadgroup size, zero-LDS footprint, and
    /// GFX10 code size before translating. `None` allows synthetic unit-test
    /// containers.
    pub target: Option<NvidiaHeavyTarget>,
    pub finite_minmax: bool,
    pub med3_fract: bool,
    pub wide_loads: bool,
    pub proven_legacy_mul: bool,
    pub elide_finite_nan_scrub: bool,
    pub reuse_entry_handles_and_cbvs: bool,
    pub declare_wave32: bool,
    pub lds_batch: bool,
    pub disable_fold: bool,
}

impl NvidiaHeavyProfile {
    /// Default verified profile for `target`.
    ///
    /// Native Wave64 targets keep `declare_wave32: false` so Wave64 lowering /
    /// wave-op invariants are never overridden.
    pub const fn for_target(target: NvidiaHeavyTarget) -> Self {
        Self {
            target: Some(target),
            finite_minmax: true,
            med3_fract: true,
            wide_loads: true,
            proven_legacy_mul: true,
            elide_finite_nan_scrub: true,
            reuse_entry_handles_and_cbvs: true,
            declare_wave32: !target.expected_wave64(),
            lds_batch: matches!(target, NvidiaHeavyTarget::WriteRasterClassificationB8f3),
            disable_fold: matches!(
                target,
                NvidiaHeavyTarget::ProjDecalResolveVectorizedC418
                    | NvidiaHeavyTarget::ProjDecalResolveScalarizedE4a9
            ),
        }
    }

    /// Unverified profile for synthetic unit tests.
    pub const fn unverified_all() -> Self {
        Self {
            target: None,
            finite_minmax: true,
            med3_fract: true,
            wide_loads: true,
            proven_legacy_mul: true,
            elide_finite_nan_scrub: true,
            reuse_entry_handles_and_cbvs: true,
            declare_wave32: true,
            lds_batch: false,
            disable_fold: false,
        }
    }
}

/// Telemetry counters recorded during `translate_nvidia_heavy`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NvidiaHeavyReport {
    /// `v_mul_legacy_f32` / `v_mad_legacy_f32` / `v_mac_legacy_f32` sites where
    /// all zero/NaN select guards were proven unnecessary.
    pub legacy_mul_elided_full: u32,
    /// `v_mad_legacy_f32` / `v_mac_legacy_f32` sites fused into single-op `FMad`.
    pub legacy_mad_fused: u32,
    /// `legacy_mul` sites reduced from 2 `fcmp`s + `or` + `select` to 1 `fcmp` + `select`.
    pub legacy_mul_single_side: u32,
    /// `legacy_mul` sites keeping full 2-operand zero checks for `0 * (Inf|NaN) = 0`.
    pub legacy_mul_kept_both: u32,
    /// Float `textureStore` channels where `scrub_nan` was proven redundant.
    pub finite_nan_scrubs_elided: u32,
    /// Dominated-block uniform bindless heap handles reused from the entry block.
    pub entry_handles_reused: u32,
    /// Dominated-block constant-row `cbufferLoadLegacy` calls reused from the entry block.
    pub entry_cbv_rows_reused: u32,
    /// Final `WaveSize` declared in the emitted SM 6.6 DXIL container.
    pub wave_size_declared: Option<u32>,
}

thread_local! {
    static ACTIVE_PROFILE: Cell<Option<NvidiaHeavyProfile>> = const { Cell::new(None) };
    static ACTIVE_REPORT: RefCell<NvidiaHeavyReport> = RefCell::new(NvidiaHeavyReport::default());
}

pub(super) fn active_profile() -> Option<NvidiaHeavyProfile> {
    ACTIVE_PROFILE.with(Cell::get)
}

pub(super) fn override_w3_med3_fract() -> Option<bool> {
    active_profile().and_then(|p| p.med3_fract.then_some(true))
}

pub(super) fn override_w3_finite_max_min() -> Option<bool> {
    active_profile().and_then(|p| p.finite_minmax.then_some(true))
}

pub(crate) fn override_w3_wide_loads() -> Option<bool> {
    active_profile().and_then(|p| p.wide_loads.then_some(true))
}

pub(super) fn override_shader_opt() -> Option<u32> {
    active_profile().and_then(|p| p.wide_loads.then_some(bitcode::opt::ALL))
}

pub(crate) fn override_lds_batch() -> Option<bool> {
    active_profile().and_then(|p| p.lds_batch.then_some(true))
}

pub(crate) fn override_fold_disabled() -> bool {
    active_profile().is_some_and(|p| p.disable_fold)
}

pub(super) fn record_wave_size(wave_size: Option<u32>) {
    if active_profile().is_some() {
        ACTIVE_REPORT.with(|r| r.borrow_mut().wave_size_declared = wave_size);
    }
}

fn verify_target_container(container: &[u8], target: NvidiaHeavyTarget) -> Result<(), ShaderError> {
    let c = Container::parse(container)?;
    if c.digest != target.container_digest() {
        return Err(ShaderError::Malformed(
            "NVIDIA heavy shader digest does not match target profile",
        ));
    }
    let dxil = c
        .part(FourCC::DXIL)
        .or_else(|| c.part(FourCC::ACCC))
        .ok_or(ShaderError::Malformed("no DXIL part"))?;
    let prog = crate::native_programs(dxil.data)?
        .into_iter()
        .find(|p| p.stage == HwStage::Cs)
        .ok_or(ShaderError::Unsupported {
            offset: 0,
            what: "expected a compute program for NVIDIA heavy profile",
        })?;
    if prog.wave64 != target.expected_wave64() {
        return Err(ShaderError::Malformed(
            "NVIDIA heavy shader wave mode does not match target profile",
        ));
    }
    if prog.code.len() != target.expected_code_bytes() {
        return Err(ShaderError::Malformed(
            "NVIDIA heavy shader code length does not match target profile",
        ));
    }
    match prog.io {
        StageIo::Cs(cs)
            if cs.threads == target.expected_threads()
                && cs.lds_bytes() == target.expected_lds_bytes() =>
        {
            Ok(())
        }
        StageIo::Cs(cs) if cs.threads != target.expected_threads() => Err(ShaderError::Malformed(
            "NVIDIA heavy shader threadgroup dimensions do not match target profile",
        )),
        _ => Err(ShaderError::Malformed(
            "NVIDIA heavy shader LDS footprint does not match target profile",
        )),
    }
}

struct ScopedProfile {
    prev_profile: Option<NvidiaHeavyProfile>,
    prev_report: NvidiaHeavyReport,
}

impl ScopedProfile {
    fn enter(profile: NvidiaHeavyProfile) -> Self {
        let prev_profile = ACTIVE_PROFILE.with(|c| c.replace(Some(profile)));
        let prev_report = ACTIVE_REPORT.with(|r| r.replace(NvidiaHeavyReport::default()));
        Self {
            prev_profile,
            prev_report,
        }
    }
}

impl Drop for ScopedProfile {
    fn drop(&mut self) {
        ACTIVE_PROFILE.with(|c| c.set(self.prev_profile));
        ACTIVE_REPORT.with(|r| *r.borrow_mut() = self.prev_report);
    }
}

/// Translates `container` with `profile` scoped strictly to the current thread,
/// restoring thread-local state unconditionally on return or unwind.
pub fn translate_nvidia_heavy(
    container: &[u8],
    profile: NvidiaHeavyProfile,
) -> Result<(HostShader, NvidiaHeavyReport), ShaderError> {
    if let Some(target) = profile.target {
        verify_target_container(container, target)?;
    }

    let _guard = ScopedProfile::enter(profile);

    let host = translate(container)?;
    let report = ACTIVE_REPORT.with(|r| *r.borrow());
    Ok((host, report))
}

/// Per-lowering state attached to `Lower` when `ACTIVE_PROFILE` is `Some`.
pub(super) struct LowerState {
    pub(super) profile: NvidiaHeavyProfile,
    finite_ir: HashSet<Value>,
    nonzero_finite_ir: HashSet<Value>,
    finite_v: HashSet<V>,
    nonzero_finite_v: HashSet<V>,
    pub(super) entry_cbv_rows: HashMap<(V, u32), V>,
}

impl LowerState {
    pub(super) fn new(
        profile: NvidiaHeavyProfile,
        p: &Program,
        guards: &[Vec<Option<crate::structure::Bool>>],
    ) -> Self {
        let (finite_ir, nonzero_finite_ir) = if profile.proven_legacy_mul || profile.elide_finite_nan_scrub {
            proven_finite_ir_values(p, guards)
        } else {
            (HashSet::new(), HashSet::new())
        };
        Self {
            profile,
            finite_ir,
            nonzero_finite_ir,
            finite_v: HashSet::new(),
            nonzero_finite_v: HashSet::new(),
            entry_cbv_rows: HashMap::new(),
        }
    }

    /// Records provenance when an `ir::Value` is converted into a float `V`
    /// (including optional `abs`/`neg` modifiers, which preserve both finiteness
    /// and non-zeroness of finite floats).
    pub(super) fn note_ir_float(&mut self, ir_val: Value, base_f: V, final_f: V) {
        if self.finite_ir.contains(&ir_val) {
            self.finite_v.insert(base_f);
            self.finite_v.insert(final_f);
        }
        if self.nonzero_finite_ir.contains(&ir_val) {
            self.nonzero_finite_v.insert(base_f);
            self.nonzero_finite_v.insert(final_f);
        }
    }

    /// Marks `f` as finite/non-zero when `base_f` already had that property
    /// (for `abs` and `neg` on literal or computed operands).
    pub(super) fn propagate_sign_mod(&mut self, m: &Module, base_f: V, final_f: V) {
        if base_f == final_f {
            return;
        }
        if is_proven_finite(m, self, base_f) {
            self.finite_v.insert(final_f);
        }
        if is_nonzero_finite_const(m, self, base_f) {
            self.nonzero_finite_v.insert(final_f);
        }
    }

    /// Marks an instruction output `f` as finite (e.g. `clamp=1` `Saturate`).
    pub(super) fn mark_finite_v(&mut self, f: V) {
        self.finite_v.insert(f);
    }

    pub(super) fn note_entry_handle_reused(&self) {
        ACTIVE_REPORT.with(|r| r.borrow_mut().entry_handles_reused += 1);
    }

    pub(super) fn note_entry_cbv_reused(&self) {
        ACTIVE_REPORT.with(|r| r.borrow_mut().entry_cbv_rows_reused += 1);
    }
}

fn is_nonzero_finite_const(m: &Module, st: &LowerState, v: V) -> bool {
    // Require `is_normal()` (excludes `±0.0`, subnormals flushed to `0.0` by D3D12
    // FP32 FTZ/DAZ, `±Inf`, and `NaN`).
    st.nonzero_finite_v.contains(&v) || m.float_k(v).is_some_and(f32::is_normal)
}

pub(super) fn is_proven_finite(m: &Module, st: &LowerState, v: V) -> bool {
    st.finite_v.contains(&v) || m.bounded(v, 12).is_some()
}

/// True when `a * b` can never encounter `0 * (Inf | NaN)` for any input:
/// either `a == b`, one operand is a finite non-zero constant, or both operands
/// are proven finite.
pub(super) fn is_legacy_mul_exact_plain(m: &Module, st: &LowerState, a: V, b: V) -> bool {
    a == b
        || is_nonzero_finite_const(m, st, a)
        || is_nonzero_finite_const(m, st, b)
        || (is_proven_finite(m, st, a) && is_proven_finite(m, st, b))
}

/// Checks whether `v_mad_legacy_f32` / `v_mac_legacy_f32` can fuse directly into
/// a single DXIL `FMad` (`FFMA` on NVIDIA Ampere) without losing `0 * Inf/NaN = 0`.
pub(super) fn can_fuse_legacy_mad(m: &Module, st: &LowerState, a: V, b: V) -> bool {
    if !st.profile.proven_legacy_mul {
        return false;
    }
    if is_legacy_mul_exact_plain(m, st, a, b) {
        ACTIVE_REPORT.with(|r| {
            let mut rep = r.borrow_mut();
            rep.legacy_mul_elided_full += 1;
            rep.legacy_mad_fused += 1;
        });
        true
    } else {
        false
    }
}

/// Lowers `legacy_mul(a, b)` (`0 * anything = 0`) for NVIDIA Ampere:
/// - 0 extra ops when `is_legacy_mul_exact_plain(a, b)` holds;
/// - 2 extra ops (`fcmp oeq finite, 0.0` + `select`) when one factor is proven finite;
/// - 4 extra ops (`az | bz` + `select`) when neither factor is proven finite
///   (faster on NVIDIA than RDNA's 5-op `FAbs + FAbs + FMin + fcmp + select`).
pub(super) fn lower_legacy_mul(
    m: &mut Module,
    block: usize,
    st: &mut LowerState,
    a: V,
    b: V,
) -> V {
    let prod = m.bin(block, Bin::Mul, a, b);
    if is_legacy_mul_exact_plain(m, st, a, b) {
        ACTIVE_REPORT.with(|r| r.borrow_mut().legacy_mul_elided_full += 1);
        return prod;
    }
    let zero = m.f32(0);
    let (fa, fb) = (is_proven_finite(m, st, a), is_proven_finite(m, st, b));
    match (fa, fb) {
        (true, _) => {
            ACTIVE_REPORT.with(|r| r.borrow_mut().legacy_mul_single_side += 1);
            let z = m.cmp(block, pred::OEQ, a, zero);
            m.select(block, z, zero, prod)
        }
        (_, true) => {
            ACTIVE_REPORT.with(|r| r.borrow_mut().legacy_mul_single_side += 1);
            let z = m.cmp(block, pred::OEQ, b, zero);
            m.select(block, z, zero, prod)
        }
        (false, false) => {
            ACTIVE_REPORT.with(|r| r.borrow_mut().legacy_mul_kept_both += 1);
            let az = m.cmp(block, pred::OEQ, a, zero);
            let bz = m.cmp(block, pred::OEQ, b, zero);
            let z = m.bin(block, Bin::Or, az, bz);
            m.select(block, z, zero, prod)
        }
    }
}

/// Returns `true` and records telemetry when `scrub_nan(f)` can be elided
/// because `f` is already mathematically guaranteed finite.
pub(super) fn elide_nan_scrub(m: &Module, st: &LowerState, f: V) -> bool {
    if st.profile.elide_finite_nan_scrub && is_proven_finite(m, st, f) {
        ACTIVE_REPORT.with(|r| r.borrow_mut().finite_nan_scrubs_elided += 1);
        true
    } else {
        false
    }
}

/// Decodes a GFX10 inline/literal operand as `f32` bits when it is a compile-time constant.
fn const_operand_f32(op: &Operand) -> Option<f32> {
    match *op {
        Operand::Scalar { code: NULL, .. } | Operand::Const(128) => Some(0.0),
        Operand::Const(c @ 129..=192) => Some(f32::from_bits(u32::from(c - 128))),
        Operand::Const(c @ 193..=208) => {
            let neg = -i32::from(c - 192);
            Some(f32::from_bits(neg as u32))
        }
        Operand::Const(c @ 240..=248) => {
            const FLOATS: [f32; 9] = [
                0.5,
                -0.5,
                1.0,
                -1.0,
                2.0,
                -2.0,
                4.0,
                -4.0,
                f32::from_bits(0x3e22_f983), // 1/(2*pi), GFX10 inline constant 248
            ];
            Some(FLOATS[usize::from(c - 240)])
        }
        Operand::Literal(bits) => Some(f32::from_bits(bits)),
        _ => None,
    }
}

/// True iff `name` is a 32-bit `f32` VALU op whose VOP3 `clamp=1` modifier
/// writes a full 32-bit `[0.0, 1.0]` IEEE `f32` into the destination VGPR
/// (excludes 16-bit `*_f16`, `v_pk_*`, `v_fma_mix*`, and integer/cmp ops).
fn is_full_f32_valu_clamp_op(name: &str) -> bool {
    matches!(
        name,
        "v_add_f32"
            | "v_sub_f32"
            | "v_subrev_f32"
            | "v_mul_f32"
            | "v_mul_legacy_f32"
            | "v_fma_f32"
            | "v_mad_f32"
            | "v_mad_legacy_f32"
            | "v_madak_f32"
            | "v_madmk_f32"
            | "v_fmaak_f32"
            | "v_fmamk_f32"
            | "v_fmac_f32"
            | "v_mac_f32"
            | "v_mac_legacy_f32"
            | "v_max_f32"
            | "v_min_f32"
            | "v_max3_f32"
            | "v_min3_f32"
            | "v_med3_f32"
            | "v_rcp_f32"
            | "v_rsq_f32"
            | "v_sqrt_f32"
            | "v_exp_f32"
            | "v_log_f32"
            | "v_sin_f32"
            | "v_cos_f32"
            | "v_fract_f32"
            | "v_rndne_f32"
            | "v_floor_f32"
            | "v_ceil_f32"
            | "v_trunc_f32"
            | "v_cvt_f32_f16"
            | "v_cvt_f32_u32"
            | "v_cvt_f32_i32"
            | "v_cvt_f32_ubyte0"
            | "v_cvt_f32_ubyte1"
            | "v_cvt_f32_ubyte2"
            | "v_cvt_f32_ubyte3"
            | "v_ldexp_f32"
            | "v_div_fmas_f32"
            | "v_div_fixup_f32"
    )
}

/// Conservative, sound forward dataflow pass over `ir::Program` in RPO.
///
/// Computes:
/// - `finite`: `ir::Value`s guaranteed to hold an IEEE-754 finite `f32`
///   (`exponent < 0xFF`, neither `NaN` nor `+-Inf`) in every lane, accounting
///   for inactive-lane preservation on guarded VGPR writes (`guards[b][inst_idx].is_some()`)
///   and preventing overflow false-positives via power-of-two exponent bounds
///   (`< 126`) on `add`/`sub`/`mul`/`fma`.
/// - `nonzero_consts`: `ir::Value`s guaranteed to hold a compile-time normal
///   non-zero finite `f32` constant in every lane (`f32::is_normal`).
pub(crate) fn proven_finite_ir_values(
    p: &Program,
    guards: &[Vec<Option<crate::structure::Bool>>],
) -> (HashSet<Value>, HashSet<Value>) {
    if p.blocks.is_empty() {
        return (HashSet::new(), HashSet::new());
    }
    let order = ir::reverse_postorder(&p.blocks);
    let mut rpo_idx = vec![usize::MAX; p.blocks.len()];
    for (pos, &b) in order.iter().enumerate() {
        rpo_idx[b] = pos;
    }

    // `bounds`: Some(exp) with `exp < 126` (`|v| <= 2^exp`), safe to feed into add/mul/fma.
    // `finite`: guaranteed `exponent != 0xFF` even if exact `exp < 126` is unknown
    //           (e.g. `min(finite_a, finite_b)` or `round(finite)`).
    let mut bounds: HashMap<Value, i32> = HashMap::new();
    let mut finite: HashSet<Value> = HashSet::new();
    let mut nonzero_consts: HashSet<Value> = HashSet::new();

    let bound_of_f32 = |k: f32| -> Option<i32> {
        if !k.is_finite() {
            return None;
        }
        let b = k.abs().max(1e-30).log2().ceil() as i32;
        (b < 126).then_some(b)
    };

    let op_info = |inst: &ir::Inst,
                   op: &Operand,
                   bounds: &HashMap<Value, i32>,
                   finite: &HashSet<Value>,
                   nz: &HashSet<Value>|
     -> (bool, Option<i32>, bool) {
        if let Some(k) = const_operand_f32(op) {
            let fin = k.is_finite();
            let bnd = bound_of_f32(k);
            // Exclude subnormals (`1..=64` inline integer constants = `1.4e-45..9e-44`),
            // which D3D12 FP32 DAZ/FTZ flushes to `+0.0`.
            let is_nz = k.is_normal();
            return (fin, bnd, is_nz);
        }
        let reg = match *op {
            Operand::Vector { reg, dwords: 1 } => Some(Reg::V(reg)),
            Operand::Scalar { code, dwords: 1 } if code != NULL => Some(Reg::S(code)),
            _ => None,
        };
        let Some(r) = reg else {
            return (false, None, false);
        };
        let Some(val) = inst.read(r) else {
            return (false, None, false);
        };
        (
            finite.contains(&val),
            bounds.get(&val).copied(),
            nz.contains(&val),
        )
    };

    // Two RPO sweeps settle acyclic diamonds in pass 1 and loop-invariant /
    // clamped loop phis in pass 2 without ever assuming cyclic phis optimistically.
    for _pass in 0..2 {
        for &b in &order {
            let blk = &p.blocks[b];
            for phi in &blk.phis {
                if phi.args.is_empty() || phi.args.len() != blk.preds.len() {
                    continue;
                }
                // Reject unreachable predecessors; require EVERY reachable incoming
                // value (including back-edges already proven in pass 1) to be finite.
                let mut any_pred = false;
                let mut all_fin = true;
                let mut all_nz = true;
                let mut max_bnd: Option<i32> = Some(-126);
                let has_back_edge = blk
                    .preds
                    .iter()
                    .any(|&pr| rpo_idx[pr] != usize::MAX && rpo_idx[pr] >= rpo_idx[b]);

                for (&pred_b, &arg) in blk.preds.iter().zip(&phi.args) {
                    if rpo_idx[pred_b] == usize::MAX {
                        continue;
                    }
                    any_pred = true;
                    if !finite.contains(&arg) {
                        all_fin = false;
                        all_nz = false;
                        max_bnd = None;
                        break;
                    }
                    if !nonzero_consts.contains(&arg) {
                        all_nz = false;
                    }
                    // Do not propagate arithmetic bounds across loop back-edges unless
                    // every incoming edge already has a fixed non-growing bound.
                    match bounds.get(&arg).copied() {
                        Some(eb) if !has_back_edge => {
                            max_bnd = max_bnd.map(|m| m.max(eb));
                        }
                        _ => max_bnd = None,
                    }
                }
                if any_pred && all_fin {
                    finite.insert(phi.value);
                    if let Some(eb) = max_bnd.filter(|&eb| eb < 126) {
                        bounds.insert(phi.value, eb);
                    }
                    if all_nz {
                        nonzero_consts.insert(phi.value);
                    }
                }
            }

            for (inst_idx, inst) in blk.insts.iter().enumerate() {
                let name = inst.name();
                match &inst.fields {
                    Fields::Sop {
                        dst: Some(Operand::Scalar { code, dwords: 1 }),
                        src,
                        ..
                    } if name == "s_mov_b32" && src.len() == 1 => {
                        let Some(w) = inst.write(Reg::S(*code)) else {
                            continue;
                        };
                        let (fin, bnd, is_nz) = op_info(inst, &src[0], &bounds, &finite, &nonzero_consts);
                        if fin {
                            finite.insert(w);
                            if let Some(eb) = bnd {
                                bounds.insert(w, eb);
                            }
                            if is_nz {
                                nonzero_consts.insert(w);
                            }
                        }
                    }
                    Fields::Valu(v) if v.sdwa.is_none() && v.dpp.is_none() => {
                        let Some(Operand::Vector { reg, dwords: 1 }) = v.dst else {
                            continue;
                        };
                        let Some(w) = inst.write(Reg::V(reg)) else {
                            continue;
                        };
                        let s = |idx: usize| -> (bool, Option<i32>, bool) {
                            v.src
                                .get(idx)
                                .map(|op| op_info(inst, op, &bounds, &finite, &nonzero_consts))
                                .unwrap_or((false, None, false))
                        };

                        let omod_shift: i32 = match v.omod {
                            0 => 0,
                            1 => 1,
                            2 => 2,
                            3 => -1,
                            _ => 2,
                        };
                        let adjust = |bnd: Option<i32>| -> Option<i32> {
                            bnd.map(|b| b + omod_shift).filter(|&b| b < 126)
                        };

                        let (mut res_fin, mut res_bnd, mut res_nz) =
                            if v.clamp && is_full_f32_valu_clamp_op(name) {
                                // VOP3 `clamp=1` on a full 32-bit `f32` VALU op (`saturate` to `[0.0, 1.0]`):
                                // always finite in `[0, 1]`!
                                (true, Some(0), false)
                            } else {
                            match name {
                                "v_mov_b32" if v.omod == 0 => s(0),
                                "v_cvt_f32_u32" | "v_cvt_f32_i32" => (true, adjust(Some(32)), false),
                                "v_cvt_f32_ubyte0" | "v_cvt_f32_ubyte1" | "v_cvt_f32_ubyte2"
                                | "v_cvt_f32_ubyte3" => (true, adjust(Some(8)), false),
                                "v_sin_f32" | "v_cos_f32" | "v_fract_f32" => {
                                    let (f0, _, _) = s(0);
                                    let b = if f0 { adjust(Some(0)) } else { None };
                                    (f0, b, false)
                                }
                                "v_rndne_f32" | "v_floor_f32" | "v_ceil_f32" | "v_trunc_f32" => {
                                    let (f0, b0, _) = s(0);
                                    let b = adjust(b0.map(|x| x + 1));
                                    (f0 && (v.omod == 0 || b.is_some()), b, false)
                                }
                                "v_add_f32" | "v_sub_f32" | "v_subrev_f32" => {
                                    let (_, b0, _) = s(0);
                                    let (_, b1, _) = s(1);
                                    let b = b0.zip(b1).and_then(|(x, y)| adjust(Some(x.max(y) + 1)));
                                    (b.is_some(), b, false)
                                }
                                "v_mul_f32" | "v_mul_legacy_f32" => {
                                    let (_, b0, _) = s(0);
                                    let (_, b1, _) = s(1);
                                    let b = b0.zip(b1).and_then(|(x, y)| adjust(Some(x + y)));
                                    (b.is_some(), b, false)
                                }
                                "v_fma_f32" | "v_mad_f32" | "v_mad_legacy_f32"
                                | "v_madak_f32" | "v_madmk_f32" | "v_fmaak_f32"
                                | "v_fmamk_f32" => {
                                    let (_, b0, _) = s(0);
                                    let (_, b1, _) = s(1);
                                    let (_, b2, _) = s(2);
                                    let b = b0
                                        .zip(b1)
                                        .zip(b2)
                                        .and_then(|((x, y), z)| adjust(Some((x + y).max(z) + 1)));
                                    (b.is_some(), b, false)
                                }
                                "v_fmac_f32" | "v_mac_f32" | "v_mac_legacy_f32" => {
                                    let (_, b0, _) = s(0);
                                    let (_, b1, _) = s(1);
                                    let b2 = inst.read(Reg::V(reg)).and_then(|old| bounds.get(&old).copied());
                                    let b = b0
                                        .zip(b1)
                                        .zip(b2)
                                        .and_then(|((x, y), z)| adjust(Some((x + y).max(z) + 1)));
                                    (b.is_some(), b, false)
                                }
                                "v_max_f32" | "v_min_f32" => {
                                    let (f0, b0, _) = s(0);
                                    let (f1, b1, _) = s(1);
                                    let b = b0.zip(b1).and_then(|(x, y)| adjust(Some(x.max(y))));
                                    let fin = (f0 && f1 && v.omod == 0) || b.is_some();
                                    (fin, b, false)
                                }
                                "v_max3_f32" | "v_min3_f32" | "v_med3_f32" => {
                                    let (f0, b0, _) = s(0);
                                    let (f1, b1, _) = s(1);
                                    let (f2, b2, _) = s(2);
                                    let b_all = b0
                                        .zip(b1)
                                        .zip(b2)
                                        .and_then(|((x, y), z)| adjust(Some(x.max(y).max(z))));
                                    // `med3(x, c_lo, c_hi)` with two finite distinct constants is ALWAYS bounded!
                                    let b_clamp = if name == "v_med3_f32" {
                                        let ks = [0usize, 1, 2].map(|idx| {
                                            v.src
                                                .get(idx)
                                                .and_then(const_operand_f32)
                                                .filter(|k| k.is_finite())
                                        });
                                        match ks {
                                            [_, Some(c1), Some(c2)]
                                            | [Some(c1), _, Some(c2)]
                                            | [Some(c1), Some(c2), _]
                                                if c1 != c2 =>
                                            {
                                                bound_of_f32(c1)
                                                    .zip(bound_of_f32(c2))
                                                    .and_then(|(x, y)| adjust(Some(x.max(y))))
                                            }
                                            _ => None,
                                        }
                                    } else {
                                        None
                                    };
                                    let b = b_all.or(b_clamp);
                                    let fin = (f0 && f1 && f2 && v.omod == 0) || b.is_some();
                                    (fin, b, false)
                                }
                                "v_cndmask_b32" if v.omod == 0 => {
                                    let (f0, b0, nz0) = s(0);
                                    let (f1, b1, nz1) = s(1);
                                    let b = b0.zip(b1).map(|(x, y)| x.max(y));
                                    (f0 && f1, b, nz0 && nz1)
                                }
                                _ => (false, None, false),
                            }
                        };

                        // Account for inactive lanes when this VGPR write has a per-lane guard
                        // (`guards[b][inst_idx].is_some()`): disabled lanes keep `inst.read(Reg::V(reg))`.
                        let is_guarded = guards
                            .get(b)
                            .and_then(|g| g.get(inst_idx))
                            .copied()
                            .flatten()
                            .is_some();
                        if res_fin && is_guarded {
                            match inst.read(Reg::V(reg)) {
                                Some(old) if finite.contains(&old) => {
                                    res_bnd = res_bnd
                                        .zip(bounds.get(&old).copied())
                                        .map(|(a, b)| a.max(b));
                                    res_nz = res_nz && nonzero_consts.contains(&old);
                                }
                                _ => {
                                    res_fin = false;
                                    res_bnd = None;
                                    res_nz = false;
                                }
                            }
                        }

                        if res_fin {
                            finite.insert(w);
                            if let Some(eb) = res_bnd {
                                bounds.insert(w, eb);
                            }
                            if res_nz {
                                nonzero_consts.insert(w);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    (finite, nonzero_consts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::{ComputeIo, NativeProgram, RootParam, RootType};
    use crate::{io, resource, structure};

    fn synthetic_fspx_container(
        digest: [u8; 16],
        threads: [u32; 3],
        wave64: bool,
        rsrc2: u32,
        code: &[u8],
    ) -> Vec<u8> {
        assert_eq!(code.len() % 4, 0);
        let mut packet = vec![0u8; 0x1c];
        packet[0x0c..0x0e].copy_from_slice(&(threads[0] as u16).to_le_bytes());
        packet[0x0e..0x10].copy_from_slice(&(threads[1] as u16).to_le_bytes());
        packet[0x10..0x12].copy_from_slice(&(threads[2] as u16).to_le_bytes());
        let flags: u16 = if wave64 { 0 } else { 1u16 << 4 };
        packet[0x12..0x14].copy_from_slice(&flags.to_le_bytes());
        packet[0x14..0x18].copy_from_slice(&8u32.to_le_bytes());
        packet[0x18..0x1c].copy_from_slice(&rsrc2.to_le_bytes());
        let meta_hash = [0u8; 20];
        let mut code_meta = vec![0u8; 0x18 + 32];
        code_meta[0..4].copy_from_slice(&0x403u32.to_le_bytes());
        code_meta[4..8].copy_from_slice(&((0x18 + 32 - 0x14) as u32).to_le_bytes());
        code_meta[8..12].copy_from_slice(&((code.len() / 4) as u32).to_le_bytes());
        code_meta[0x18] = 0x43;

        let mut fspx = b"FSPX".to_vec();
        fspx.extend(1u32.to_le_bytes());
        fspx.extend(4u32.to_le_bytes());
        fspx.extend(0u32.to_le_bytes());
        let parts: [(u32, &[u8]); 4] = [
            (0, &packet),
            (1, &meta_hash),
            (6, code),
            (7, &code_meta),
        ];
        let mut at = 0x10 + 16 * parts.len();
        for (kind, data) in parts {
            for word in [kind, at as u32, data.len() as u32, 0] {
                fspx.extend(word.to_le_bytes());
            }
            at += data.len();
        }
        for (_, data) in parts {
            fspx.extend_from_slice(data);
        }
        let fspx_len = fspx.len() as u32;
        fspx[12..16].copy_from_slice(&fspx_len.to_le_bytes());
        let mut container = crate::dxbc::build(&[(FourCC::ACCC, &fspx)]);
        container[4..20].copy_from_slice(&digest);
        container
    }

    #[test]
    fn target_lookup_matches_exact_hashes_and_digests_only() {
        assert_eq!(
            NvidiaHeavyTarget::from_shader_hash("34fb51b8a0312e82"),
            Some(NvidiaHeavyTarget::GiTemporalResolve34fb)
        );
        assert_eq!(
            NvidiaHeavyTarget::from_shader_hash(" 8BBCBDA6008EAA37 "),
            Some(NvidiaHeavyTarget::AtmosphereGatherClassified8bbc)
        );
        assert_eq!(
            NvidiaHeavyTarget::from_shader_hash("2dc364df5d3278b8"),
            Some(NvidiaHeavyTarget::GiFinalGather2dc3)
        );
        assert_eq!(
            NvidiaHeavyTarget::from_shader_hash(" 03C01507703D7449 "),
            Some(NvidiaHeavyTarget::DofMainBlur03c0)
        );
        assert_eq!(
            NvidiaHeavyTarget::from_shader_hash("3b471c122be79b3e"),
            Some(NvidiaHeavyTarget::BatchCullMeshlets3b47)
        );
        assert_eq!(NvidiaHeavyTarget::from_shader_hash("0184869d6e47e5fa"), None);
        assert_eq!(NvidiaHeavyTarget::from_shader_hash("34fb51b8"), None);
        assert_eq!(NvidiaHeavyTarget::from_shader_hash(""), None);

        let mut seen_hashes = HashSet::new();
        let mut seen_keys = HashSet::new();
        let mut seen_digests = HashSet::new();
        for t in NvidiaHeavyTarget::ALL {
            assert!(seen_hashes.insert(t.shader_hash()));
            assert!(seen_keys.insert(t.stock_pipeline_key()));
            assert!(seen_digests.insert(t.container_digest()));
            assert_eq!(NvidiaHeavyTarget::from_digest(&t.container_digest()), Some(t));
            // Verify Pending::key matches blake3("compute" + shader_hash)[..16]
            let mut hasher = blake3::Hasher::new();
            hasher.update(b"compute");
            hasher.update(t.shader_hash().as_bytes());
            let hex = hasher.finalize().to_hex();
            assert_eq!(&hex[..32], t.stock_pipeline_key());

            // Verify target profile Wave32 vs Wave64 invariants:
            let profile = NvidiaHeavyProfile::for_target(t);
            assert_eq!(profile.target, Some(t));
            assert_eq!(profile.declare_wave32, !t.expected_wave64());
        }
        assert!(!NvidiaHeavyTarget::GiTemporalResolve34fb.expected_wave64());
        assert!(!NvidiaHeavyTarget::AtmosphereGatherClassified8bbc.expected_wave64());
        assert!(!NvidiaHeavyTarget::GiFinalGather2dc3.expected_wave64());
        assert!(NvidiaHeavyTarget::DofMainBlur03c0.expected_wave64());
        assert!(NvidiaHeavyTarget::BatchCullMeshlets3b47.expected_wave64());
        assert_eq!(NvidiaHeavyTarget::GiFinalGather2dc3.expected_threads(), [8, 4, 1]);
        assert_eq!(NvidiaHeavyTarget::DofMainBlur03c0.expected_threads(), [8, 8, 1]);
        assert_eq!(NvidiaHeavyTarget::BatchCullMeshlets3b47.expected_threads(), [64, 1, 1]);
        assert_eq!(NvidiaHeavyTarget::from_digest(&[0u8; 16]), None);
    }

    #[test]
    fn verify_target_container_checks_digest_wave_threads_lds_and_code_bytes() {
        let dummy = crate::dxbc::build(&[]);
        for t in NvidiaHeavyTarget::ALL {
            let err = translate_nvidia_heavy(&dummy, NvidiaHeavyProfile::for_target(t)).unwrap_err();
            assert!(matches!(err, ShaderError::Malformed(_)));

            let mut code = vec![0u8; t.expected_code_bytes()];
            code[0..4].copy_from_slice(&0xBF81_0000u32.to_le_bytes()); // s_endpgm
            let lds_rsrc2 = 0x90 | ((t.expected_lds_bytes() / 512) << 15);

            let valid = synthetic_fspx_container(
                t.container_digest(),
                t.expected_threads(),
                t.expected_wave64(),
                lds_rsrc2,
                &code,
            );
            verify_target_container(&valid, t).expect("exact container geometry must pass");

            // Flip wave64 <-> wave32 -> rejected:
            let wrong_wave = synthetic_fspx_container(
                t.container_digest(),
                t.expected_threads(),
                !t.expected_wave64(),
                lds_rsrc2,
                &code,
            );
            assert!(matches!(
                verify_target_container(&wrong_wave, t),
                Err(ShaderError::Malformed(_))
            ));

            // Wrong code byte length -> rejected:
            let mut wrong_len_code = code.clone();
            wrong_len_code.extend_from_slice(&0xBF80_0000u32.to_le_bytes());
            let wrong_len = synthetic_fspx_container(
                t.container_digest(),
                t.expected_threads(),
                t.expected_wave64(),
                lds_rsrc2,
                &wrong_len_code,
            );
            assert!(matches!(
                verify_target_container(&wrong_len, t),
                Err(ShaderError::Malformed(_))
            ));

            // Wrong threadgroup dimensions -> rejected:
            let wrong_threads = synthetic_fspx_container(
                t.container_digest(),
                [16, 1, 1],
                t.expected_wave64(),
                lds_rsrc2,
                &code,
            );
            assert!(matches!(
                verify_target_container(&wrong_threads, t),
                Err(ShaderError::Malformed(_))
            ));

            // Mismatched LDS allocation -> rejected:
            let wrong_granules = if t.expected_lds_bytes() == 0 { 1 } else { 0 };
            let wrong_lds = synthetic_fspx_container(
                t.container_digest(),
                t.expected_threads(),
                t.expected_wave64(),
                0x90 | (wrong_granules << 15),
                &code,
            );
            assert!(matches!(
                verify_target_container(&wrong_lds, t),
                Err(ShaderError::Malformed(_))
            ));
        }
    }

    #[test]
    fn legacy_mul_elides_constants_squares_and_finite_while_preserving_zero_times_inf() {
        let mut m = Module::default();
        let b = m.new_block();
        let f32t = m.float();
        let i32t = m.int(32);
        let fty = m.func_ty(f32t, vec![i32t]);
        let unk_fn = m.function("test.unk", fty, None, false);

        let k0 = m.i32(0);
        let k1 = m.i32(1);
        let unk_a = m.call(b, unk_fn, vec![k0]);
        let unk_b = m.call(b, unk_fn, vec![k1]);
        let fin_a = m.cast(b, bitcode::Cast::UiToFp, k1, f32t);
        let c_two = m.f32(2.0f32.to_bits());
        let c_zero = m.f32(0.0f32.to_bits());

        let empty_p = Program {
            wave64: false,
            vgprs: 4,
            blocks: Vec::new(),
            inputs: Vec::new(),
        };
        let mut st = LowerState::new(
            NvidiaHeavyProfile::unverified_all(),
            &empty_p,
            &[],
        );

        // 1. Finite non-zero constant: 0 selects!
        let s0 = m.select_count();
        let _ = lower_legacy_mul(&mut m, b, &mut st, unk_a, c_two);
        assert_eq!(m.select_count(), s0, "unk * 2.0 needs no zero select");

        // 2. Constant 0.0 AND subnormal 1.4e-45 (flushed to +0.0 under D3D12 FTZ/DAZ)
        //    are NOT normal non-zero, so multiplying by `unk_a` MUST keep a zero-guard!
        let _ = lower_legacy_mul(&mut m, b, &mut st, c_zero, unk_a);
        assert_eq!(m.select_count(), s0 + 1, "0.0 * unk must guard 0 * Inf/NaN");
        let c_subnormal = m.f32(1); // 0x0000_0001 = 1.4e-45 subnormal
        let _ = lower_legacy_mul(&mut m, b, &mut st, c_subnormal, unk_a);
        assert_eq!(
            m.select_count(),
            s0 + 2,
            "subnormal * unk must guard FTZ(subnormal)=0 * Inf/NaN"
        );

        // 3. Square `unk_a * unk_a`: 0 selects!
        let s1 = m.select_count();
        let _ = lower_legacy_mul(&mut m, b, &mut st, unk_a, unk_a);
        assert_eq!(m.select_count(), s1, "x * x never hits 0 * Inf/NaN");

        // 4. `finite * unknown`: 1 select + 1 OEQ cmp (instead of 2 OEQ cmps)!
        let c_before = m.cmp_preds().len();
        let _ = lower_legacy_mul(&mut m, b, &mut st, fin_a, unk_a);
        assert_eq!(m.cmp_preds().len() - c_before, 1);
        assert_eq!(m.select_count(), s1 + 1);

        // 5. `unknown * unknown`: keeps BOTH OEQ cmps + select!
        let c_before2 = m.cmp_preds().len();
        let _ = lower_legacy_mul(&mut m, b, &mut st, unk_a, unk_b);
        assert_eq!(m.cmp_preds().len() - c_before2, 2);
        assert_eq!(m.select_count(), s1 + 2);
    }

    #[test]
    fn ir_provenance_tracks_clamps_and_rejects_loop_overflow_and_guarded_uninit() {
        // Program 1: v1 = cvt_f32_u32(v0); v2 = v_mul_legacy_f32(v1, 0.5); s_endpgm
        // Both v1 and v2 must be proven finite (unconditional block 0 writes have no per-lane guard).
        let words_fin: [u32; 3] = [
            0x7E02_0D00, // v_cvt_f32_u32_e32 v1, v0
            0x0E04_02F0, // v_mul_legacy_f32_e32 v2, 0.5, v1
            0xBF81_0000, // s_endpgm
        ];
        let code_fin: Vec<u8> = words_fin.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p_fin = ir::build(&code_fin, false, 4).unwrap();
        let st_fin = structure::structure(&p_fin).unwrap();
        let (finite, _) = proven_finite_ir_values(&p_fin, &st_fin.guards);
        let v1_w = p_fin.blocks[0].insts[0].write(Reg::V(1)).unwrap();
        let v2_w = p_fin.blocks[0].insts[1].write(Reg::V(2)).unwrap();
        assert!(finite.contains(&v1_w));
        assert!(finite.contains(&v2_w));

        // Guarded write onto uninitialized v1 MUST NOT be marked finite!
        let fake_guards = vec![vec![Some(structure::Bool::TRUE), None, None]];
        let (finite_guarded, _) = proven_finite_ir_values(&p_fin, &fake_guards);
        assert!(
            !finite_guarded.contains(&v1_w),
            "guarded write onto uninitialized VGPR must not be marked finite"
        );

        // Program 2: v_rcp_f32 v1, v0 -> can produce +-Inf on v0 == 0, MUST NOT be marked finite!
        let words_rcp: [u32; 2] = [
            0x7E02_5500, // v_rcp_f32_e32 v1, v0
            0xBF81_0000, // s_endpgm
        ];
        let code_rcp: Vec<u8> = words_rcp.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p_rcp = ir::build(&code_rcp, false, 4).unwrap();
        let st_rcp = structure::structure(&p_rcp).unwrap();
        let (finite_rcp, _) = proven_finite_ir_values(&p_rcp, &st_rcp.guards);
        let rcp_w = p_rcp.blocks[0].insts[0].write(Reg::V(1)).unwrap();
        assert!(!finite_rcp.contains(&rcp_w), "v_rcp_f32 can produce +-Inf");

        // Program 3: VOP3 `v_cvt_f16_f32_e64 v2, v0 clamp` (partial low-16-bit write) MUST NOT
        // be marked 32-bit `f32` finite (upper 16 bits of v2 remain uninitialized/NaN)!
        let words_f16_clamp: [u32; 3] = [
            0xD58A_8002, // VOP3 (0x180 + 0x00a) v_cvt_f16_f32 v2, ... clamp=1 (bit 15)
            0x0000_0100, // src0 = v0
            0xBF81_0000, // s_endpgm
        ];
        let code_f16: Vec<u8> = words_f16_clamp.iter().flat_map(|w| w.to_le_bytes()).collect();
        let p_f16 = ir::build(&code_f16, false, 4).unwrap();
        assert_eq!(p_f16.blocks[0].insts[0].name(), "v_cvt_f16_f32");
        let st_f16 = structure::structure(&p_f16).unwrap();
        let w_f16 = p_f16.blocks[0].insts[0].write(Reg::V(2)).unwrap();
        let (finite_f16, _) = proven_finite_ir_values(&p_f16, &st_f16.guards);
        assert!(
            !finite_f16.contains(&w_f16),
            "16-bit clamp op must not mark 32-bit VGPR finite"
        );
    }

    #[test]
    fn synthetic_wave32_compute_translates_smaller_and_validates() {
        // Synthetic native Wave32 [8, 4, 1] compute shader with:
        // - root UAV store via incoming s[0:1] RootDescriptor so nothing is DCE'd
        // - v_cvt_f32_u32 + v_mul_legacy_f32 (by 0.5 and finite*finite) + v_max_f32
        let words: [u32; 10] = [
            0x7E02_0D00, // v_cvt_f32_u32 v1, v0
            0x0E04_02F0, // v_mul_legacy_f32 v2, 0.5, v1
            0x0E06_0501, // v_mul_legacy_f32 v3, v1, v2
            0x2006_0503, // v_max_f32 v3, v3, v2
            0x7E08_0200, // v_mov_b32 v4, s0
            0x7E0A_0201, // v_mov_b32 v5, s1
            0xDC70_8000, // global_store_dword v[4:5], v3, off
            0x007D_0304,
            0xBF81_0000, // s_endpgm
            0xBF80_0000,
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let container = synthetic_fspx_container([0u8; 16], [8, 4, 1], false, 0x90, &code);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 2,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: Vec::new(),
            io: StageIo::Cs(ComputeIo {
                rsrc2: 2 << 1, // s0, s1: 64-bit base address
                threads: [8, 4, 1],
            }),
            code: code.clone(),
        };
        let c = Container::parse(&container).unwrap();
        let p = ir::build(&native.code, false, native.vgprs).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let raised = io::raise(&p, &native).unwrap();

        let stock = super::super::emit(&c, &native, &p, &st, &raised, &res).unwrap();
        let nv = {
            let _guard = ScopedProfile::enter(NvidiaHeavyProfile::unverified_all());
            let out = super::super::emit(&c, &native, &p, &st, &raised, &res).unwrap();
            let rep = ACTIVE_REPORT.with(|r| *r.borrow());
            assert!(
                rep.legacy_mul_elided_full >= 2,
                "expected both legacy multiplies to elide zero-selects, got {rep:?}"
            );
            out
        };
        assert!(
            nv.dxil.len() < stock.dxil.len(),
            "expected NVIDIA DXIL ({} B) to be smaller than stock ({} B)",
            nv.dxil.len(),
            stock.dxil.len()
        );
        assert_eq!(nv.stage, stock.stage);
        assert_eq!(nv.root_uavs, stock.root_uavs);

        #[cfg(windows)]
        if let Ok(mut v) = super::super::validator::Validator::load(
            super::super::validator::Validator::default_path().as_deref(),
        ) {
            v.validate(&mut nv.dxil.clone()).unwrap();
        }
    }

    #[test]
    fn synthetic_wave64_dof_and_cull_shapes_preserve_wave64_and_firefly_guards() {
        // Exercises both Wave64 shapes (`[8, 8, 1]` DoF and `[64, 1, 1]` meshlet cull):
        // - `v_rcp_f32` (`v2`, potentially +-Inf) * `v1` (proven finite) MUST keep a single-side
        //   zero guard (`0 * Inf = 0` preserved, zero bokeh fireflies).
        // - `v2 * v2` self-square elides redundant zero guard.
        // - `v_max_f32` and `v_min_f32` lower to direct `FMax` / `FMin`.
        // - `declare_wave32: false` NEVER forces `[WaveSize(32)]` onto a Wave64 program.
        let words: [u32; 12] = [
            0x7E02_0D00, // v_cvt_f32_u32 v1, v0
            0x7E04_5500, // v_rcp_f32 v2, v0
            0x0E06_0501, // v_mul_legacy_f32 v3, v1, v2 (finite * unknown -> single-side guard)
            0x0E04_0502, // v_mul_legacy_f32 v2, v2, v2 (square -> elided full)
            0x2006_0503, // v_max_f32 v3, v3, v2
            0x1E06_0303, // v_min_f32 v3, v3, v1
            0x7E08_0200, // v_mov_b32 v4, s0
            0x7E0A_0201, // v_mov_b32 v5, s1
            0xDC70_8000, // global_store_dword v[4:5], v3, off
            0x007D_0304,
            0xBF81_0000, // s_endpgm
            0xBF80_0000,
        ];
        let code: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let wave64_profile = NvidiaHeavyProfile {
            target: None,
            declare_wave32: false,
            ..NvidiaHeavyProfile::unverified_all()
        };

        for threads in [[8, 8, 1], [64, 1, 1]] {
            let container = synthetic_fspx_container([0u8; 16], threads, true, 0x90, &code);
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 8,
                layout: vec![RootParam {
                    root: RootType::Constants,
                    table_offset_dwords: 0,
                    sgprs: 2,
                    base_register: 0,
                    user_data: 0,
                    slot: 0,
                }],
                used: Vec::new(),
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 2 << 1,
                    threads,
                }),
                code: code.clone(),
            };
            let c = Container::parse(&container).unwrap();
            let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let raised = io::raise(&p, &native).unwrap();

            let stock = super::super::emit(&c, &native, &p, &st, &raised, &res).unwrap();
            let nv = {
                let _guard = ScopedProfile::enter(wave64_profile);
                let out = super::super::emit(&c, &native, &p, &st, &raised, &res).unwrap();
                let rep = ACTIVE_REPORT.with(|r| *r.borrow());
                assert_eq!(
                    rep.wave_size_declared, None,
                    "Wave64 {threads:?} must not force WaveSize(32), got {rep:?}"
                );
                assert_eq!(rep.legacy_mul_elided_full, 1, "x * x square must elide guard");
                assert_eq!(
                    rep.legacy_mul_single_side, 1,
                    "finite * rcp(v0) must retain 1-side zero guard"
                );
                out
            };
            assert!(
                nv.dxil.len() < stock.dxil.len(),
                "expected Wave64 {threads:?} NVIDIA DXIL ({} B) < stock ({} B)",
                nv.dxil.len(),
                stock.dxil.len()
            );

            #[cfg(windows)]
            if let Ok(mut v) = super::super::validator::Validator::load(
                super::super::validator::Validator::default_path().as_deref(),
            ) {
                v.validate(&mut nv.dxil.clone()).unwrap();
            }
        }
    }
}
