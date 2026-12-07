//! W4 (`VICTORY_SKIP_BVH` & `VICTORY_SKIP_BVH_MASK`): surgical GPU-side skipping of
//! redundant BVH ray-intersection and zero-write compute dispatches while hardware RT
//! (`VICTORY_HW_RT=1`) and the title's BVH builder (`VICTORY_BVH_BUILDER=1`) are off
//! and `VICTORY_BVH_MISS=1` makes every `image_bvh*_intersect_ray` instruction return
//! an immediate miss without reading BVH node memory.
//!
//! ## Why `VICTORY_RT_SKIP_DEAD=1` Previously Broke Indirect Light & Water (`WQ1`)
//! `DeadRtKind` (`pipeline/make.rs`) previously left out:
//! - `CS_Primary_GatherCopy` (`cfd83392ec9ae408` / `ce33eeaaf36bce05`, not a BVH shader),
//!   which copies software/voxel/sky probe radiance into primary probe buffers -> blacked
//!   out indirect diffuse lighting on walls.
//! - `CS_ScreenProbes_TraceRays_*_BVH_*` (`f22a76fcb967ee59`, bit 12), which on `BVH_MISS=1`
//!   immediately exits its BVH walk and populates the miss-ray records + atomic counters
//!   consumed by `CS_ScreenProbe_RayMiss` (`b48d48f8304e5bd3`).
//! - `CS_RaytraceVBuffer_*` (`6d7fe7745ab9c6d8`, bit 11), which on `BVH_MISS=1` populates
//!   the reflection miss-ray queue consumed by `CS_RayMiss` (`06bb6e728c7c99bf`) for water
//!   reflections -> skipping left stale bytes (acid-green / checkerboard artifacts on water).
//! - Likewise `CS_IrradianceCache_ShadowTrace_WithFar` (`f607780aa8e502d0`, bit 3) writes
//!   `vec4(1.0)` unshadowed visibility, `CS_LaserLightShadowRaytracing` (`32ed072b9f845048`,
//!   bit 4) writes `FLT_MAX` beam distance, `CS_TraceShadowRays_Checkerboard` (`559d9f0184e15fe3`,
//!   bit 13) writes shadow masks + tile counters, and `CS_CollisionRaytraced` (`caf96a3229145fa6`,
//!   bit 0) runs heightmap/depth collision fallback.
//!
//! ## What `VICTORY_SKIP_BVH=1` (Default `0`) Safely Skips
//! - **Mode 1 (`VICTORY_SKIP_BVH=1` or `safe`):** Bit-exact zero-write skip (`MAE = 0.0`):
//!   - Bit 10 (`0x0400`): `0873f80dd84a3c5c` (`CS_RaytraceShadows_Mixed`, ~50 indirect dp/f
//!     out of ~85 `BVH_exec` dp/f in city gameplay). Verified at GFX10 ISA `@7568..@7624` and
//!     `@7664..@7724`: zero UAV atomics, and both `buffer_store_format_xyzw` instructions are
//!     gated by `v_cmpx_ne_u32 exec, 0, hit_flag; s_cbranch_execz -> endpgm`. When
//!     `VICTORY_BVH_MISS=1` and `VICTORY_WD1_SHADOW_RAYS_OCCLUDE=0`, 100% of lanes miss on
//!     node 0 and write **zero bytes** (`MAE = 0.0`). Automatically excluded if
//!     `VICTORY_WD1_SHADOW_RAYS_OCCLUDE=1`.
//!   - Bit 14 (`0x4000`): `51ada146938b49a2` (`CS_RaytraceShadows_Shared`), shared-memory
//!     variant with the identical hit-only UAV store contract. Automatically excluded if
//!     `VICTORY_WD1_SHADOW_RAYS_OCCLUDE=1`.
//!   - Bit 15 (`0x8000`): Pure 0-write compute stubs (`!Translated::writes` on non-BVH compute
//!     shaders with no `ambient`/`mirror` role, e.g. 48-dword `s_endpgm`-only `CS_FlushDummy`,
//!     `CS_FinalStage_FlushTransitions`, `CS_ScreenProbes_ResolveRays_Voxels`).
//! - **Mode 2 (`VICTORY_SKIP_BVH=2` or `distant`):** Mode 1 + quarter-res distant RT shadow
//!   trace (`a1b20bc47e3c9597` bit 6 + `e8c962358d862e3f` bit 7 = `0xc4c0`) while keeping
//!   temporal upsamplers (bits 8, 9), GI probes, water `RaytraceVBuffer`, and irradiance cache.
//! - **Mode 3 (`VICTORY_SKIP_BVH=3` or `engine_rt_off`):** Mode 2 + `CS_RaytraceVBuffer_*`
//!   (bit 11) GPU safety-net mask (`0xccc0`: bits 6, 7, 10, 11, 14, 15) while `rage_hook`
//!   zeros RAGE 9 master RT globals (`+0x876e10c..+0x876e10e`, `+0x876e1c0`) and forces
//!   `SR_NON_RT_FALLBACK_GLOBAL` (`+0x6b4df58 = 1`) — suppressing both distant RT shadow traces
//!   and any residual RT reflection VBuffer dispatch without touching GI probes, irradiance
//!   cache, checkerboard shadow masks, or heightmap collision fallback.
//! - **`VICTORY_SKIP_BVH_MASK`:** Hex/int bitmask override (`0x0000..0xffff`) or comma-separated
//!   `+<token>` / `-<token>` modifiers (by 16-hex shader hash, `bit0`..`bit15`, or short name)
//!   applied on top of the selected mode's base mask.
//! - **Hard Interlock:** Always returns `0` (`false`) when `VICTORY_HW_RT=1`, `hwrt::requested()`,
//!   `hwrt::active()`, `VICTORY_BVH_BUILDER=1`, `pipeline::builder_runs()`, `VICTORY_SKIP_BVH_GPU=0`,
//!   or `!victory_shader::emit::bvh_miss()`.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::pipeline::host::HostPipeline;

