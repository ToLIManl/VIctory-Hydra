//! Live-toggleable NVIDIA heavy compute shader dual-PSO override across three
//! independent default-OFF (`=0`) switches:
//! - `VICTORY_NV_SHADER_OVERRIDE`: GI (`34fb51b8a0312e82`, `2dc364df5d3278b8`)
//!   and Atmosphere (`8bbcbda6008eaa37`).
//! - `VICTORY_W6_POSTFX_FAST`: PostFX Depth-of-Field (`03c01507703d7449`).
//! - `VICTORY_W6_CULL_WIDE`: Meshlet batch culling (`3b471c122be79b3e`).
//!
//! When a target's switch is `=1` OR named in `VICTORY_AB`, compute pipelines
//! matching that target retain their stock `Pending` PSO AND build a parallel
//! NVIDIA-specialized `Pending` PSO (`-nv` twin). Enabling one switch arms and
//! activates ONLY that switch's target(s). `pipeline::host_pipeline()` selects
//! between the stock and `-nv` PSOs dynamically on every dispatch via
//! `crate::asked_for!(...)`, pre-warming the NVIDIA twin in the background
//! during `VICTORY_AB` Phase 0 and falling back cleanly to the stock PSO on any
//! translation, validation, or D3D12 PSO creation error.

#[cfg(windows)]
use std::collections::HashMap;
use std::ffi::OsStr;
#[cfg(windows)]
use std::sync::Mutex;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::OnceLock;
#[cfg(windows)]
use std::sync::atomic::{AtomicU32, Ordering};

#[cfg(windows)]
use victory_shader::NvidiaHeavyProfile;
use victory_shader::NvidiaHeavyTarget;

/// Environment switch gating the GI + Atmosphere heavy compute shader targets.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ENV_VAR: &str = "VICTORY_NV_SHADER_OVERRIDE";

/// Environment switch gating the W6-2 PostFX `DepthOfField:CS_MainBlur` target.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ENV_VAR_W6_POSTFX_FAST: &str = "VICTORY_W6_POSTFX_FAST";

/// Environment switch gating the W6-3 `meshlet_culling:CS_BatchCullMeshlets` target.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ENV_VAR_W6_CULL_WIDE: &str = "VICTORY_W6_CULL_WIDE";

/// Environment switch gating Group G Larp-ported shader optimizations (default OFF `=0`).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ENV_VAR_LARP_SHADERS: &str = "VICTORY_LARP_SHADERS";

/// Independent default-OFF (`=0`) switch group owning an [`NvidiaHeavyTarget`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum TargetSwitch {
    NvShaderOverride,
    W6PostfxFast,
    W6CullWide,
    LarpShaders,
}

impl TargetSwitch {
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) const ALL: [Self; 4] = [
        Self::NvShaderOverride,
        Self::W6PostfxFast,
        Self::W6CullWide,
        Self::LarpShaders,
    ];

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) const fn env_var(self) -> &'static str {
        match self {
            Self::NvShaderOverride => ENV_VAR,
            Self::W6PostfxFast => ENV_VAR_W6_POSTFX_FAST,
            Self::W6CullWide => ENV_VAR_W6_CULL_WIDE,
            Self::LarpShaders => ENV_VAR_LARP_SHADERS,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) const fn bit(self) -> u8 {
        match self {
            Self::NvShaderOverride => 1 << 0,
            Self::W6PostfxFast => 1 << 1,
            Self::W6CullWide => 1 << 2,
            Self::LarpShaders => 1 << 3,
        }
    }
}

/// Maps each [`NvidiaHeavyTarget`] to its dedicated environment / `VICTORY_AB` switch.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const fn switch_of(target: NvidiaHeavyTarget) -> TargetSwitch {
    match target {
        NvidiaHeavyTarget::GiTemporalResolve34fb
        | NvidiaHeavyTarget::AtmosphereGatherClassified8bbc
        | NvidiaHeavyTarget::GiFinalGather2dc3 => TargetSwitch::NvShaderOverride,
        NvidiaHeavyTarget::DofMainBlur03c0 => TargetSwitch::W6PostfxFast,
        NvidiaHeavyTarget::BatchCullMeshlets3b47 => TargetSwitch::W6CullWide,
        NvidiaHeavyTarget::WriteRasterClassificationB8f3
        | NvidiaHeavyTarget::AtmosphereGatherClassified7c14
        | NvidiaHeavyTarget::ProjDecalResolveVectorizedC418
        | NvidiaHeavyTarget::ProjDecalResolveScalarizedE4a9
        | NvidiaHeavyTarget::ProjDecalReduceVectorizedB968
        | NvidiaHeavyTarget::ProjDecalReduceScalarized1f1f => TargetSwitch::LarpShaders,
    }
}

