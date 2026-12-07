//! Offline-compiled non-RT HLSL shader replacements (Subsystem S11-B, ported
//! from `gamingwithhomie/larp` v1.2.0 `crates/larp-gpu/src/shader_replace.rs`).
//!
//! Gated behind `VICTORY_LS_SHADER_REPLACE=1` (**DEFAULT OFF**).
//!
//! Scope:
//! - Exact **21 non-RT HLSL shaders** (19 compute + 2 pixel): the 20 quality-safe
//!   non-RT shaders from S11 PLUS the v1.2.0 water tile generator
//!   `1aa247ed3653b616` (`TV_GenerateTiles`, fixes dark water blocks).
//! - ZERO RT shaders (64 RT HLSLs + `trace_shadow_rays.hlsli` excluded; S14 not ported).
//! - ZERO `b8f3f7979d6bbc50` (handled by Victory's `lds_batch`).
//! - ZERO NVIDIA Blackwell 616-620 workaround (RTX 3060 Ampere target).
//! - ZERO AMD-only paths.
//!
//! Victory ABI contract (verified against `descriptor/host.rs`, `shader.rs`,
//! `pipeline/host.rs`, and `draw.rs`):
//! - Only the DXIL code is replaced: the translation still runs (or comes from
//!   `shader_cache`, keeping its `HostShader` binding interface), and `PSV0`
//!   bindings are validated as a strict subset of what the translation declares.
//! - Each of the 21 shaders is compiled offline by `crates/victory-gpu/build.rs`
//!   against `shaders/replace/view_heap_layout.hlsli` for all 4 Victory view-heap
//!   ABI variants (`portable_off`, `portable_tail`, `portable_tail_ring`, `wide_off`).
//! - Incompatible runtime ABI modes (`ViewRemapMode::TableV3`, `wd1_view_start`,
//!   `raw_views != 0`, or unknown heap limit) refuse cleanly with a warn-once and
//!   leave the translator's DXIL in place.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use victory_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, TAIL_REMAP_LOWER_END, TAIL_REMAP_NULL_SLOT,
    TAIL_REMAP_SHIFT, TAIL_REMAP_UPPER_END, TAIL_REMAP_UPPER_START, TAIL_RING_DYN_SHIFT,
    TAIL_RING_MASK, TAIL_RING_PHYS_START, USER_DATA_SPACE, ViewRemapMode,
};
use victory_shader::{Container, DxilProgram, FourCC, ShaderKind};

/// Environment variable enabling S11-B offline HLSL replacements (default OFF).
pub const ENV_VAR: &str = "VICTORY_LS_SHADER_REPLACE";

/// Verified Victory portable view-heap size (`descriptor/host.rs:4060`).
pub const ABI_PORTABLE_VIEW_HEAP_SIZE: u32 = 1_000_000;
/// Verified Victory portable null descriptor slot (`descriptor/host.rs:4161,4168`; `shader.rs:331`).
pub const ABI_NULL_SLOT: u32 = ABI_PORTABLE_VIEW_HEAP_SIZE - 1;
/// Verified Victory wide view-heap size (`descriptor/host.rs:4066`).
pub const ABI_WIDE_VIEW_HEAP_SIZE: u32 = 1 << 21;
/// Verified Victory wide null descriptor slot (`descriptor/host.rs:4158,4168`).
pub const ABI_WIDE_NULL_SLOT: u32 = ABI_WIDE_VIEW_HEAP_SIZE - 1;
/// Sentinel `HEAP_VIEW_SLOT` in non-staged Victory `view_heap_layout.hlsli`
/// (dead sentinel = `NULL_SLOT` when `VICTORY_LS_STAGE=0`).
pub const ABI_HEAP_VIEW_SLOT: u32 = ABI_NULL_SLOT;
/// Verified S8 (`VICTORY_LS_STAGE=1`) `TITLE_LIMIT` (`PORTABLE_VIEWS - 2 - (1<<17) - (1<<18)`).
pub const ABI_LS_STAGE_TITLE_LIMIT: u32 = ABI_NULL_SLOT - 1 - (1 << 17) - (1 << 18);
/// Verified S8 (`VICTORY_LS_STAGE=1`) `HEAP_VIEW_SLOT` (`TITLE_LIMIT + 1 = 606_783`).
pub const ABI_LS_STAGE_HEAP_VIEW_SLOT: u32 = ABI_LS_STAGE_TITLE_LIMIT + 1;

// Compile-time verification against `victory_shader::emit` ABI constants.
const _: () = {
    assert!(ABI_NULL_SLOT == TAIL_REMAP_NULL_SLOT);
    assert!(ABI_LS_STAGE_TITLE_LIMIT == 606_782);
    assert!(ABI_LS_STAGE_HEAP_VIEW_SLOT == 606_783);
    assert!(TAIL_REMAP_LOWER_END == 737_280);
    assert!(TAIL_REMAP_UPPER_START == 1_236_992);
    assert!(TAIL_REMAP_SHIFT == 499_712);
    assert!(TAIL_REMAP_UPPER_END == 1_245_184);
    assert!(TAIL_RING_PHYS_START == 745_472);
    assert!(TAIL_RING_MASK == 65_535);
    assert!(TAIL_RING_DYN_SHIFT == 434_176);
    assert!(USER_DATA_SPACE == 0);
    assert!(SAMPLER_SPACE == 0);
    assert!(ROOT_CBV_SPACE == 1);
};