/// Canonical 16-bit shader table for `VICTORY_SKIP_BVH_MASK`.
pub(crate) struct BvhSkipEntry {
    pub bit: u8,
    pub hash: &'static str,
    pub short_name: &'static str,
}

pub(crate) const BIT_RAYTRACE_SHADOWS_MIXED: u8 = 10;
pub(crate) const BIT_RAYTRACE_VBUFFER_HAZARD: u8 = 11;
#[cfg(test)]
pub(crate) const BIT_SCREEN_PROBES_HAZARD: u8 = 12;
pub(crate) const BIT_RAYTRACE_SHADOWS_SHARED: u8 = 14;
pub(crate) const BIT_PURE_NOP_COMPUTE: u8 = 15;

pub(crate) const MASK_SHADOW_OCCLUDE_SENSITIVE: u16 =
    (1u16 << BIT_RAYTRACE_SHADOWS_MIXED) | (1u16 << BIT_RAYTRACE_SHADOWS_SHARED);

/// Mode 1 (`VICTORY_SKIP_BVH=1`): proven 0-byte-write-on-miss shaders (`MAE = 0.0`).
pub(crate) const MODE1_SAFE_MASK: u16 = (1u16 << BIT_RAYTRACE_SHADOWS_MIXED)
    | (1u16 << BIT_RAYTRACE_SHADOWS_SHARED)
    | (1u16 << BIT_PURE_NOP_COMPUTE);

/// Mode 2 (`VICTORY_SKIP_BVH=2`): Mode 1 + quarter-res distant shadow trace (`bits 6, 7`).
pub(crate) const MODE2_DISTANT_MASK: u16 = MODE1_SAFE_MASK | (1u16 << 6) | (1u16 << 7);

/// Mode 3 (`VICTORY_SKIP_BVH=3`): Mode 2 + `CS_RaytraceVBuffer_*` (`bit 11`) GPU safety net
/// (`0xccc0`: bits 6, 7, 10, 11, 14, 15). Safe because Mode 3 runs with RAGE's native non-RT
/// Stochastic Reflections fallback (`+0x6b4df58 = 1`), so no reflection miss-ray queue is needed,
/// while GI probes (`bit 12`), irradiance cache, checkerboard shadows, and collision fallback stay intact.
pub(crate) const MODE3_ENGINE_RT_OFF_MASK: u16 =
    MODE2_DISTANT_MASK | (1u16 << BIT_RAYTRACE_VBUFFER_HAZARD);