/// Which compiled PSO `pipeline::host_pipeline()` binds for a dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum PsoChoice {
    Stock,
    Nvidia,
}

/// Pure predicate: whether the dual NVIDIA PSO should be created for a switch's
/// compute targets (`<SWITCH> == "1"` or registered in `VICTORY_AB` for
/// single-session live toggling).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn should_compile_dual(env_val: Option<&OsStr>, in_ab: bool) -> bool {
    in_ab || env_val.is_some_and(|v| v == "1")
}

/// Pure bitmask builder across [`TargetSwitch::ALL`]: sets `sw.bit()` iff
/// `lookup(sw.env_var())` satisfies [`should_compile_dual`].
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn compute_armed_mask<'a>(
    mut lookup: impl FnMut(&'static str) -> (Option<&'a OsStr>, bool),
) -> u8 {
    let mut mask = 0u8;
    for sw in TargetSwitch::ALL {
        let (env_val, in_ab) = lookup(sw.env_var());
        if should_compile_dual(env_val, in_ab) {
            mask |= sw.bit();
        }
    }
    mask
}

/// Pure check: whether `target`'s switch bit is present in `mask` (used for
/// both startup dual-PSO arming and per-dispatch switch isolation tests).
#[cfg_attr(not(windows), allow(dead_code))]
#[inline]
pub(crate) const fn target_in_switch_mask(target: NvidiaHeavyTarget, mask: u8) -> bool {
    mask & switch_of(target).bit() != 0
}

/// Pure live PSO selector with 100% stock fallback safety:
/// - Returns `None` only when `stock` itself is not ready yet.
/// - When `active == false`, always selects `Stock`.
/// - When `active == true`, selects `Nvidia` if ready, otherwise falls back to
///   `Stock` so dispatches are never dropped if the NVIDIA variant fails or is
///   still compiling.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn choose_pso<T: Copy>(
    active: bool,
    stock: Option<T>,
    nvidia: Option<T>,
) -> Option<(T, PsoChoice)> {
    let stock = stock?;
    if active
        && let Some(nv) = nvidia
    {
        return Some((nv, PsoChoice::Nvidia));
    }
    Some((stock, PsoChoice::Stock))
}

/// Returns `Some(target)` when `shader` is an `-nv` compute twin created by
/// [`nvidia_twin`].
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn twin_target_of(shader: &super::Shader) -> Option<NvidiaHeavyTarget> {
    if shader.stage != "compute" {
        return None;
    }
    let base = shader.hash.strip_suffix("-nv")?;
    NvidiaHeavyTarget::from_shader_hash(base)
}

/// Matches single-stage stock compute pipelines whose shader hash is one of the
/// verified NVIDIA heavy targets. Rejects empty, multi-stage graphics,
/// non-compute, and already-twinned `-nv` shaders.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn match_compute_shader(
    shaders: &[Arc<super::Shader>],
) -> Option<(&Arc<super::Shader>, NvidiaHeavyTarget)> {
    let [shader] = shaders else {
        return None;
    };
    if shader.stage != "compute" || twin_target_of(shader).is_some() {
        return None;
    }
    let target = NvidiaHeavyTarget::from_shader_hash(&shader.hash)?;
    Some((shader, target))
}

/// Returns (creating once per target) the shared `-nv` compute twin `Shader`
/// for `base`. Kept out of `super::SHADERS` so stock lookups never see `-nv`.
#[cfg(windows)]
pub(crate) fn nvidia_twin(
    base: &Arc<super::Shader>,
    target: NvidiaHeavyTarget,
) -> Arc<super::Shader> {
    static TWINS: Mutex<Option<HashMap<NvidiaHeavyTarget, Arc<super::Shader>>>> = Mutex::new(None);
    let mut map = TWINS.lock().unwrap_or_else(|e| e.into_inner());
    map.get_or_insert_with(HashMap::new)
        .entry(target)
        .or_insert_with(|| {
            Arc::new(super::Shader {
                stage: base.stage,
                hash: format!("{}-nv", base.hash),
                container: base.container.clone(),
                ambient: base.ambient,
                mirror: None,
                translated: OnceLock::new(),
                masked: false,
                masked_twin: OnceLock::new(),
            })
        })
        .clone()
}

#[cfg(windows)]
fn in_ab_schedule(switch: &str) -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    {
        crate::ab::bit(switch).is_some()
    }
    #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
    {
        let _ = switch;
        false
    }
}