#[cfg(windows)]
const _: () = {
    assert!(ABI_PORTABLE_VIEW_HEAP_SIZE == crate::descriptor::host::PORTABLE_VIEWS);
    assert!(ABI_WIDE_VIEW_HEAP_SIZE == crate::descriptor::host::UNCAPPED_VIEWS);
};

/// One embedded offline-compiled non-RT replacement shader with all 5 Victory
/// view-heap ABI variants (4 non-staged + 1 native `VICTORY_LS_STAGE=1`).
pub(crate) struct EmbeddedShader {
    pub(crate) hash: &'static str,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) hash_u64: u64,
    pub(crate) stage: &'static str,
    pub(crate) kind: ShaderKind,
    pub(crate) rage_name: &'static str,
    pub(crate) portable_off: &'static [u8],
    pub(crate) portable_tail: &'static [u8],
    pub(crate) portable_tail_ring: &'static [u8],
    pub(crate) wide_off: &'static [u8],
    pub(crate) ls_stage: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/shader_replace_embedded.rs"));

/// Active Victory runtime ABI variant selected for embedded replacement lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbiVariant {
    PortableOff,
    PortableTail,
    PortableTailRing,
    WideOff,
    LsStage,
}

impl AbiVariant {
    pub const fn label(self) -> &'static str {
        match self {
            Self::PortableOff => "portable_1m_off",
            Self::PortableTail => "portable_1m_tail",
            Self::PortableTailRing => "portable_1m_tail_ring",
            Self::WideOff => "wide_2m_off",
            Self::LsStage => "ls_stage_1m",
        }
    }

    pub const fn null_slot(self) -> u32 {
        match self {
            Self::PortableOff
            | Self::PortableTail
            | Self::PortableTailRing
            | Self::LsStage => ABI_NULL_SLOT,
            Self::WideOff => ABI_WIDE_NULL_SLOT,
        }
    }
}

impl EmbeddedShader {
    pub(crate) const fn bytes_for(&self, variant: AbiVariant) -> &'static [u8] {
        match variant {
            AbiVariant::PortableOff => self.portable_off,
            AbiVariant::PortableTail => self.portable_tail,
            AbiVariant::PortableTailRing => self.portable_tail_ring,
            AbiVariant::WideOff => self.wide_off,
            AbiVariant::LsStage => self.ls_stage,
        }
    }
}

/// DXIL resource kind of `RaytracingAccelerationStructure` in `PSV0` v1+ records.
const KIND_STRUCTURE: u32 = 16;

/// A resource bound by register, as `PSV0` lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Binding {
    /// PSV resource type: 1 sampler, 2 CBV, 3..5 SRV (typed, raw, structured),
    /// 6..9 UAV (typed, raw, structured, structured with counter).
    pub(crate) kind: u32,
    pub(crate) space: u32,
    pub(crate) lower: u32,
    pub(crate) upper: u32,
    pub(crate) structure: bool,
}

impl std::fmt::Display for Binding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (class, what) = match self.kind {
            4 if self.structure => ('t', "ray-tracing structure"),
            1 => ('s', "sampler"),
            2 => ('b', "constant buffer"),
            3 => ('t', "typed SRV"),
            4 => ('t', "raw SRV"),
            5 => ('t', "structured SRV"),
            6 => ('u', "typed UAV"),
            7 => ('u', "raw UAV"),
            8 => ('u', "structured UAV"),
            9 => ('u', "structured UAV with counter"),
            _ => ('?', "unknown resource"),
        };
        write!(f, "{what} {class}{}", self.lower)?;
        if self.upper != self.lower {
            write!(f, "..{}", self.upper)?;
        }
        write!(f, " space{}", self.space)
    }
}

static HITS: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static LAST_LOGGED: [AtomicU64; 2] = [const { AtomicU64::new(u64::MAX) }; 2];
static SERVED_HASHES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
static WARNED_REASONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static STARTUP_LOGGED: AtomicBool = AtomicBool::new(false);

/// Pure parser for `VICTORY_LS_SHADER_REPLACE` (default OFF).
pub fn parse_enabled(val: Option<&str>) -> bool {
    val.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// Whether `VICTORY_LS_SHADER_REPLACE=1` is enabled in this process (default OFF).
/// Emits the §10 startup banner once when active.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| {
        parse_enabled(std::env::var(ENV_VAR).ok().as_deref())
    });
    if on && !STARTUP_LOGGED.swap(true, Relaxed) {
        let ls_stage = victory_core::larp_bus::ls_stage_on();
        tracing::info!(
            count = EMBEDDED.len(),
            ls_stage,
            heap_view_slot = if ls_stage { ABI_LS_STAGE_HEAP_VIEW_SLOT } else { ABI_HEAP_VIEW_SLOT },
            null_slot = ABI_NULL_SLOT,
            wide_null_slot = ABI_WIDE_NULL_SLOT,
            "VICTORY_LS_SHADER_REPLACE on: {} non-RT HLSL replacements active (incl. 1aa247ed3653b616 TV_GenerateTiles), ls_stage={} HEAP_VIEW_SLOT={} NULL_SLOT={} (wide={})",
            EMBEDDED.len(),
            ls_stage,
            if ls_stage { ABI_LS_STAGE_HEAP_VIEW_SLOT } else { ABI_HEAP_VIEW_SLOT },
            ABI_NULL_SLOT,
            ABI_WIDE_NULL_SLOT,
        );
    }
    on
}