pub(crate) const BVH_SKIP_ENTRIES: [BvhSkipEntry; 16] = [
    BvhSkipEntry {
        bit: 0,
        hash: "caf96a3229145fa6",
        short_name: "CS_CollisionRaytraced",
    },
    BvhSkipEntry {
        bit: 1,
        hash: "36f04a4ed0ad1d9b",
        short_name: "CS_GatherAlphaVBuffer_WithFar",
    },
    BvhSkipEntry {
        bit: 2,
        hash: "b58eb3ca6ee46427",
        short_name: "CS_IrradianceCache_GatherVBuffer_WithFar",
    },
    BvhSkipEntry {
        bit: 3,
        hash: "f607780aa8e502d0",
        short_name: "CS_IrradianceCache_ShadowTrace_WithFar",
    },
    BvhSkipEntry {
        bit: 4,
        hash: "32ed072b9f845048",
        short_name: "CS_LaserLightShadowRaytracing",
    },
    BvhSkipEntry {
        bit: 5,
        hash: "3592426e3e9142d8",
        short_name: "CS_Primary_GatherVBuffer_WithFar",
    },
    BvhSkipEntry {
        bit: 6,
        hash: "a1b20bc47e3c9597",
        short_name: "CS_RTDistantShadowTrace32_Tiled",
    },
    BvhSkipEntry {
        bit: 7,
        hash: "e8c962358d862e3f",
        short_name: "CS_RTDistantShadowTraceLeakPlug32_Tiled",
    },
    BvhSkipEntry {
        bit: 8,
        hash: "afeea48bbb9913ad",
        short_name: "CS_RTDistantShadowTraceLeakPlugTemporalUpsample4X32_Tiled",
    },
    BvhSkipEntry {
        bit: 9,
        hash: "17829ac71aab4e8d",
        short_name: "CS_RTDistantShadowTraceTemporalUpsample4X32_Tiled",
    },
    BvhSkipEntry {
        bit: 10,
        hash: "0873f80dd84a3c5c",
        short_name: "CS_RaytraceShadows_Mixed",
    },
    BvhSkipEntry {
        bit: 11,
        hash: "6d7fe7745ab9c6d8",
        short_name: "CS_RaytraceVBuffer_RayBinning_ShaderBinning_Mixed_WithFar",
    },
    BvhSkipEntry {
        bit: 12,
        hash: "f22a76fcb967ee59",
        short_name: "CS_ScreenProbes_TraceRays_RayBinning_BVH_Mixed_ShaderBinning_WithFar",
    },
    BvhSkipEntry {
        bit: 13,
        hash: "559d9f0184e15fe3",
        short_name: "CS_TraceShadowRays_Checkerboard",
    },
    BvhSkipEntry {
        bit: 14,
        hash: "51ada146938b49a2",
        short_name: "CS_RaytraceShadows_Shared",
    },
    BvhSkipEntry {
        bit: 15,
        hash: "pure_nop_cs",
        short_name: "PureZeroWriteComputeStub",
    },
];

static SKIPPED_DIRECT: AtomicU64 = AtomicU64::new(0);
static SKIPPED_INDIRECT: AtomicU64 = AtomicU64::new(0);
static CLAMPS_SAVED: AtomicU64 = AtomicU64::new(0);
static SKIPPED_NOP_CS: AtomicU64 = AtomicU64::new(0);
static SKIPPED_BY_BIT: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static EXEC_BY_BIT: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
static EXEC_OTHER_BVH: AtomicU64 = AtomicU64::new(0);

/// Parses `VICTORY_SKIP_BVH` mode (`0` = off, `1` = safe zero-write skip,
/// `2` = safe + distant RT shadow trace, `3` = safe + engine RT-off globals).
pub(crate) fn parse_skip_bvh_mode(raw: Option<&str>) -> u8 {
    let Some(s) = raw.map(str::trim) else {
        return 0;
    };
    if s.is_empty() || s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false") {
        0
    } else if s == "1" || s.eq_ignore_ascii_case("safe") || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true") {
        1
    } else if s == "2" || s.eq_ignore_ascii_case("distant") {
        2
    } else if s == "3" || s.eq_ignore_ascii_case("engine_rt_off") || s.eq_ignore_ascii_case("engine") {
        3
    } else {
        0
    }
}