/// Pure mutual-exclusion guard: when `VICTORY_LS_SHADER_REPLACE=1` (S11-B)
/// is active alongside legacy `VICTORY_LARP_SHADERS=1` (Group G), clears
/// `TargetSwitch::LarpShaders` so there is never ambiguity across the 5
/// overlapping hashes (`7c1419b5888b6d38`, `c4183d3cbee28e8e`,
/// `e4a9f58e3acfcf7b`, `b96880482a17f632`, `1f1fbd86759b3da2`).
/// Returns `(resolved_mask, had_conflict)`.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const fn suppress_conflicting_larp_shaders(
    mask: u8,
    ls_shader_replace_on: bool,
) -> (u8, bool) {
    let bit = TargetSwitch::LarpShaders.bit();
    if ls_shader_replace_on && (mask & bit) != 0 {
        (mask & !bit, true)
    } else {
        (mask, false)
    }
}

/// Cached bitmask of armed [`TargetSwitch`]es in this process (`0` when all
/// three switches are default OFF `=0` and absent from `VICTORY_AB`).
#[cfg(windows)]
pub(crate) fn armed_switches_mask() -> u8 {
    static ARMED: OnceLock<u8> = OnceLock::new();
    *ARMED.get_or_init(|| {
        let env_vals = TargetSwitch::ALL.map(|sw| (sw, std::env::var_os(sw.env_var())));
        let raw_mask = compute_armed_mask(|name| {
            let env_val = env_vals
                .iter()
                .find_map(|(sw, v)| (sw.env_var() == name).then_some(v.as_deref()))
                .flatten();
            (env_val, in_ab_schedule(name))
        });
        let (mask, conflict) =
            suppress_conflicting_larp_shaders(raw_mask, crate::shader_replace::enabled());
        if conflict {
            tracing::error!(
                "VICTORY_LS_SHADER_REPLACE=1 conflicts with legacy VICTORY_LARP_SHADERS=1 (5 overlapping Group G hashes: 7c1419b5888b6d38, c4183d3cbee28e8e, e4a9f58e3acfcf7b, b96880482a17f632, 1f1fbd86759b3da2): disabling legacy VICTORY_LARP_SHADERS"
            );
        }
        for sw in TargetSwitch::ALL {
            if mask & sw.bit() != 0 {
                let name = sw.env_var();
                let targets: Vec<(&'static str, &'static str)> = NvidiaHeavyTarget::ALL
                    .into_iter()
                    .filter(|&t| switch_of(t) == sw)
                    .map(|t| (t.shader_hash(), t.label()))
                    .collect();
                tracing::info!(
                    switch = name,
                    in_ab = in_ab_schedule(name),
                    ?targets,
                    "NVIDIA heavy compute shader dual-PSO override armed"
                );
            }
        }
        mask
    })
}

/// Whether `target`'s owning switch is armed (`=1` or listed in `VICTORY_AB`)
/// so its compute pipeline builds a dual `-nv` PSO in this run.
#[cfg(windows)]
#[inline]
pub(crate) fn is_armed(target: NvidiaHeavyTarget) -> bool {
    target_in_switch_mask(target, armed_switches_mask())
}

/// Live per-dispatch switch check for `target`'s owning switch
/// (`VICTORY_NV_SHADER_OVERRIDE`, `VICTORY_W6_POSTFX_FAST`, or `VICTORY_W6_CULL_WIDE`).
#[cfg(windows)]
#[inline]
pub(crate) fn active_for_target(target: NvidiaHeavyTarget) -> bool {
    match switch_of(target) {
        TargetSwitch::NvShaderOverride => crate::asked_for!("VICTORY_NV_SHADER_OVERRIDE"),
        TargetSwitch::W6PostfxFast => crate::asked_for!("VICTORY_W6_POSTFX_FAST"),
        TargetSwitch::W6CullWide => crate::asked_for!("VICTORY_W6_CULL_WIDE"),
        TargetSwitch::LarpShaders => {
            !crate::shader_replace::enabled() && crate::asked_for!("VICTORY_LARP_SHADERS")
        }
    }
}

/// Returns the single-element NVIDIA twin shader slice when `shaders` matches
/// an armed [`NvidiaHeavyTarget`] so `victory warm` pre-compiles and caches
/// the `-nv` PSO alongside the stock PSO.
#[cfg(windows)]
pub(super) fn warm_twin_shaders(shaders: &[Arc<super::Shader>]) -> Option<Vec<Arc<super::Shader>>> {
    if armed_switches_mask() == 0 {
        return None;
    }
    let (shader, target) = match_compute_shader(shaders)?;
    if !is_armed(target) {
        return None;
    }
    Some(vec![nvidia_twin(shader, target)])
}