/// Startup hook so the §10 banner and any conflict guard fire cleanly at launch
/// (zero-cost no-op when `VICTORY_LS_SHADER_REPLACE` is unset / `0`).
pub fn init_at_startup() {
    let _ = enabled();
}

/// Selects the matching embedded Victory ABI variant (including native S8
/// `VICTORY_LS_STAGE=1` when `ls_stage == true`), or returns an exact
/// diagnostic reason why the current runtime ABI cannot use the embedded DXIL.
pub fn select_abi_variant_for(
    heap_limit: u32,
    remap: ViewRemapMode,
    wd1_view_start: bool,
    raw_views: u32,
    ls_stage: bool,
) -> Result<AbiVariant, String> {
    if wd1_view_start {
        return Err(
            "VICTORY_WD1_VIEW_START=1 active (replacement shaders assume zero raw-view start shift)"
                .to_owned(),
        );
    }
    if raw_views != 0 {
        return Err(format!(
            "raw_views={raw_views} active (replacement shaders do not bind raw-twin view ranges)"
        ));
    }
    if ls_stage {
        return match (heap_limit, remap) {
            (0 | ABI_NULL_SLOT, ViewRemapMode::Off) => Ok(AbiVariant::LsStage),
            (other_limit, other_remap) => Err(format!(
                "VICTORY_LS_STAGE=1 requires portable 1M view heap with remap=Off (got null_slot={other_limit}, remap={other_remap:?})"
            )),
        };
    }
    match (heap_limit, remap) {
        (0 | ABI_NULL_SLOT, ViewRemapMode::Off) => Ok(AbiVariant::PortableOff),
        (0 | ABI_NULL_SLOT, ViewRemapMode::Tail) => Ok(AbiVariant::PortableTail),
        (0 | ABI_NULL_SLOT, ViewRemapMode::TailRing) => Ok(AbiVariant::PortableTailRing),
        (ABI_WIDE_NULL_SLOT, ViewRemapMode::Off) => Ok(AbiVariant::WideOff),
        (_, ViewRemapMode::TableV3) => Err(
            "VICTORY_REMAP_VIEWS=v3/table (TableV3 t248) active; use off/tail/tail_ring for S11-B replacements"
                .to_owned(),
        ),
        (other_limit, other_remap) => Err(format!(
            "unsupported view-heap ABI (null_slot={other_limit}, remap={other_remap:?})"
        )),
    }
}

/// Non-staged wrapper for [`select_abi_variant_for`] (`ls_stage = false`).
pub fn select_abi_variant(
    heap_limit: u32,
    remap: ViewRemapMode,
    wd1_view_start: bool,
    raw_views: u32,
) -> Result<AbiVariant, String> {
    select_abi_variant_for(heap_limit, remap, wd1_view_start, raw_views, false)
}

fn current_abi_variant() -> Result<AbiVariant, String> {
    select_abi_variant_for(
        victory_shader::emit::view_heap_limit(),
        victory_shader::emit::view_remap_mode(),
        victory_shader::emit::wd1_view_start(),
        victory_shader::emit::raw_views(),
        victory_core::larp_bus::ls_stage_on(),
    )
}

fn warn_once(key: String, hash: &str, stage: &str, reason: &str) {
    let set = WARNED_REASONS.get_or_init(|| Mutex::new(HashSet::new()));
    let first = set.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
    if first {
        tracing::warn!(
            hash,
            stage,
            "VICTORY_LS_SHADER_REPLACE refused: {reason}; falling back to translator"
        );
    }
}

fn find_entry(hash: &str, stage: &str) -> Option<&'static EmbeddedShader> {
    EMBEDDED
        .iter()
        .find(|e| e.stage == stage && e.hash.eq_ignore_ascii_case(hash))
}

/// Returns whether `hash_prefix` (16 lowercase hex digits) matches one of the
/// 21 embedded non-RT replacement shaders (regardless of flag state).
pub fn has_hash(hash_prefix: &str) -> bool {
    EMBEDDED
        .iter()
        .any(|e| e.hash.eq_ignore_ascii_case(hash_prefix))
}

/// Pure lookup for unit testing and runtime dispatch (with explicit `ls_stage`).
pub fn lookup_with_ls(
    is_enabled: bool,
    hash: &str,
    stage: &str,
    heap_limit: u32,
    remap: ViewRemapMode,
    wd1_view_start: bool,
    raw_views: u32,
    ls_stage: bool,
) -> Option<&'static [u8]> {
    if !is_enabled {
        return None;
    }
    let entry = find_entry(hash, stage)?;
    let variant =
        select_abi_variant_for(heap_limit, remap, wd1_view_start, raw_views, ls_stage).ok()?;
    Some(entry.bytes_for(variant))
}