pub(crate) fn base_mask_for_mode(mode: u8) -> u16 {
    match mode {
        1 => MODE1_SAFE_MASK,
        2 => MODE2_DISTANT_MASK,
        3 => MODE3_ENGINE_RT_OFF_MASK,
        _ => 0,
    }
}

fn match_token_bit(tok: &str) -> Option<u8> {
    let t = tok.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(rest) = t.strip_prefix("bit").or_else(|| t.strip_prefix("BIT"))
        && let Ok(b) = rest.parse::<u8>()
        && b < 16
    {
        return Some(b);
    }
    for e in &BVH_SKIP_ENTRIES {
        if e.hash.eq_ignore_ascii_case(t) || e.short_name.eq_ignore_ascii_case(t) {
            return Some(e.bit);
        }
    }
    None
}

/// Parses `VICTORY_SKIP_BVH_MASK`:
/// - `None` / empty / `"default"` / `"safe"` -> `base_mask`
/// - `"all"` -> `0xffff`
/// - `"0"` / `"none"` -> `0`
/// - `"0x..."` or decimal integer -> exact 16-bit mask override
/// - Comma/semicolon-separated `+token` / `-token` -> delta applied onto `base_mask`
pub(crate) fn parse_mask_spec(raw: Option<&str>, base_mask: u16) -> u16 {
    let Some(s) = raw.map(str::trim) else {
        return base_mask;
    };
    if s.is_empty() || s.eq_ignore_ascii_case("default") || s.eq_ignore_ascii_case("safe") {
        return base_mask;
    }
    if s.eq_ignore_ascii_case("all") {
        return 0xffff;
    }
    if s.eq_ignore_ascii_case("none") {
        return 0;
    }
    if !s.contains(['+', '-', ',', ';']) {
        if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
            && let Ok(v) = u16::from_str_radix(hex, 16)
        {
            return v;
        }
        if let Ok(v) = s.parse::<u16>() {
            return v;
        }
    }
    let mut mask = base_mask;
    for part in s.split([',', ';']) {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some(add) = p.strip_prefix('+') {
            if let Some(bit) = match_token_bit(add) {
                mask |= 1u16 << bit;
            } else if let Some(hex) = add.trim().strip_prefix("0x").or_else(|| add.trim().strip_prefix("0X"))
                && let Ok(v) = u16::from_str_radix(hex, 16)
            {
                mask |= v;
            }
        } else if let Some(sub) = p.strip_prefix('-') {
            if let Some(bit) = match_token_bit(sub) {
                mask &= !(1u16 << bit);
            } else if let Some(hex) = sub.trim().strip_prefix("0x").or_else(|| sub.trim().strip_prefix("0X"))
                && let Ok(v) = u16::from_str_radix(hex, 16)
            {
                mask &= !v;
            }
        } else if let Some(hex) = p.strip_prefix("0x").or_else(|| p.strip_prefix("0X"))
            && let Ok(v) = u16::from_str_radix(hex, 16)
        {
            mask = v;
        } else if let Some(bit) = match_token_bit(p) {
            mask |= 1u16 << bit;
        }
    }
    mask
}

/// Pure interlock + mask evaluator for deterministic unit testing and runtime gating.
#[allow(clippy::too_many_arguments)]
pub(crate) fn effective_mask_with(
    mode: u8,
    gpu_subflag_enabled: bool,
    mask_spec: Option<&str>,
    hw_rt_on: bool,
    bvh_builder_on: bool,
    bvh_miss_on: bool,
    shadow_rays_occlude_on: bool,
) -> u16 {
    if mode == 0 || !gpu_subflag_enabled || hw_rt_on || bvh_builder_on || !bvh_miss_on {
        return 0;
    }
    let mut base = base_mask_for_mode(mode);
    if shadow_rays_occlude_on {
        base &= !MASK_SHADOW_OCCLUDE_SENSITIVE;
    }
    let mut mask = parse_mask_spec(mask_spec, base);
    if shadow_rays_occlude_on {
        // Even under a custom mask, never skip `CS_RaytraceShadows_*` while the user
        // explicitly asked for `VICTORY_WD1_SHADOW_RAYS_OCCLUDE=1` stand-in occlusion.
        mask &= !MASK_SHADOW_OCCLUDE_SENSITIVE;
    }
    mask
}