/// Creates the parallel `make::Pending` for the NVIDIA-specialized compute twin
/// ONLY when `shaders` matches an [`NvidiaHeavyTarget`] whose specific switch
/// is armed (`is_armed(target)`).
#[cfg(windows)]
pub(super) fn make_pending(shaders: &[Arc<super::Shader>]) -> Option<Arc<super::make::Pending>> {
    if armed_switches_mask() == 0 {
        return None;
    }
    let (shader, target) = match_compute_shader(shaders)?;
    if !is_armed(target) {
        return None;
    }
    let twin = nvidia_twin(shader, target);
    if super::ls_pipelines_on() {
        return Some(super::make::created_ls(vec![twin], None));
    }
    let pending = Arc::new(super::make::Pending::new(vec![twin], None));
    super::make::early(&pending);
    Some(pending)
}

#[cfg(windows)]
const fn target_bit(target: NvidiaHeavyTarget) -> u32 {
    match target {
        NvidiaHeavyTarget::GiTemporalResolve34fb => 1 << 0,
        NvidiaHeavyTarget::AtmosphereGatherClassified8bbc => 1 << 1,
        NvidiaHeavyTarget::GiFinalGather2dc3 => 1 << 2,
        NvidiaHeavyTarget::DofMainBlur03c0 => 1 << 3,
        NvidiaHeavyTarget::BatchCullMeshlets3b47 => 1 << 4,
        NvidiaHeavyTarget::WriteRasterClassificationB8f3 => 1 << 5,
        NvidiaHeavyTarget::AtmosphereGatherClassified7c14 => 1 << 6,
        NvidiaHeavyTarget::ProjDecalResolveVectorizedC418 => 1 << 7,
        NvidiaHeavyTarget::ProjDecalResolveScalarizedE4a9 => 1 << 8,
        NvidiaHeavyTarget::ProjDecalReduceVectorizedB968 => 1 << 9,
        NvidiaHeavyTarget::ProjDecalReduceScalarized1f1f => 1 << 10,
    }
}

#[cfg(windows)]
fn validate_if_requested(dxil: &[u8]) -> Result<(), String> {
    static VALIDATE: OnceLock<bool> = OnceLock::new();
    if !*VALIDATE.get_or_init(|| std::env::var_os("VICTORY_SHADER_VALIDATE").is_some_and(|v| v == "1")) {
        return Ok(());
    }
    let mut v = victory_shader::emit::validator::Validator::load(
        victory_shader::emit::validator::Validator::default_path().as_deref(),
    )
    .map_err(|e| format!("DXIL validator load failed: {e}"))?;
    let mut copy = dxil.to_vec();
    v.validate(&mut copy)
        .map_err(|e| format!("DXIL validation failed: {e}"))
}