/// Pure lookup for unit testing and runtime dispatch (`ls_stage = false`).
pub fn lookup_with(
    is_enabled: bool,
    hash: &str,
    stage: &str,
    heap_limit: u32,
    remap: ViewRemapMode,
    wd1_view_start: bool,
    raw_views: u32,
) -> Option<&'static [u8]> {
    lookup_with_ls(
        is_enabled,
        hash,
        stage,
        heap_limit,
        remap,
        wd1_view_start,
        raw_views,
        false,
    )
}

/// Looks up the embedded DXIL bytes for `(hash, stage)` under the active
/// runtime ABI. Returns `None` when `VICTORY_LS_SHADER_REPLACE` is OFF (default).
pub fn lookup(hash: &str, stage: &str) -> Option<&'static [u8]> {
    if !enabled() {
        return None;
    }
    let entry = find_entry(hash, stage)?;
    let variant = current_abi_variant().ok()?;
    Some(entry.bytes_for(variant))
}

/// Returns a per-program BLAKE3 cache-key tag for `shader_cache` ONLY when
/// `VICTORY_LS_SHADER_REPLACE=1`, `hash_prefix` matches one of the 21 embedded
/// replacements, and the active ABI variant is compatible (including `ls_stage`).
pub(crate) fn cache_key_fingerprint_with_ls(
    is_enabled: bool,
    hash_prefix: &str,
    heap_limit: u32,
    remap: ViewRemapMode,
    wd1_view_start: bool,
    raw_views: u32,
    ls_stage: bool,
) -> Option<[u8; 32]> {
    if !is_enabled {
        return None;
    }
    let entry = EMBEDDED
        .iter()
        .find(|e| e.hash.eq_ignore_ascii_case(hash_prefix))?;
    let variant =
        select_abi_variant_for(heap_limit, remap, wd1_view_start, raw_views, ls_stage).ok()?;
    let mut h = blake3::Hasher::new();
    h.update(b"VICTORY_LS_SHADER_REPLACE=1\0");
    h.update(variant.label().as_bytes());
    h.update(b"\0");
    h.update(entry.bytes_for(variant));
    Some(*h.finalize().as_bytes())
}

/// Non-staged wrapper around [`cache_key_fingerprint_with_ls`].
pub(crate) fn cache_key_fingerprint_with(
    is_enabled: bool,
    hash_prefix: &str,
    heap_limit: u32,
    remap: ViewRemapMode,
    wd1_view_start: bool,
    raw_views: u32,
) -> Option<[u8; 32]> {
    cache_key_fingerprint_with_ls(
        is_enabled,
        hash_prefix,
        heap_limit,
        remap,
        wd1_view_start,
        raw_views,
        false,
    )
}

/// Runtime wrapper around [`cache_key_fingerprint_with_ls`].
pub(crate) fn cache_key_fingerprint(hash_prefix: &str) -> Option<[u8; 32]> {
    if !enabled() {
        return None;
    }
    cache_key_fingerprint_with_ls(
        true,
        hash_prefix,
        victory_shader::emit::view_heap_limit(),
        victory_shader::emit::view_remap_mode(),
        victory_shader::emit::wd1_view_start(),
        victory_shader::emit::raw_views(),
        victory_core::larp_bus::ls_stage_on(),
    )
}

/// Parses and validates a DXBC/DXIL replacement container and extracts its
/// `PSV0` resource bindings.
pub(crate) fn parse_container_bindings(
    bytes: &[u8],
    expected_kind: ShaderKind,
) -> Result<Vec<Binding>, String> {
    let c = Container::parse(bytes).map_err(|e| format!("DXBC container parse failed: {e}"))?;
    let header_size = u32::from_le_bytes(bytes[24..28].try_into().expect("DXBC header size")) as usize;
    if header_size != bytes.len() || c.raw.len() != bytes.len() {
        return Err(format!(
            "container size mismatch ({} bytes vs header {header_size}, raw {})",
            bytes.len(),
            c.raw.len()
        ));
    }
    let dxil = c
        .part(FourCC::DXIL)
        .ok_or_else(|| "container missing DXIL part".to_owned())?;
    let program =
        DxilProgram::parse(dxil.data).map_err(|e| format!("DXIL part parse failed: {e}"))?;
    if program.kind != expected_kind {
        return Err(format!(
            "DXIL stage mismatch: got {:?}, expected {expected_kind:?}",
            program.kind
        ));
    }
    if c.part(FourCC::RTS0).is_some() {
        return Err("container embeds its own root signature (RTS0)".to_owned());
    }
    parse_psv0_bindings(&c)
}

/// Parses `PSV0` resource binding records (`larp-gpu/src/shader_replace.rs:546-574`).
fn parse_psv0_bindings(c: &Container<'_>) -> Result<Vec<Binding>, String> {
    let psv = c
        .part(FourCC::PSV0)
        .ok_or_else(|| "container missing PSV0 part".to_owned())?
        .data;
    let word = |at: usize| -> Result<u32, String> {
        psv.get(at..at + 4)
            .map(|b| u32::from_le_bytes(b.try_into().expect("4 bytes")))
            .ok_or_else(|| "PSV0 part truncated".to_owned())
    };
    let info = word(0)? as usize;
    let count = word(4 + info)? as usize;
    if count == 0 {
        return Ok(Vec::new());
    }
    let stride = word(8 + info)? as usize;
    if stride < 16 {
        return Err(format!("PSV0 resource record stride too small ({stride})"));
    }
    (0..count)
        .map(|i| {
            let at = 12 + info + i * stride;
            Ok(Binding {
                kind: word(at)?,
                space: word(at + 4)?,
                lower: word(at + 8)?,
                upper: word(at + 12)?,
                structure: stride >= 24 && word(at + 16)? == KIND_STRUCTURE,
            })
        })
        .collect()
}