struct EnvConfig {
    mode: u8,
    gpu_enabled: bool,
    mask_spec: Option<String>,
    env_hw_rt: bool,
    env_bvh_builder: bool,
}

fn env_config() -> &'static EnvConfig {
    static CFG: OnceLock<EnvConfig> = OnceLock::new();
    CFG.get_or_init(|| {
        let mode = parse_skip_bvh_mode(std::env::var("VICTORY_SKIP_BVH").ok().as_deref());
        let gpu_enabled = std::env::var_os("VICTORY_SKIP_BVH_GPU").is_none_or(|v| v != "0");
        let mask_spec = std::env::var("VICTORY_SKIP_BVH_MASK")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let env_hw_rt = std::env::var_os("VICTORY_HW_RT").is_some_and(|v| v == "1");
        let env_bvh_builder = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
        if mode != 0 {
            tracing::info!(
                mode,
                gpu_enabled,
                mask_spec = ?mask_spec,
                env_hw_rt,
                env_bvh_builder,
                "W4 VICTORY_SKIP_BVH configured"
            );
        }
        EnvConfig {
            mode,
            gpu_enabled,
            mask_spec,
            env_hw_rt,
            env_bvh_builder,
        }
    })
}

/// Active mode (`0` when disabled or interlocked off).
#[inline]
pub(crate) fn active_mode() -> u8 {
    let cfg = env_config();
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(ab_on) = crate::ab::pick("VICTORY_SKIP_BVH") {
        return if ab_on { cfg.mode.max(1) } else { 0 };
    }
    cfg.mode
}

/// Current 16-bit skip mask after all runtime safety interlocks.
#[inline]
pub(crate) fn effective_mask() -> u16 {
    let mode = active_mode();
    if mode == 0 {
        return 0;
    }
    let cfg = env_config();
    let hw_rt_on = cfg.env_hw_rt || crate::hwrt::requested() || crate::hwrt::active();
    let builder_on = cfg.env_bvh_builder || crate::pipeline::builder_runs();
    effective_mask_with(
        mode,
        cfg.gpu_enabled,
        cfg.mask_spec.as_deref(),
        hw_rt_on,
        builder_on,
        victory_shader::emit::bvh_miss(),
        victory_shader::emit::wd1_shadow_rays_occlude(),
    )
}

/// Whether `[NIGHT:W4_SKIP]` per-second telemetry should be emitted.
pub(crate) fn telemetry_active() -> bool {
    let cfg = env_config();
    if cfg.mode != 0 || cfg.mask_spec.is_some() || crate::cardmeter::pass_meter() {
        return true;
    }
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if crate::ab::bit("VICTORY_SKIP_BVH").is_some() {
        return true;
    }
    false
}

/// Classifies a shader once at translation time (`u8::MAX` if not in the W4 table).
pub(crate) fn classify_shader(
    hash: &str,
    compute: bool,
    has_bvh: bool,
    writes: bool,
    has_special_role: bool,
) -> u8 {
    if !compute {
        return u8::MAX;
    }
    let base_hash = hash.strip_suffix("-mask").unwrap_or(hash);
    for e in &BVH_SKIP_ENTRIES[..15] {
        if e.hash.eq_ignore_ascii_case(base_hash) {
            return e.bit;
        }
    }
    if !has_bvh && !writes && !has_special_role {
        return BIT_PURE_NOP_COMPUTE;
    }
    u8::MAX
}