/// Translates the NVIDIA-specialized twin of `shader`, logging stock vs NVIDIA
/// DXIL byte sizes, rewrite telemetry, and translation time. Never marks the
/// base shader refused or emits `NOT_DRAWN` diagnostics on failure.
#[cfg(windows)]
pub(super) fn translate_for_shader(
    shader: &super::Shader,
    target: NvidiaHeavyTarget,
) -> Option<super::Translated> {
    use victory_shader::{Container, FourCC, HwStage};

    let began = std::time::Instant::now();
    let run = || -> Result<(super::Translated, victory_shader::NvidiaHeavyReport), String> {
        crate::descriptor::host::probe_view_limit();
        let c = Container::parse(&shader.container).map_err(|e| e.to_string())?;
        let programs = match c.part(FourCC::DXIL).or_else(|| c.part(FourCC::ACCC)) {
            Some(part) => victory_shader::native_programs(part.data).map_err(|e| e.to_string())?,
            None => Vec::new(),
        };
        let profile = NvidiaHeavyProfile::for_target(target);
        let (host, report) = victory_shader::translate_nvidia_heavy(&shader.container, profile)
            .map_err(|e| e.to_string())?;
        super::samplers::know(&host.static_samplers);
        if host.stage != HwStage::Cs {
            return Err(format!("unexpected stage {:?} for compute override", host.stage));
        }
        validate_if_requested(&host.dxil)?;

        let (stores, stores_by_address) = if programs.is_empty() {
            (true, true)
        } else {
            programs.iter().fold((false, false), |(s, sa), prog| {
                let (ps, psa) = super::classify_stores(prog);
                (s || ps, sa || psa)
            })
        };
        let threads = programs.iter().find_map(|p| match &p.io {
            victory_shader::native::StageIo::Cs(cs) if cs.threads.iter().all(|&n| n > 0) => {
                Some(cs.threads)
            }
            _ => None,
        });
        let writes = stores || programs.iter().any(super::writes);
        let has_bvh = programs.iter().any(super::has_bvh_inst);
        let used = programs
            .into_iter()
            .find(|p| p.stage == HwStage::Cs)
            .map(|p| p.used)
            .unwrap_or_default();
        let tables = crate::draw::TablePlan::new(&used, &host.root_indexed_views);
        let ls_plan = super::host::LsPlan::of(&host, &used);
        Ok((
            super::Translated {
                mesh_requires_link: false,
                host,
                threads,
                used,
                tables,
                ls_plan,
                stores,
                stores_by_address,
                writes,
                has_bvh,
                bvh_skip_bit: crate::bvh_skip::classify_shader(
                    &shader.hash,
                    true,
                    has_bvh,
                    writes,
                    shader.ambient.is_some() || shader.mirror.is_some(),
                ),
                wrapped_name: crate::bvh_skip::extract_wrapped_program_name(&shader.container),
                picks: Default::default(),
            },
            report,
        ))
    };

    let res = run();
    let elapsed_ms = began.elapsed().as_secs_f64() * 1e3;
    match res {
        Ok((t, report)) => {
            if let Some(dir) = std::env::var_os("VICTORY_SHADER_SAVE") {
                let dir = std::path::PathBuf::from(dir);
                let _ = std::fs::create_dir_all(&dir);
                let stem = format!("{}.{}", shader.hash, shader.stage);
                let _ = std::fs::write(dir.join(format!("{stem}.dxil")), &t.host.dxil);
            }
            tracing::info!(
                switch = switch_of(target).env_var(),
                stage = shader.stage,
                hash = %shader.hash,
                base_hash = target.shader_hash(),
                target = target.label(),
                nv_dxil_bytes = t.host.dxil.len(),
                user_data = t.host.user_data.len(),
                samplers = t.host.samplers.len(),
                legacy_mul_elided = report.legacy_mul_elided_full,
                legacy_mad_fused = report.legacy_mad_fused,
                legacy_mul_one_side = report.legacy_mul_single_side,
                legacy_mul_both_sides = report.legacy_mul_kept_both,
                entry_handles_reused = report.entry_handles_reused,
                entry_cbv_rows_reused = report.entry_cbv_rows_reused,
                nan_scrubs_elided = report.finite_nan_scrubs_elided,
                wave_size = ?report.wave_size_declared,
                translate_ms = format_args!("{elapsed_ms:.2}"),
                "NVIDIA heavy compute shader variant translated"
            );
            Some(t)
        }
        Err(e) => {
            tracing::warn!(
                switch = switch_of(target).env_var(),
                stage = shader.stage,
                hash = %shader.hash,
                base_hash = target.shader_hash(),
                target = target.label(),
                error = %e,
                translate_ms = format_args!("{elapsed_ms:.2}"),
                "NVIDIA heavy compute shader variant failed to translate; keeping stock PSO"
            );
            None
        }
    }
}