/// Whether Victory's `HostShader` root signature declares `register` for `b`.
pub(crate) fn declared(host: &HostShader, b: &Binding, register: u32) -> bool {
    let root = |slots: &[u8]| {
        b.space == ROOT_CBV_SPACE && u8::try_from(register).is_ok_and(|r| slots.contains(&r))
    };
    match b.kind {
        2 => {
            (b.space == USER_DATA_SPACE && register == 0 && host.user_data_dwords() > 0)
                || root(&host.root_cbvs)
        }
        4 => !b.structure && root(&host.root_srvs),
        7 => root(&host.root_uavs),
        1 => b.space == SAMPLER_SPACE && (register as usize) < host.static_samplers.len(),
        _ => false,
    }
}

/// Validates all `PSV0` bindings against `host`, returning the first undeclared
/// binding on mismatch.
pub(crate) fn check_bindings(host: &HostShader, bindings: &[Binding]) -> Result<(), Binding> {
    for &b in bindings {
        let unbounded = b.upper < b.lower || b.upper - b.lower >= 256;
        if unbounded || (b.lower..=b.upper).any(|r| !declared(host, &b, r)) {
            return Err(b);
        }
    }
    Ok(())
}

/// Swaps `host.dxil` with the embedded Victory-ABI non-RT replacement when
/// `VICTORY_LS_SHADER_REPLACE=1` and `(hash, stage)` matches.
///
/// Validates the DXBC/DXIL container and `PSV0` bindings against `host` before
/// mutating `host`. On any ABI or binding mismatch, warns once and leaves the
/// translated shader untouched.
pub fn apply(hash: &str, stage: &str, host: &mut HostShader) -> bool {
    if !enabled() {
        return false;
    }
    let Some(entry) = find_entry(hash, stage) else {
        return false;
    };
    let variant = match current_abi_variant() {
        Ok(v) => v,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            warn_once(format!("abi:{why}"), hash, stage, &why);
            return false;
        }
    };
    let bytes = entry.bytes_for(variant);
    let bindings = match parse_container_bindings(bytes, entry.kind) {
        Ok(b) => b,
        Err(why) => {
            REFUSED.fetch_add(1, Relaxed);
            warn_once(format!("parse:{}:{why}", entry.hash), hash, stage, &why);
            return false;
        }
    };
    if let Err(b) = check_bindings(host, &bindings) {
        REFUSED.fetch_add(1, Relaxed);
        let reason = format!(
            "binding {b} not declared by translated HostShader (user_data={} dwords, static_samplers={})",
            host.user_data_dwords(),
            host.static_samplers.len()
        );
        warn_once(format!("bind:{}:{b}", entry.hash), hash, stage, &reason);
        return false;
    }

    host.dxil = bytes.to_vec();
    // Match upstream Larp v1.2.0 `shader_replace.rs`: the replacement's own HLSL
    // reads its views directly (never unsigned half twins), and indexes table
    // slots directly in `ResourceDescriptorHeap` without decoding `BYTES_IN_HEAP`
    // bit 31 — so mark every table parameter as `EVERY_ENTRY` in `slot_views`
    // whenever `VICTORY_LS_STAGE=1`.
    host.half_views.clear();
    host.half_accesses = 0;
    if victory_core::larp_bus::ls_stage_on() {
        host.slot_views = host
            .user_data
            .iter()
            .filter(|u| u.root == victory_shader::RootType::Table)
            .map(|u| (u.slot, victory_shader::emit::EVERY_ENTRY))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
    }
    HITS.fetch_add(1, Relaxed);
    let served = SERVED_HASHES.get_or_init(|| Mutex::new(HashSet::new()));
    let first_serve = served
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(entry.hash);
    if first_serve {
        tracing::info!(
            hash = entry.hash,
            stage = entry.stage,
            rage_name = entry.rage_name,
            abi = variant.label(),
            size = bytes.len(),
            blake3 = %&blake3::hash(bytes).to_hex()[..16],
            "VICTORY_LS_SHADER_REPLACE: shader replaced"
        );
    }
    true
}

/// Returns `(hits, distinct_hashes_served, refused)` since process start.
pub fn counts() -> (u64, usize, u64) {
    let distinct = SERVED_HASHES
        .get()
        .map_or(0, |s| s.lock().unwrap_or_else(|e| e.into_inner()).len());
    (HITS.load(Relaxed), distinct, REFUSED.load(Relaxed))
}

/// Pure formatter for the §10 `diag_log::raw_line("LS:SHADER_REPLACE", ...)` line.
pub(crate) fn format_status_line(hits: u64, distinct: usize, refused: u64, abi: &str) -> String {
    format!(
        "[LS:SHADER_REPLACE] hits={hits} distinct={distinct}/{} refused={refused} abi={abi}",
        EMBEDDED.len()
    )
}