/// Extracts the RAGE 9 debug entry-point name (e.g. `CS_RaytraceShadows_Mixed`) from
/// the `<Name>_<8hex>_Wrapped` symbol embedded in an Xbox DXBC shader container.
pub(crate) fn extract_wrapped_program_name(container: &[u8]) -> Option<String> {
    const SUFFIX: &[u8] = b"_Wrapped";
    let mut search_from = 0usize;
    while search_from + SUFFIX.len() <= container.len() {
        let rel = container[search_from..]
            .windows(SUFFIX.len())
            .position(|w| w == SUFFIX)?;
        let end = search_from + rel;
        let mut start = end;
        while start > 0 {
            let b = container[start - 1];
            if b.is_ascii_alphanumeric() || b == b'_' || b == b':' {
                start -= 1;
            } else {
                break;
            }
        }
        if end > start + 2 {
            let raw = std::str::from_utf8(&container[start..end]).ok()?;
            // Strip trailing `_<8-hex-digits>` before `_Wrapped` when present.
            let cleaned = if raw.len() > 9
                && raw.as_bytes()[raw.len() - 9] == b'_'
                && raw[raw.len() - 8..].bytes().all(|c| c.is_ascii_hexdigit())
            {
                &raw[..raw.len() - 9]
            } else {
                raw
            };
            if !cleaned.is_empty() {
                return Some(cleaned.to_owned());
            }
        }
        search_from = end + SUFFIX.len();
    }
    None
}

/// Fast hot-path check in `draw.rs` (`dispatch` and `indirect`).
/// Returns `true` if the compute dispatch must be skipped.
#[inline]
pub(crate) fn should_skip_dispatch(p: &HostPipeline, is_indirect: bool) -> bool {
    let Some(bit) = p.bvh_skip_bit() else {
        return false;
    };
    let mask = effective_mask();
    if mask == 0 || (mask & (1u16 << bit)) == 0 {
        return false;
    }
    if is_indirect {
        SKIPPED_INDIRECT.fetch_add(1, Relaxed);
        CLAMPS_SAVED.fetch_add(1, Relaxed);
    } else {
        SKIPPED_DIRECT.fetch_add(1, Relaxed);
    }
    if bit == BIT_PURE_NOP_COMPUTE {
        SKIPPED_NOP_CS.fetch_add(1, Relaxed);
    }
    if (bit as usize) < SKIPPED_BY_BIT.len() {
        SKIPPED_BY_BIT[bit as usize].fetch_add(1, Relaxed);
    }
    true
}

/// Records an executed (non-skipped) BVH compute dispatch for per-shader attribution.
#[inline]
pub(crate) fn note_executed(p: &HostPipeline, _is_indirect: bool) {
    if !telemetry_active() {
        return;
    }
    match p.bvh_skip_bit() {
        Some(bit) if (bit as usize) < 15 => {
            EXEC_BY_BIT[bit as usize].fetch_add(1, Relaxed);
        }
        _ => {
            EXEC_OTHER_BVH.fetch_add(1, Relaxed);
        }
    }
}