/// Selects between the ready `stock` host pipeline and `nv` on every dispatch:
/// - Checks ONLY `target`'s owning switch (`active_for_target(target)`).
/// - Pre-warms `nv` asynchronously during `VICTORY_AB` Phase 0 (`!active`).
/// - Uses `nv` when `active` holds and `nv` built cleanly; logs once on first
///   live activation and once if falling back to `stock`.
#[cfg(windows)]
pub(super) fn select_host_pipeline<'a>(
    shaders: &[Arc<super::Shader>],
    stock: &'a super::host::HostPipeline,
    nv: &'a Arc<super::make::Pending>,
) -> Option<&'a super::host::HostPipeline> {
    static FIRST_BOUND: AtomicU32 = AtomicU32::new(0);
    static FALLBACK_WARNED: AtomicU32 = AtomicU32::new(0);

    let Some((base_shader, target)) = match_compute_shader(shaders) else {
        return Some(stock);
    };

    let active = active_for_target(target);
    if !active {
        // Warm the NVIDIA twin on background pipeline workers during Phase 0
        // so `VICTORY_AB` `0 -> 1` switches with zero frame hitch.
        let _ = super::make::made_or_start(nv);
        return choose_pso(false, Some(stock), None).map(|(p, _)| p);
    }

    let nv_ready = super::make::made_or_start(nv).or_else(|| super::make::ready(nv));
    let (chosen, which) = choose_pso(true, Some(stock), nv_ready)?;
    let bit = target_bit(target);
    let switch = switch_of(target).env_var();
    match which {
        PsoChoice::Nvidia => {
            if FIRST_BOUND.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                let stock_dxil_bytes = base_shader
                    .translated
                    .get()
                    .and_then(|o| o.as_ref())
                    .map(|t| t.host.dxil.len())
                    .unwrap_or(0);
                let nv_dxil_bytes = chosen
                    .stages
                    .first()
                    .and_then(|s| s.shader.translated.get())
                    .and_then(|o| o.as_ref())
                    .map(|t| t.host.dxil.len())
                    .unwrap_or(0);
                tracing::info!(
                    switch,
                    shader = target.shader_hash(),
                    target = target.label(),
                    stock_key = target.stock_pipeline_key(),
                    nv_key = nv.key(),
                    stock_dxil_bytes,
                    nv_dxil_bytes,
                    "NVIDIA heavy compute PSO active on dispatch"
                );
            }
        }
        PsoChoice::Stock => {
            if FALLBACK_WARNED.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                tracing::warn!(
                    switch,
                    shader = target.shader_hash(),
                    target = target.label(),
                    nv_key = nv.key(),
                    "NVIDIA heavy compute PSO unavailable; falling back cleanly to stock PSO"
                );
            }
        }
    }
    Some(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn dummy_shader(stage: &'static str, hash: &str) -> Arc<super::super::Shader> {
        Arc::new(super::super::Shader {
            stage,
            hash: hash.to_owned(),
            container: Vec::new(),
            #[cfg(windows)]
            ambient: None,
            #[cfg(windows)]
            mirror: None,
            #[cfg(windows)]
            translated: OnceLock::new(),
            #[cfg(windows)]
            masked: false,
            #[cfg(windows)]
            masked_twin: OnceLock::new(),
        })
    }

    #[test]
    fn default_off_compiles_nothing_unless_explicitly_one_or_in_ab() {
        assert!(!should_compile_dual(None, false));
        assert!(!should_compile_dual(Some(OsStr::new("")), false));
        assert!(!should_compile_dual(Some(OsStr::new("0")), false));
        assert!(!should_compile_dual(Some(OsStr::new("false")), false));

        // Explicit `=1` enables dual compilation:
        assert!(should_compile_dual(Some(OsStr::new("1")), false));
        // Registered in `VICTORY_AB` enables dual compilation even when env var is unset or `0`:
        assert!(should_compile_dual(None, true));
        assert!(should_compile_dual(Some(OsStr::new("0")), true));
    }

    #[test]
    fn per_target_switch_isolation_arms_and_activates_only_matching_targets() {
        let gi_34fb = NvidiaHeavyTarget::GiTemporalResolve34fb;
        let atm_8bbc = NvidiaHeavyTarget::AtmosphereGatherClassified8bbc;
        let gi_2dc3 = NvidiaHeavyTarget::GiFinalGather2dc3;
        let dof_03c0 = NvidiaHeavyTarget::DofMainBlur03c0;
        let cull_3b47 = NvidiaHeavyTarget::BatchCullMeshlets3b47;

        // Exact switch assignment per target:
        assert_eq!(switch_of(gi_34fb).env_var(), "VICTORY_NV_SHADER_OVERRIDE");
        assert_eq!(switch_of(atm_8bbc).env_var(), "VICTORY_NV_SHADER_OVERRIDE");
        assert_eq!(switch_of(gi_2dc3).env_var(), "VICTORY_NV_SHADER_OVERRIDE");
        assert_eq!(switch_of(dof_03c0).env_var(), "VICTORY_W6_POSTFX_FAST");
        assert_eq!(switch_of(cull_3b47).env_var(), "VICTORY_W6_CULL_WIDE");

        // 1. All switches default OFF (`=0` / unset, not in `VICTORY_AB`): 0 targets armed.
        let none_armed = compute_armed_mask(|_| (Some(OsStr::new("0")), false));
        assert_eq!(none_armed, 0);
        for t in NvidiaHeavyTarget::ALL {
            assert!(!target_in_switch_mask(t, none_armed));
        }

        // 2. `VICTORY_W6_POSTFX_FAST=1` alone arms/activates ONLY `03c01507703d7449-nv`:
        let postfx_only = compute_armed_mask(|name| {
            let v = (name == "VICTORY_W6_POSTFX_FAST").then_some(OsStr::new("1"));
            (v, false)
        });
        assert!(target_in_switch_mask(dof_03c0, postfx_only));
        assert!(!target_in_switch_mask(gi_34fb, postfx_only));
        assert!(!target_in_switch_mask(atm_8bbc, postfx_only));
        assert!(!target_in_switch_mask(gi_2dc3, postfx_only));
        assert!(!target_in_switch_mask(cull_3b47, postfx_only));

        // 3. `VICTORY_W6_CULL_WIDE=1` alone arms/activates ONLY `3b471c122be79b3e-nv`:
        let cull_only = compute_armed_mask(|name| {
            let v = (name == "VICTORY_W6_CULL_WIDE").then_some(OsStr::new("1"));
            (v, false)
        });
        assert!(target_in_switch_mask(cull_3b47, cull_only));
        assert!(!target_in_switch_mask(gi_34fb, cull_only));
        assert!(!target_in_switch_mask(atm_8bbc, cull_only));
        assert!(!target_in_switch_mask(gi_2dc3, cull_only));
        assert!(!target_in_switch_mask(dof_03c0, cull_only));

        // 4. `VICTORY_NV_SHADER_OVERRIDE=1` alone arms/activates ONLY the 3 GI/Atmosphere targets:
        let nv_only = compute_armed_mask(|name| {
            let v = (name == "VICTORY_NV_SHADER_OVERRIDE").then_some(OsStr::new("1"));
            (v, false)
        });
        assert!(target_in_switch_mask(gi_34fb, nv_only));
        assert!(target_in_switch_mask(atm_8bbc, nv_only));
        assert!(target_in_switch_mask(gi_2dc3, nv_only));
        assert!(!target_in_switch_mask(dof_03c0, nv_only));
        assert!(!target_in_switch_mask(cull_3b47, nv_only));

        // 5. `VICTORY_LARP_SHADERS=1` alone arms/activates ONLY the 6 Group-G targets:
        let larp_only = compute_armed_mask(|name| {
            let v = (name == "VICTORY_LARP_SHADERS").then_some(OsStr::new("1"));
            (v, false)
        });
        assert!(target_in_switch_mask(NvidiaHeavyTarget::WriteRasterClassificationB8f3, larp_only));
        assert!(target_in_switch_mask(NvidiaHeavyTarget::AtmosphereGatherClassified7c14, larp_only));
        assert!(target_in_switch_mask(NvidiaHeavyTarget::ProjDecalResolveVectorizedC418, larp_only));
        assert!(!target_in_switch_mask(gi_34fb, larp_only));
        assert!(!target_in_switch_mask(dof_03c0, larp_only));
        assert!(!target_in_switch_mask(cull_3b47, larp_only));

        // 6. Batched `VICTORY_AB` naming all 4 switches arms all 11 targets at startup,
        //    and each 4-bit AB phase toggles only the targets whose switch bit is ON:
        let all_in_ab = compute_armed_mask(|_| (None, true));
        for t in NvidiaHeavyTarget::ALL {
            assert!(target_in_switch_mask(t, all_in_ab));
        }
        for phase_bits in 0u8..16 {
            let nv_on = phase_bits & TargetSwitch::NvShaderOverride.bit() != 0;
            let postfx_on = phase_bits & TargetSwitch::W6PostfxFast.bit() != 0;
            let cull_on = phase_bits & TargetSwitch::W6CullWide.bit() != 0;
            let larp_on = phase_bits & TargetSwitch::LarpShaders.bit() != 0;
            assert_eq!(target_in_switch_mask(gi_34fb, phase_bits), nv_on);
            assert_eq!(target_in_switch_mask(atm_8bbc, phase_bits), nv_on);
            assert_eq!(target_in_switch_mask(gi_2dc3, phase_bits), nv_on);
            assert_eq!(target_in_switch_mask(dof_03c0, phase_bits), postfx_on);
            assert_eq!(target_in_switch_mask(cull_3b47, phase_bits), cull_on);
            assert_eq!(
                target_in_switch_mask(NvidiaHeavyTarget::WriteRasterClassificationB8f3, phase_bits),
                larp_on
            );
        }
    }

    #[test]
    fn pipeline_matcher_accepts_only_single_stage_target_compute_shaders() {
        let gi = dummy_shader("compute", "34fb51b8a0312e82");
        let atm = dummy_shader("compute", "8bbcbda6008eaa37");
        let gi2 = dummy_shader("compute", "2dc364df5d3278b8");
        let dof = dummy_shader("compute", "03c01507703d7449");
        let cull = dummy_shader("compute", "3b471c122be79b3e");
        let other_cs = dummy_shader("compute", "0184869d6e47e5fa");
        let ps_collision = dummy_shader("pixel", "34fb51b8a0312e82");
        let vs = dummy_shader("vertex", "1111222233334444");

        for (sh, expected) in [
            (&gi, NvidiaHeavyTarget::GiTemporalResolve34fb),
            (&atm, NvidiaHeavyTarget::AtmosphereGatherClassified8bbc),
            (&gi2, NvidiaHeavyTarget::GiFinalGather2dc3),
            (&dof, NvidiaHeavyTarget::DofMainBlur03c0),
            (&cull, NvidiaHeavyTarget::BatchCullMeshlets3b47),
        ] {
            assert_eq!(
                match_compute_shader(std::slice::from_ref(sh)).map(|(_, t)| t),
                Some(expected)
            );
            let already_twinned = dummy_shader("compute", &format!("{}-nv", expected.shader_hash()));
            assert_eq!(twin_target_of(&already_twinned), Some(expected));
            assert!(match_compute_shader(&[already_twinned]).is_none());

            #[cfg(windows)]
            {
                let twin = nvidia_twin(sh, expected);
                assert_eq!(twin.hash, format!("{}-nv", expected.shader_hash()));
                assert_eq!(twin_target_of(&twin), Some(expected));
                assert!(match_compute_shader(&[twin]).is_none());
            }
        }

        // Rejects non-matching compute, pixel/vertex stages, empty, and multi-stage graphics:
        assert!(match_compute_shader(&[]).is_none());
        assert!(match_compute_shader(std::slice::from_ref(&other_cs)).is_none());
        assert!(match_compute_shader(std::slice::from_ref(&ps_collision)).is_none());
        assert!(match_compute_shader(&[vs, ps_collision]).is_none());
    }

    #[test]
    fn live_ab_selector_switches_0_to_1_to_0_and_falls_back_to_stock_on_error() {
        let stock_pso: u32 = 100;
        let nv_pso: u32 = 200;

        // Uncompiled stock -> None regardless of override state:
        assert_eq!(choose_pso::<u32>(false, None, Some(nv_pso)), None);
        assert_eq!(choose_pso::<u32>(true, None, Some(nv_pso)), None);

        // Live `VICTORY_AB` phase sequence `0 -> 1 -> 0 -> 1`:
        assert_eq!(
            choose_pso(false, Some(stock_pso), Some(nv_pso)),
            Some((stock_pso, PsoChoice::Stock))
        );
        assert_eq!(
            choose_pso(true, Some(stock_pso), Some(nv_pso)),
            Some((nv_pso, PsoChoice::Nvidia))
        );
        assert_eq!(
            choose_pso(false, Some(stock_pso), Some(nv_pso)),
            Some((stock_pso, PsoChoice::Stock))
        );
        assert_eq!(
            choose_pso(true, Some(stock_pso), Some(nv_pso)),
            Some((nv_pso, PsoChoice::Nvidia))
        );

        // Fallback safety: when active == true but `nvidia_pso` failed to build (`None`),
        // returns `Some((stock_pso, PsoChoice::Stock))` without dropping the dispatch!
        assert_eq!(
            choose_pso(true, Some(stock_pso), None),
            Some((stock_pso, PsoChoice::Stock))
        );
    }

    #[test]
    fn ls_shader_replace_disables_conflicting_legacy_larp_shaders_only() {
        let all = TargetSwitch::NvShaderOverride.bit()
            | TargetSwitch::W6PostfxFast.bit()
            | TargetSwitch::W6CullWide.bit()
            | TargetSwitch::LarpShaders.bit();

        // Default OFF: legacy VICTORY_LARP_SHADERS stays armed with no conflict.
        assert_eq!(suppress_conflicting_larp_shaders(all, false), (all, false));

        // Both ON: LarpShaders bit cleared & conflict reported, unrelated switches untouched.
        let (resolved, conflict) = suppress_conflicting_larp_shaders(all, true);
        assert!(conflict);
        assert_eq!(resolved & TargetSwitch::LarpShaders.bit(), 0);
        assert_ne!(resolved & TargetSwitch::NvShaderOverride.bit(), 0);
        assert_ne!(resolved & TargetSwitch::W6PostfxFast.bit(), 0);
        assert_ne!(resolved & TargetSwitch::W6CullWide.bit(), 0);

        // S11-B ON without legacy VICTORY_LARP_SHADERS: no conflict.
        let non_larp = all & !TargetSwitch::LarpShaders.bit();
        assert_eq!(
            suppress_conflicting_larp_shaders(non_larp, true),
            (non_larp, false)
        );
    }
}