/// Periodic / change-driven summary line for `diag_log::raw_line("LS:SHADER_REPLACE", ...)`.
/// Returns `None` when `VICTORY_LS_SHADER_REPLACE` is OFF (strict zero-cost)
/// or when counters have not changed since the previous emission (zero spam).
#[cfg(windows)]
pub(crate) fn log_1s() -> Option<String> {
    if !enabled() {
        return None;
    }
    let (hits, distinct, refused) = counts();
    let prev_hits = LAST_LOGGED[0].load(Relaxed);
    let prev_refused = LAST_LOGGED[1].load(Relaxed);
    if hits == prev_hits && refused == prev_refused {
        return None;
    }
    LAST_LOGGED[0].store(hits, Relaxed);
    LAST_LOGGED[1].store(refused, Relaxed);
    let abi = match current_abi_variant() {
        Ok(v) => v.label(),
        Err(_) => "incompatible",
    };
    Some(format_status_line(hits, distinct, refused, abi))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use victory_shader::emit::{
        HostShader, RayQueries, StaticSampler, UserData, ViewRemapMode,
    };
    use victory_shader::{HwStage, RootType};

    use super::*;

    fn dummy_host_shader(stage: HwStage, user_data_dwords: u32, samplers: usize) -> HostShader {
        let user_data = (0..user_data_dwords)
            .map(|index| UserData {
                index,
                slot: 0,
                root: RootType::Table,
                dword: 0,
            })
            .collect();
        let static_samplers = (0..samplers)
            .map(|_| StaticSampler::from_words([0, 0, 0, 0]))
            .collect();
        HostShader {
            stage,
            dxil: vec![0xDE, 0xAD],
            user_data,
            samplers: vec![[0; 4]; samplers],
            static_samplers,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_indexed_views: Vec::new(),
            code_table: Vec::new(),
            ray_queries: RayQueries::default(),
            half_views: Vec::new(),
            half_accesses: 0,
            slot_views: Vec::new(),
        }
    }

    #[test]
    fn all_21_embedded_dxil_blobs_are_valid_unique_and_non_rt() {
        assert_eq!(EMBEDDED.len(), 21, "exact 21 non-RT HLSL shaders required");

        let mut seen_hashes = HashSet::new();
        let mut seen_u64 = HashSet::new();

        for entry in &EMBEDDED {
            assert_eq!(entry.hash.len(), 16, "hash must be 16 hex digits: {}", entry.hash);
            assert!(
                entry.hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "hash must be lowercase hex: {}",
                entry.hash
            );
            assert!(seen_hashes.insert(entry.hash), "duplicate hash {}", entry.hash);
            assert!(seen_u64.insert(entry.hash_u64), "duplicate hash_u64 {:016x}", entry.hash_u64);
            assert_eq!(
                u64::from_str_radix(entry.hash, 16).unwrap(),
                entry.hash_u64
            );

            for variant in [
                AbiVariant::PortableOff,
                AbiVariant::PortableTail,
                AbiVariant::PortableTailRing,
                AbiVariant::WideOff,
            ] {
                let bytes = entry.bytes_for(variant);
                assert!(
                    bytes.len() >= 32,
                    "{} ({:?}) DXIL unexpectedly small ({} B)",
                    entry.hash,
                    variant,
                    bytes.len()
                );
                assert_eq!(
                    &bytes[..4],
                    b"DXBC",
                    "{} ({:?}) missing DXBC magic",
                    entry.hash,
                    variant
                );
                let bindings = parse_container_bindings(bytes, entry.kind).unwrap_or_else(|e| {
                    panic!("{} ({:?}) container validation failed: {e}", entry.hash, variant)
                });
                // Victory ABI guarantee: ZERO t252/t253/t248/RTAS/UAV bindings;
                // ONLY b0 space0 (UserData) and s* space0 (immediate samplers).
                assert!(
                    bindings.iter().any(|b| b.kind == 2 && b.space == 0 && b.lower == 0),
                    "{} ({:?}) must bind UserData b0 space0",
                    entry.hash,
                    variant
                );
                for b in &bindings {
                    assert!(
                        !b.structure,
                        "{} ({:?}) unexpectedly binds RTAS {b}",
                        entry.hash,
                        variant
                    );
                    let ok = (b.kind == 2 && b.space == USER_DATA_SPACE && b.lower == 0 && b.upper == 0)
                        || (b.kind == 1 && b.space == SAMPLER_SPACE);
                    assert!(
                        ok,
                        "{} ({:?}) unexpected PSV0 binding {b} (Victory ABI prohibits t252/t253)",
                        entry.hash,
                        variant
                    );
                }
            }
        }

        // Must include v1.2.0 TV_GenerateTiles (fixes dark water blocks).
        assert!(
            seen_u64.contains(&0x1aa247ed3653b616),
            "missing v1.2.0 TV_GenerateTiles (1aa247ed3653b616)"
        );
        // Must include key non-RT shadow/water/pixel shaders.
        for must_have in [
            0x191ecaed66eea3b1u64, // CS_ShadowRenderTiledCascades
            0x6871d6e4b3ac9a10u64, // CS_TransmissionVolumetrics
            0x926c46bab3b86bd6u64, // CS_TransmissionVolumetricsSubmerged
            0xa10179ab7eda0dc3u64, // CS_TransmissionVolumetrics_VolumePortalsOnly
            0x7c649c422f6208e4u64, // PS_Composite
            0xc3f65a5eb6b8cbb3u64, // PS_FogVolumeProxy
        ] {
            assert!(seen_u64.contains(&must_have), "missing non-RT hash {must_have:016x}");
        }
        // Must EXCLUDE b8f3f7979d6bbc50 (handled by lds_batch) and RT hashes.
        for must_exclude in [
            0xb8f3f7979d6bbc50u64, // CS_WriteRasterClassificationResults (lds_batch)
            0x002e93a6cc2aa355u64, // CS_TraceShadowRays_Half (RT)
            0x07c93bfb77fecebbu64, // CS_TraceShadowRays_Full (RT)
            0x1250dc0656b3c091u64, // RTShadowTrace32 (RT)
            0x08e50a381bf0a55du64, // RaytraceVBuffer (RT)
            0x0f9382de73901605u64, // ScreenProbes_TraceRays (RT)
        ] {
            assert!(
                !seen_u64.contains(&must_exclude),
                "excluded hash {must_exclude:016x} must NOT be in S11-B table"
            );
        }
    }

    #[test]
    fn abi_constants_match_victory_shader_and_descriptor_host() {
        assert_eq!(ABI_PORTABLE_VIEW_HEAP_SIZE, 1_000_000);
        assert_eq!(ABI_NULL_SLOT, 999_999);
        assert_eq!(ABI_NULL_SLOT, victory_shader::emit::TAIL_REMAP_NULL_SLOT);
        assert_eq!(ABI_WIDE_VIEW_HEAP_SIZE, 2_097_152);
        assert_eq!(ABI_WIDE_NULL_SLOT, 2_097_151);
        assert_eq!(ABI_HEAP_VIEW_SLOT, ABI_NULL_SLOT);
        #[cfg(windows)]
        {
            assert_eq!(ABI_PORTABLE_VIEW_HEAP_SIZE, crate::descriptor::host::PORTABLE_VIEWS);
            assert_eq!(ABI_WIDE_VIEW_HEAP_SIZE, crate::descriptor::host::UNCAPPED_VIEWS);
        }
    }

    #[test]
    fn default_off_and_lookup_behavior() {
        assert!(!parse_enabled(None));
        assert!(!parse_enabled(Some("")));
        assert!(!parse_enabled(Some("0")));
        assert!(!parse_enabled(Some("off")));
        assert!(!parse_enabled(Some("false")));
        assert!(parse_enabled(Some("1")));
        assert!(parse_enabled(Some("on")));
        assert!(parse_enabled(Some("TRUE")));

        // Default OFF -> lookup returns None for every hash (including TV_GenerateTiles).
        if std::env::var_os(ENV_VAR).is_none() {
            assert!(lookup("1aa247ed3653b616", "compute").is_none());
            assert!(lookup("191ecaed66eea3b1", "compute").is_none());
        }
        assert!(
            lookup_with(false, "1aa247ed3653b616", "compute", ABI_NULL_SLOT, ViewRemapMode::Off, false, 0)
                .is_none()
        );
        // Enabled -> returns valid DXBC bytes for each supported ABI variant.
        for (limit, remap) in [
            (ABI_NULL_SLOT, ViewRemapMode::Off),
            (ABI_NULL_SLOT, ViewRemapMode::Tail),
            (ABI_NULL_SLOT, ViewRemapMode::TailRing),
            (ABI_WIDE_NULL_SLOT, ViewRemapMode::Off),
        ] {
            let dxil = lookup_with(true, "1aa247ed3653b616", "compute", limit, remap, false, 0)
                .expect("TV_GenerateTiles present");
            assert_eq!(&dxil[..4], b"DXBC");
        }
        // Incompatible ABI modes refuse cleanly (return None).
        assert!(
            lookup_with(true, "1aa247ed3653b616", "compute", ABI_NULL_SLOT, ViewRemapMode::TableV3, false, 0)
                .is_none()
        );
        assert!(
            lookup_with(true, "1aa247ed3653b616", "compute", ABI_NULL_SLOT, ViewRemapMode::Off, true, 0)
                .is_none()
        );
        assert!(
            lookup_with(true, "1aa247ed3653b616", "compute", ABI_WIDE_NULL_SLOT, ViewRemapMode::Off, false, 1 << 21)
                .is_none()
        );
        // Wrong stage returns None.
        assert!(
            lookup_with(true, "1aa247ed3653b616", "pixel", ABI_NULL_SLOT, ViewRemapMode::Off, false, 0)
                .is_none()
        );
    }

    #[test]
    fn psv0_binding_check_accepts_subset_and_refuses_missing_sampler_or_userdata() {
        let entry = find_entry("191ecaed66eea3b1", "compute").expect("shadow shader");
        let bindings = parse_container_bindings(entry.portable_off, entry.kind).unwrap();

        // 8 user-data dwords + 5 static samplers -> passes.
        let ok_host = dummy_host_shader(HwStage::Cs, 8, 5);
        assert!(check_bindings(&ok_host, &bindings).is_ok());

        // Missing sampler (only 4 instead of 5) -> refused!
        let missing_samp = dummy_host_shader(HwStage::Cs, 8, 4);
        assert!(check_bindings(&missing_samp, &bindings).is_err());

        // Missing user_data (0 dwords) -> refused!
        let missing_ud = dummy_host_shader(HwStage::Cs, 0, 5);
        assert!(check_bindings(&missing_ud, &bindings).is_err());
    }

    #[test]
    fn cache_key_fingerprint_is_none_when_off_or_unmatched_and_distinct_by_abi() {
        assert!(
            cache_key_fingerprint_with(false, "1aa247ed3653b616", ABI_NULL_SLOT, ViewRemapMode::Off, false, 0)
                .is_none()
        );
        assert!(
            cache_key_fingerprint_with(true, "deadbeefcafebabe", ABI_NULL_SLOT, ViewRemapMode::Off, false, 0)
                .is_none()
        );
        let k_off = cache_key_fingerprint_with(
            true,
            "1aa247ed3653b616",
            ABI_NULL_SLOT,
            ViewRemapMode::Off,
            false,
            0,
        )
        .unwrap();
        let k_tail = cache_key_fingerprint_with(
            true,
            "1aa247ed3653b616",
            ABI_NULL_SLOT,
            ViewRemapMode::Tail,
            false,
            0,
        )
        .unwrap();
        assert_ne!(k_off, k_tail, "different ABI remap variants must have distinct fingerprints");
    }

    #[test]
    fn ls_stage_all_21_embedded_blobs_bind_t252_and_select_cleanly() {
        assert_eq!(ABI_LS_STAGE_TITLE_LIMIT, 606_782);
        assert_eq!(ABI_LS_STAGE_HEAP_VIEW_SLOT, 606_783);
        assert_eq!(
            select_abi_variant_for(ABI_NULL_SLOT, ViewRemapMode::Off, false, 0, true),
            Ok(AbiVariant::LsStage)
        );
        assert!(
            select_abi_variant_for(ABI_WIDE_NULL_SLOT, ViewRemapMode::Off, false, 0, true).is_err()
        );
        assert!(
            select_abi_variant_for(ABI_NULL_SLOT, ViewRemapMode::Tail, false, 0, true).is_err()
        );
        for entry in &EMBEDDED {
            let bytes = entry.bytes_for(AbiVariant::LsStage);
            assert!(bytes.len() >= 32 && &bytes[..4] == b"DXBC");
            let bindings = parse_container_bindings(bytes, entry.kind).unwrap_or_else(|e| {
                panic!("{} (LsStage) container validation failed: {e}", entry.hash)
            });
            assert!(
                bindings.iter().any(|b| b.kind == 2 && b.space == 0 && b.lower == 0),
                "{} (LsStage) must bind UserData b0 space0",
                entry.hash
            );
            assert!(
                bindings.iter().any(|b| b.kind == 4 && b.space == ROOT_CBV_SPACE && b.lower == 252),
                "{} (LsStage) must bind table_lists t252 space1",
                entry.hash
            );
            for b in &bindings {
                assert!(!b.structure, "{} (LsStage) unexpectedly binds RTAS {b}", entry.hash);
                let ok = (b.kind == 2 && b.space == USER_DATA_SPACE && b.lower == 0 && b.upper == 0)
                    || (b.kind == 1 && b.space == SAMPLER_SPACE)
                    || (b.kind == 4
                        && b.space == ROOT_CBV_SPACE
                        && (b.lower == 252 || b.lower == 253)
                        && b.upper == b.lower);
                assert!(
                    ok,
                    "{} (LsStage) unexpected PSV0 binding {b}",
                    entry.hash
                );
            }
        }
        // PSV0 binding check must reject LsStage blob if host root_srvs omits t252/t253.
        let entry = find_entry("1aa247ed3653b616", "compute").expect("TV_GenerateTiles");
        let bindings = parse_container_bindings(entry.ls_stage, entry.kind).unwrap();
        let mut host = dummy_host_shader(HwStage::Cs, 8, 0);
        assert!(check_bindings(&host, &bindings).is_err());
        host.root_srvs = vec![252, 253];
        assert!(check_bindings(&host, &bindings).is_ok());

        let k_non_ls = cache_key_fingerprint_with_ls(
            true,
            "1aa247ed3653b616",
            ABI_NULL_SLOT,
            ViewRemapMode::Off,
            false,
            0,
            false,
        )
        .unwrap();
        let k_ls = cache_key_fingerprint_with_ls(
            true,
            "1aa247ed3653b616",
            ABI_NULL_SLOT,
            ViewRemapMode::Off,
            false,
            0,
            true,
        )
        .unwrap();
        assert_ne!(k_non_ls, k_ls, "LsStage and PortableOff cache fingerprints must differ");
    }

    #[test]
    fn status_line_format_matches_section_10() {
        let line = format_status_line(14, 7, 1, "portable_1m_tail");
        assert_eq!(
            line,
            "[LS:SHADER_REPLACE] hits=14 distinct=7/21 refused=1 abi=portable_1m_tail"
        );
    }
}