/// Emits `[NIGHT:W4_SKIP]` once per second in `console.log` when W4 skip or pass meter is active.
pub(crate) fn log_w4_telemetry(
    frames: f64,
    exec_bvh_direct: u64,
    exec_bvh_indirect: u64,
    bvh_gpu_ms_pf: f64,
    prelude_gpu_ms_pf: f64,
    unpaired_queries_dropped: u64,
) {
    if !telemetry_active() || frames <= 0.0 {
        return;
    }
    let skip_dir = SKIPPED_DIRECT.swap(0, Relaxed);
    let skip_ind = SKIPPED_INDIRECT.swap(0, Relaxed);
    let clamps = CLAMPS_SAVED.swap(0, Relaxed);
    let nop_cs = SKIPPED_NOP_CS.swap(0, Relaxed);
    let other_exec = EXEC_OTHER_BVH.swap(0, Relaxed);

    let mut breakdown = Vec::new();
    for (i, entry) in BVH_SKIP_ENTRIES.iter().enumerate() {
        let sk = SKIPPED_BY_BIT[i].swap(0, Relaxed);
        let ex = EXEC_BY_BIT[i].swap(0, Relaxed);
        if sk > 0 || ex > 0 {
            breakdown.push(format!(
                "{}:skip={:.1}/exec={:.1}",
                entry.short_name,
                sk as f64 / frames,
                ex as f64 / frames
            ));
        }
    }
    if other_exec > 0 {
        breakdown.push(format!("other_bvh:exec={:.1}", other_exec as f64 / frames));
    }

    let mode = active_mode();
    let mask = effective_mask();
    let skip_pf = (skip_dir + skip_ind) as f64 / frames;
    let exec_pf = (exec_bvh_direct + exec_bvh_indirect) as f64 / frames;

    tracing::info!(
        "[NIGHT:W4_SKIP] skip_bvh={mode} mask=0x{mask:04x} skipped_dp_pf={skip_pf:.2} \
         (direct={skip_dir}, indirect={skip_ind}, clamps_saved={clamps}, nop_cs={nop_cs}) \
         exec_bvh_dp_pf={exec_pf:.2} (direct={exec_bvh_direct}, indirect={exec_bvh_indirect}) \
         bvh_gpu_ms_pf={bvh_gpu_ms_pf:.3} prelude_gpu_ms_pf={prelude_gpu_ms_pf:.3} \
         unpaired_queries_dropped={unpaired_queries_dropped} shaders=[{}]",
        breakdown.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shader_classification_protects_gi_water_and_marks_only_proven_targets() {
        // Proven hit-only zero-write shadow ray shaders:
        assert_eq!(
            classify_shader("0873f80dd84a3c5c", true, true, true, false),
            BIT_RAYTRACE_SHADOWS_MIXED
        );
        assert_eq!(
            classify_shader("51ada146938b49a2", true, true, true, false),
            BIT_RAYTRACE_SHADOWS_SHARED
        );
        // WQ1 GI & water hazards are classified onto their own bits, NEVER in MODE1_SAFE_MASK or MODE2_DISTANT_MASK:
        let vbuf = classify_shader("6d7fe7745ab9c6d8", true, true, true, false);
        let probes = classify_shader("f22a76fcb967ee59", true, true, true, false);
        assert_eq!(vbuf, BIT_RAYTRACE_VBUFFER_HAZARD);
        assert_eq!(probes, BIT_SCREEN_PROBES_HAZARD);
        assert_eq!(MODE1_SAFE_MASK & (1u16 << vbuf), 0, "RaytraceVBuffer must NEVER be skipped by default (water hazard)");
        assert_eq!(MODE1_SAFE_MASK & (1u16 << probes), 0, "ScreenProbes_TraceRays must NEVER be skipped by default (GI hazard)");
        assert_eq!(MODE2_DISTANT_MASK & (1u16 << vbuf), 0);
        assert_eq!(MODE2_DISTANT_MASK & (1u16 << probes), 0);

        // Mode 3 (`engine_rt_off`): adds distant RT shadow trace (bits 6, 7) + RaytraceVBuffer
        // safety net (bit 11) while still protecting GI ScreenProbes (bit 12) and collision/irradiance.
        assert_eq!(MODE3_ENGINE_RT_OFF_MASK, 0xccc0);
        assert_eq!(MODE3_ENGINE_RT_OFF_MASK & (1u16 << 6), 1u16 << 6);
        assert_eq!(MODE3_ENGINE_RT_OFF_MASK & (1u16 << 7), 1u16 << 7);
        assert_eq!(MODE3_ENGINE_RT_OFF_MASK & (1u16 << vbuf), 1u16 << vbuf);
        assert_eq!(
            MODE3_ENGINE_RT_OFF_MASK & (1u16 << probes),
            0,
            "ScreenProbes_TraceRays must NEVER be skipped by default even in Mode 3 (GI hazard)"
        );
        assert_eq!(
            effective_mask_with(3, true, None, false, false, true, false),
            MODE3_ENGINE_RT_OFF_MASK
        );
        assert_eq!(
            effective_mask_with(3, true, None, true, false, true, false),
            0,
            "HW_RT=1 interlock must override Mode 3"
        );
        assert_eq!(
            effective_mask_with(3, true, None, false, true, true, false),
            0,
            "BVH_BUILDER=1 interlock must override Mode 3"
        );
        assert_eq!(
            effective_mask_with(3, true, None, false, false, false, false),
            0,
            "BVH_MISS=0 interlock must override Mode 3"
        );
        assert_eq!(
            effective_mask_with(3, true, None, false, false, true, true),
            MODE3_ENGINE_RT_OFF_MASK & !MASK_SHADOW_OCCLUDE_SENSITIVE
        );

        // Non-BVH Primary_GatherCopy (`cfd83392ec9ae408`) has writes=true and is NOT in table -> u8::MAX (never touchable!):
        assert_eq!(
            classify_shader("cfd83392ec9ae408", true, false, true, false),
            u8::MAX
        );
        assert_eq!(
            classify_shader("ce33eeaaf36bce05", true, false, true, false),
            u8::MAX
        );

        // Pure 0-write compute stub (`writes=false`, `has_bvh=false`, no special role) -> bit 15:
        assert_eq!(
            classify_shader("60105ff94c592b4f", true, false, false, false),
            BIT_PURE_NOP_COMPUTE
        );
        // Special role (`ambient` / `mirror`) is never classified as a nop stub:
        assert_eq!(
            classify_shader("60105ff94c592b4f", true, false, false, true),
            u8::MAX
        );
        // Graphics stages never match:
        assert_eq!(
            classify_shader("0873f80dd84a3c5c", false, true, true, false),
            u8::MAX
        );
    }

    #[test]
    fn hw_rt_and_bvh_builder_interlocks_unconditionally_force_mask_zero() {
        // Normal non-RT mode (`HW_RT=0`, `BVH_BUILDER=0`, `BVH_MISS=1`, `OCCLUDE=0`):
        assert_eq!(
            effective_mask_with(1, true, None, false, false, true, false),
            MODE1_SAFE_MASK
        );
        // Default OFF (`mode=0`) -> 0 even if custom mask is passed:
        assert_eq!(
            effective_mask_with(0, true, Some("0xffff"), false, false, true, false),
            0
        );
        // `VICTORY_HW_RT=1` -> ALWAYS 0 even with `mode=1` and `mask=0xffff`:
        assert_eq!(
            effective_mask_with(1, true, Some("0xffff"), true, false, true, false),
            0
        );
        // `VICTORY_BVH_BUILDER=1` -> ALWAYS 0:
        assert_eq!(
            effective_mask_with(1, true, Some("0xffff"), false, true, true, false),
            0
        );
        // `VICTORY_BVH_MISS=0` -> ALWAYS 0:
        assert_eq!(
            effective_mask_with(1, true, Some("0xffff"), false, false, false, false),
            0
        );
        // `VICTORY_SKIP_BVH_GPU=0` -> GPU mask 0 (allows CPU-only skip isolation):
        assert_eq!(
            effective_mask_with(1, false, Some("0xffff"), false, false, true, false),
            0
        );
        // `VICTORY_WD1_SHADOW_RAYS_OCCLUDE=1` -> strips `CS_RaytraceShadows_*` bits 10 & 14 while keeping bit 15:
        assert_eq!(
            effective_mask_with(1, true, None, false, false, true, true),
            1u16 << BIT_PURE_NOP_COMPUTE
        );
    }

    #[test]
    fn mask_spec_supports_hex_and_per_shader_plus_minus_overrides() {
        assert_eq!(parse_mask_spec(Some("0x0400"), MODE1_SAFE_MASK), 0x0400);
        assert_eq!(
            parse_mask_spec(
                Some("+a1b20bc47e3c9597,-0873f80dd84a3c5c"),
                MODE1_SAFE_MASK
            ),
            (MODE1_SAFE_MASK | (1u16 << 6)) & !(1u16 << 10)
        );
        assert_eq!(
            parse_mask_spec(
                Some("+bit7,-CS_RaytraceShadows_Shared"),
                MODE1_SAFE_MASK
            ),
            (MODE1_SAFE_MASK | (1u16 << 7)) & !(1u16 << 14)
        );
    }

    #[test]
    fn wrapped_program_name_extracts_clean_entry_symbol() {
        let blob = b"DXBC\0\0SGD5\x10\0CS_RaytraceShadows_Mixed_8a91bc02_Wrapped\0";
        assert_eq!(
            extract_wrapped_program_name(blob).as_deref(),
            Some("CS_RaytraceShadows_Mixed")
        );
        let plain = b"prefix\0PS_DeferredTexturedStdNC_Wrapped\0";
        assert_eq!(
            extract_wrapped_program_name(plain).as_deref(),
            Some("PS_DeferredTexturedStdNC")
        );
        assert_eq!(extract_wrapped_program_name(b"DXBC_no_symbol_here"), None);
    }
}
