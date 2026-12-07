//! Translated shaders kept on disk (decision 0003): under the configured
//! cache folder, keyed by the container's content and by the translator
//! (the BLAKE3 of its sources) and its settings, so a changed translator
//! never serves an old translation. Entries go through
//! `victory-pipeline`'s content-addressed cache, which writes them
//! atomically; an entry that does not read back is translated again.
//!
//! The entry is our own encoding of [`HostShader`]: a field added to it
//! must be added to `encode` and `decode` too (entries of older builds
//! are ignored anyway).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock, RwLock};
use std::sync::atomic::{AtomicU64, Ordering};

use victory_pipeline::{Cache, CacheKey, Converter};
use victory_shader::emit::{HostShader, StaticSampler, UserData};
use victory_shader::resource::RootIndexedView;
use victory_shader::{HwStage, RootType};

static CACHE: OnceLock<Cache> = OnceLock::new();
static HITS: AtomicU64 = AtomicU64::new(0);
static MISSES: AtomicU64 = AtomicU64::new(0);

/// Keeps translated shaders in `dir` from now on.
pub fn use_shader_cache(dir: PathBuf) {
    #[cfg(windows)]
    crate::pipeline::samplers::use_folder(dir.with_file_name("pipelines"));
    match Cache::open(dir) {
        Ok(cache) => {
            let _ = CACHE.set(cache);
        }
        Err(e) => tracing::warn!(error = %e, "no shader cache"),
    }
}

/// Shaders found in the cache and translated since the start.
pub(crate) fn counts() -> (u64, u64) {
    (HITS.load(Ordering::Relaxed), MISSES.load(Ordering::Relaxed))
}

/// The switches that pick the form of a translation, by name and value in its
/// key. Without them there, a run with `VICTORY_WAVE_WIDE=0` was served the
/// translations an earlier run of the same executable had cached with the
/// switch unset. Runs with `VICTORY_LOOPS_WAVE=0`, `VICTORY_LDS_FIRST_INIT=0`
/// (the water light's tests, #739), `VICTORY_LDS_INIT_HOIST=0`,
/// `VICTORY_HDR_CLAMP=0`, `VICTORY_SAMPLED_MARKS=1` or `VICTORY_DEFRAG=0` still
/// were. The other switches the translator reads are in the key another way or
/// change no translation: the tests check each of them.
const KEYED: [&str; 64] = [
    "VICTORY_WAVE_WIDE",
    "VICTORY_HWRT_MIN_T",
    "VICTORY_WATER_VOLUME_PORTALS",
    "VICTORY_WAVE_DEEP_SKIPS",
    "VICTORY_WAVE_OWN_BITS",
    "VICTORY_WAVE_LOCAL",
    "VICTORY_LDS_WRITE_ONLY_OK",
    "VICTORY_LDS_LAST_RESORT",
    "VICTORY_WAVE_WIDE_FALLBACK",
    "VICTORY_WAVE_WIDE_FALLBACK_SKIP",
    "VICTORY_F16_NEAREST",
    "VICTORY_FILTER_3D",
    "VICTORY_HELPER_OWN",
    "VICTORY_FIRSTLANE_OWN",
    "VICTORY_FIRST_HALF",
    "VICTORY_STRICT_JOINS",
    "VICTORY_UNIFORM_LOADS",
    "VICTORY_MESH_OUTPUT_STRICT",
    "VICTORY_BVH_FENCES",
    "VICTORY_BVH_BOUNDS",
    "VICTORY_BVH_MISS",
    "VICTORY_NAN_SCRUB",
    "VICTORY_MEMORY_NEAR",
    "VICTORY_MESH_LINK",
    "VICTORY_QUAD_DIVERGENT",
    "VICTORY_THREAD_TICKET",
    "VICTORY_LDS_LOOP_ATOMICS",
    "VICTORY_LDS_BOUNDS",
    "VICTORY_LDS_BOUNDS_EXEMPT",
    "VICTORY_LDS_MESH_FREE",
    "VICTORY_RAW_HIGH",
    "VICTORY_LOOPS_WAVE",
    "VICTORY_LDS_FIRST_INIT",
    "VICTORY_LDS_INIT_HOIST",
    "VICTORY_HDR_CLAMP",
    "VICTORY_SAMPLED_MARKS",
    "VICTORY_DEFRAG",
    "VICTORY_SAFE_SINGLE_WAVE",
    "VICTORY_CODE_TABLE_AFTER",
    "VICTORY_CODE_TABLE_PRIVATE",
    "VICTORY_WAVE_FOLDED",
    "VICTORY_WAVE_FOLDED_ONLY",
    "VICTORY_WAVE_FOLDED_SKIP",
    "VICTORY_WAVE_PAIR",
    "VICTORY_WAVE_PAIR_NOT",
    "VICTORY_PAIRED_LANES",
    "VICTORY_PAIRED_FOR",
    "VICTORY_MINMAX_NONZERO",
    "VICTORY_MED3_CLAMP",
    "VICTORY_EXACT64",
    "VICTORY_LDS_BATCH",
    "VICTORY_WAVE_FOLDED_FIRST",
    "VICTORY_PAIR_FIRST",
    "VICTORY_GUARD_LIVENESS",
    "VICTORY_WD1_WAVE64_FOLD",
    "VICTORY_WD1_CUBE_ARRAY",
    "VICTORY_WD1_VIEW_START",
    "VICTORY_WD1_SAMPLE_OFFSETS",
    "VICTORY_WD1_NAN_FIX",
    "VICTORY_WD1_SHADOW_RAYS_OCCLUDE",
    "VICTORY_W3_FINITE_MAX_MIN",
    "VICTORY_W3_MED3_FRACT",
    "VICTORY_W3_WIDE_LOADS",
    "VICTORY_W6_CULL_WIDE",
];

/// What identifies a translation beside its container: the translator
/// (the BLAKE3 of its sources, `build.rs`), the settings it runs with, and
/// what it was told of the host. Not our executable: a rebuild of anything
/// else used to translate every shader again.
fn build() -> [u8; 32] {
    // The view heap's null slot differs by host GPU: a translation cached
    // without the clamp must not be served (`host_settings` below).
    crate::descriptor::host::probe_view_limit();
    static FIXED: OnceLock<Vec<u8>> = OnceLock::new();
    let fixed = FIXED.get_or_init(|| {
        let limit = victory_shader::emit::loop_limit();
        if limit != victory_shader::emit::DEFAULT_LOOP_LIMIT {
            tracing::warn!(
                limit,
                "VICTORY_SHADER_LOOP_LIMIT: translated loops stop sooner"
            );
        }
        let mut bytes = env!("VICTORY_TRANSLATOR").as_bytes().to_vec();
        bytes.extend_from_slice(&limit.to_le_bytes());
        // Which group barriers wait is part of the translation too.
        bytes.push(victory_shader::emit::group_sync());
        // So are the switches that pick the form of a translation ([`KEYED`]).
        #[cfg(feature = "diagnostics")]
        let bypass_active = phase0_bypass_active();
        #[cfg(not(feature = "diagnostics"))]
        let bypass_active = false;
        for name in KEYED {
            // Default-OFF Wave W3/W6 shader switches leave the cache key
            // byte-for-byte unchanged when unset, empty, or `"0"`.
            if name.starts_with("VICTORY_W3_") || name.starts_with("VICTORY_W6_") {
                if let Some(v) = std::env::var_os(name).filter(|v| !v.is_empty() && v != "0") {
                    bytes.extend_from_slice(name.as_bytes());
                    append_setting_value(&mut bytes, Some(&v));
                }
                continue;
            }
            bytes.extend_from_slice(name.as_bytes());
            if bypass_active && matches!(name, "VICTORY_PAIRED_FOR" | "VICTORY_WAVE_PAIR_NOT" | "VICTORY_WAVE_PAIR") {
                append_setting_value(&mut bytes, None);
            } else if bypass_active && name == "VICTORY_PAIRED_LANES" {
                append_setting_value(&mut bytes, Some(std::ffi::OsStr::new("1")));
            } else {
                append_setting_value(&mut bytes, std::env::var_os(name).as_deref());
            }
        }
        // `VICTORY_BVH_MISS` is in that list by its value, but whether rays
        // miss every node is that and the title's builder being off
        // (`victory_shader::emit::bvh_miss`). `victory play` sets the switch
        // always and the menu's RAY TRACING sets the builder: under one key
        // a run with the builder was served the translations of the runs
        // without it, and a run without it those of a run with. Keyed only
        // where the switch is set: the caches of runs without it are what
        // they were.
        if std::env::var_os("VICTORY_BVH_MISS").is_some_and(|v| v == "1") || victory_shader::emit::hw_rt() {
            bytes.extend_from_slice(if victory_shader::emit::bvh_miss() { b"rays miss every node\0".as_slice() } else { b"rays walk: the builder runs\0" });
        }
        // So is whether pixel programs keep the console's early depth test
        // (`VICTORY_EARLY_DEPTH=1`): only while it is on, so that the
        // translations cached without it are still served without it.
        if victory_shader::emit::early_depth() {
            tracing::info!(
                "VICTORY_EARLY_DEPTH=1: pixel programs whose console code tests depth before them get the host's early depth-stencil test"
            );
            bytes.extend_from_slice(b"VICTORY_EARLY_DEPTH=1");
            bytes.push(0);
        }
        // And the NaN scrub (`VICTORY_NAN_SCRUB=1`), only while it is on, as above.
        if std::env::var_os("VICTORY_NAN_SCRUB").is_some_and(|v| v == "1") {
            bytes.extend_from_slice(b"VICTORY_NAN_SCRUB=1");
            bytes.push(0);
        }
        // And sampled-slot marks (`VICTORY_SAMPLED_MARKS=1`): shaders translated
        // with root UAV `u251` (`SLOT_SAMPLED`) must never be served when the
        // switch is off, or `draw` leaves the root UAV unbound and the GPU faults.
        if victory_shader::emit::sampled_marks_on() {
            bytes.extend_from_slice(b"VICTORY_SAMPLED_MARKS=1");
            bytes.push(0);
        }
        // And which clean-up passes ran over the translated code.
        bytes.extend_from_slice(&victory_shader::emit::shader_opt().to_le_bytes());
        // Ray-tracing node tests answering no hit (`VICTORY_BVH_NO_HIT=1`,
        // opt-in; off by default and never active with `VICTORY_BVH_BUILDER=1`).
        // Keyed only when active so default full-traversal caches stay valid.
        if victory_shader::emit::bvh_no_hit() {
            bytes.extend_from_slice(b"VICTORY_BVH_NO_HIT=1\0");
        }
        // Renderer port 5 (`VICTORY_PORT_CBV=1`): constant buffers read as raw
        // bytes. Only when on, so the translations cached without it keep
        // their key.
        if victory_shader::emit::constants_raw() {
            bytes.extend_from_slice(b"VICTORY_PORT_CBV=1");
        }
        // Fast-float lowering / DXIL FastMathFlags (`VICTORY_FAST_FLOAT`).
        // Keyed only when non-zero so default caches stay valid.
        let ff = victory_shader::emit::fast_float();
        if ff != 0 {
            bytes.extend_from_slice(b"VICTORY_FAST_FLOAT=");
            bytes.extend_from_slice(&ff.to_le_bytes());
        }
        // Hardware ray tracing (`VICTORY_HW_RT=1`): traversal loops lifted to
        // `RayQuery`. Only when on, so default caches stay valid.
        if victory_shader::emit::hw_rt() {
            bytes.extend_from_slice(b"VICTORY_HW_RT=1\0");
            // `VICTORY_HW_RT_LIFT=0` (diagnostic): no loop lifted. Only when
            // set, so the lifted translations keep their key.
            if !victory_shader::emit::hw_rt_lift() {
                bytes.extend_from_slice(b"VICTORY_HW_RT_LIFT=0\0");
            }
        }
        // Wave W2 ped decoration-bake mesh parity (`VICTORY_W2_BAKE_PARITY`):
        // keyed only when mesh parity is active so default `=0` caches stay valid.
        if victory_shader::emit::w2_bake_parity_mesh() {
            bytes.extend_from_slice(b"VICTORY_W2_BAKE_PARITY=mesh\0");
        }
        if victory_shader::emit::darner_shader_parity() {
            bytes.extend_from_slice(b"VICTORY_DARNER_SHADER_PARITY=1\0");
        }
        // Larp shader translator upgrades (`VICTORY_LS_SHADERS=1`, default OFF):
        // keyed ONLY when enabled so the default-OFF cache key is 100% unchanged.
        if victory_shader::emit::ls_shaders() {
            tracing::info!(
                "VICTORY_LS_SHADERS on: larp shader translator upgrades (counted 1024-sample loops, quality-safe by_hash rules, alike/made/halves/key, CRLF-stable src_hash)"
            );
            bytes.extend_from_slice(b"VICTORY_LS_SHADERS=1\0");
            bytes.extend_from_slice(victory_shader::SOURCES.as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(victory_shader::emit::key::revisions_digest().as_bytes());
            bytes.push(0);
        }
        // Upstream larp v1.2.0 visual/correctness fixes (`VICTORY_LS_SHADERS_V120`,
        // `VICTORY_LS_SHADOW_PAIRS`, `VICTORY_LS_UINT_BUFFER`, all default OFF):
        // keyed ONLY when enabled so the default-OFF cache key is 100% unchanged.
        let ls_v120 = victory_shader::emit::ls_shaders_v120();
        let ls_shadow_pairs = victory_shader::emit::ls_shadow_pairs();
        let ls_uint_buffer = victory_shader::emit::ls_uint_buffer();
        if ls_v120 || ls_shadow_pairs || ls_uint_buffer {
            let mut active = Vec::new();
            if ls_v120 {
                bytes.extend_from_slice(b"VICTORY_LS_SHADERS_V120=1\0");
                active.push("v120(textureLoad.i32,split_join,heap_int_atomics,permlane_passthrough,skip_procedural_rq,perm_tree,water_local_waves)");
            }
            if ls_shadow_pairs {
                bytes.extend_from_slice(b"VICTORY_LS_SHADOW_PAIRS=1\0");
                active.push("shadow_pairs(0x804b342cb4b9d1e9:LanePairs)");
            }
            if ls_uint_buffer {
                bytes.extend_from_slice(b"VICTORY_LS_UINT_BUFFER=1\0");
                active.push("uint_buffer(3_classifiers:R32_UINT)");
            }
            tracing::info!(
                "VICTORY_LS_SHADERS_V120 on: {}",
                active.join(", ")
            );
        }
        // S8 (`VICTORY_LS_STAGE=1`, default OFF): keyed ONLY when enabled so the
        // default-OFF shader cache key stays 100% byte-for-byte unchanged.
        if victory_shader::emit::ls_stage() {
            bytes.extend_from_slice(b"VICTORY_LS_STAGE=1\0");
            bytes.extend_from_slice(&victory_shader::emit::view_title_limit().to_le_bytes());
        }
        match victory_shader::emit::view_remap_mode() {
            victory_shader::emit::ViewRemapMode::Off => {}
            victory_shader::emit::ViewRemapMode::Tail => {
                bytes.extend_from_slice(b"VICTORY_REMAP_VIEWS=tail_v1\0");
            }
            victory_shader::emit::ViewRemapMode::TableV3 => {
                bytes.extend_from_slice(b"VICTORY_REMAP_VIEWS=1\0");
            }
            victory_shader::emit::ViewRemapMode::TailRing => {
                bytes.extend_from_slice(b"VICTORY_REMAP_VIEWS=tail_ring_v1\0");
            }
        }
        bytes
    });
    let mut hash = blake3::Hasher::new();
    hash.update(fixed);
    for value in victory_shader::emit::host_settings() {
        hash.update(&value.to_le_bytes());
    }
    match victory_shader::emit::view_remap_mode() {
        victory_shader::emit::ViewRemapMode::Off => {}
        victory_shader::emit::ViewRemapMode::Tail => {
            hash.update(b"VICTORY_REMAP_VIEWS=tail_v1\0");
        }
        victory_shader::emit::ViewRemapMode::TableV3 => {
            hash.update(b"VICTORY_REMAP_VIEWS=1\0");
        }
        victory_shader::emit::ViewRemapMode::TailRing => {
            hash.update(b"VICTORY_REMAP_VIEWS=tail_ring_v1\0");
        }
    }
    *hash.finalize().as_bytes()
}

/// Unset can select a built-in policy while an explicitly empty value opts out.
/// Encode presence separately. Environment values cannot contain a NUL.
fn append_setting_value(bytes: &mut Vec<u8>, value: Option<&std::ffi::OsStr>) {
    bytes.push(b'=');
    bytes.push(u8::from(value.is_some()));
    if let Some(value) = value {
        bytes.extend_from_slice(value.as_encoded_bytes());
    }
    bytes.push(0);
}

#[cfg(feature = "diagnostics")]
fn phase0_bypass_list() -> &'static Vec<String> {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| {
        std::env::var("VICTORY_PHASE0_SHADER_BYPASS")
            .unwrap_or_default()
            .split([',', ';', ' '])
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| s.len() >= 8)
            .collect()
    })
}

#[cfg(feature = "diagnostics")]
fn phase0_bypass_active() -> bool {
    !phase0_bypass_list().is_empty()
}

#[cfg(feature = "diagnostics")]
fn phase0_should_bypass(container: &[u8]) -> bool {
    let list = phase0_bypass_list();
    if list.is_empty() {
        return false;
    }
    let hex = blake3::hash(container).to_hex();
    let h = hex.as_str();
    list.iter().any(|p| h.starts_with(p.as_str()))
}

#[cfg(feature = "diagnostics")]
fn phase0_maybe_dump_container(container: &[u8]) {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    let Some(dir) = DIR.get_or_init(|| {
        let d = std::env::var_os("VICTORY_DUMP_CONTAINERS").filter(|v| !v.is_empty()).map(std::path::PathBuf::from)?;
        let _ = std::fs::create_dir_all(&d);
        Some(d)
    }) else {
        return;
    };
    static SEEN: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    let hash = blake3::hash(container).to_hex()[..16].to_owned();
    let seen = SEEN.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    {
        let mut g = seen.lock().unwrap_or_else(|e| e.into_inner());
        if !g.insert(hash.clone()) {
            return;
        }
    }
    let path = dir.join(format!("{hash}.bin"));
    if !path.exists() {
        let _ = std::fs::write(&path, container);
    }
}

/// What tells one set of translations from another ([`build`]).
pub(crate) fn translation() -> [u8; 32] {
    build()
}

/// Puts the translation of `container` into the cache before any title asks
/// for it (`victory shaders`): whether it was there already, or why it does
/// not translate. The host is opened first, as a run does: what the card
/// can do decides the form of some programs.
pub fn precompile(container: &[u8]) -> Result<bool, String> {
    let _ = crate::host::host();
    let misses = MISSES.load(Ordering::Relaxed);
    host_shader(container)?;
    // (Counts other threads' misses too: the caller only adds them up.)
    Ok(MISSES.load(Ordering::Relaxed) == misses)
}

/// Translations the pipeline workers run at once, when
/// `VICTORY_TRANSLATE_JOBS` is set: `n`, or `auto` for the host's
/// processors less the title's (an Xbox Series title has 7 cores, 14
/// threads), at least one. Unset, the workers translate as many as they
/// are. The title's own threads never wait here: a draw that asks for a
/// shader first translates it at once.
const TITLE_THREADS: usize = 14;

struct Turns {
    limit: usize,
    busy: Mutex<usize>,
    free: Condvar,
}

struct Turn<'a>(&'a Turns);

impl Turns {
    fn new(limit: usize) -> Self {
        Self { limit: limit.max(1), busy: Mutex::new(0), free: Condvar::new() }
    }

    fn take(&self) -> Turn<'_> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        while *busy >= self.limit {
            busy = self.free.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        *busy += 1;
        Turn(self)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        self.0.free.notify_one();
    }
}

/// A turn to translate when this is a pipeline worker (`pipeline::make` or
/// `pipeline::ls_make`) and `VICTORY_TRANSLATE_JOBS` asks for a limit.
fn worker_turn() -> Option<Turn<'static>> {
    static TURNS: OnceLock<Option<Turns>> = OnceLock::new();
    if !crate::compilemem::is_pipeline_worker_thread() {
        return None;
    }
    let turns = TURNS.get_or_init(|| {
        let asked = std::env::var("VICTORY_TRANSLATE_JOBS").ok()?;
        let processors = std::thread::available_parallelism().map_or(2, |n| n.get());
        let limit = match asked.trim() {
            "auto" => processors.saturating_sub(TITLE_THREADS),
            n => n.parse().ok()?,
        };
        tracing::info!(limit = limit.max(1), "translations at once on the pipeline workers");
        Some(Turns::new(limit))
    });
    turns.as_ref().map(Turns::take)
}

/// The translation of a console shader container, from the cache when
/// there is one.
pub(crate) fn host_shader(container: &[u8]) -> Result<HostShader, String> {
    shader_variant(container, None)
}

pub(crate) enum MeshLink<'a> {
    Pixel { masked: bool },
    Mesh(Option<&'a [u8]>),
}

pub(crate) fn linked_shader(container: &[u8], link: MeshLink<'_>) -> Result<HostShader, String> {
    shader_variant(container, Some(link))
}

/// The translation of a pixel shader container for draws under the
/// console's sample mask (`victory_shader::emit::with_pixel_mask`), cached
/// apart from its plain one.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn host_shader_masked(container: &[u8]) -> Result<HostShader, String> {
    shader_variant_as(container, None, true)
}

fn shader_variant(container: &[u8], link: Option<MeshLink<'_>>) -> Result<HostShader, String> {
    shader_variant_as(container, link, false)
}

fn variant_masked(link: Option<&MeshLink<'_>>, masked: bool) -> bool {
    masked || matches!(link, Some(MeshLink::Pixel { masked: true }))
}

fn variant_key(
    base: [u8; 32],
    link: Option<&MeshLink<'_>>,
    masked: bool,
) -> [u8; 32] {
    let masked = variant_masked(link, masked);
    let mut key = base;
    if let Some(link) = link {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&key);
        match link {
            MeshLink::Pixel { .. } => {
                hasher.update(b"linked pixel");
            }
            MeshLink::Mesh(pixel) => {
                hasher.update(b"linked mesh");
                if let Some(pixel) = pixel {
                    hasher.update(pixel);
                }
            }
        }
        key = *hasher.finalize().as_bytes();
    }
    if masked {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&key);
        hasher.update(b"pixel-mask");
        key = *hasher.finalize().as_bytes();
    }
    key
}

fn mix_shader_replace_key(key: [u8; 32], replace_fp: Option<[u8; 32]>) -> [u8; 32] {
    let Some(fp) = replace_fp else {
        return key;
    };
    let mut hasher = blake3::Hasher::new();
    hasher.update(&key);
    hasher.update(b"ls_shader_replace\0");
    hasher.update(&fp);
    *hasher.finalize().as_bytes()
}

fn shader_variant_as(container: &[u8], link: Option<MeshLink<'_>>, masked: bool) -> Result<HostShader, String> {
    let masked = variant_masked(link.as_ref(), masked);
    use victory_shader::emit;
    // (The container's name as run logs give it, for the settings that name programs.)
    let translate = |c: &[u8]| {
        let _turn = worker_turn();
        let hash = blake3::hash(c).to_hex();
        let run = || match &link {
            None => emit::translate(c),
            Some(MeshLink::Pixel { .. }) => emit::link_pixel(c),
            Some(MeshLink::Mesh(pixel)) => emit::link_mesh(c, *pixel),
        };
        emit::with_program(&hash[..16], || {
            let out = if masked { emit::with_pixel_mask(run) } else { run() };
            // (The programs still held to their header's LDS size, to find the face ones
            // missing from the exempt list.)
            #[cfg(feature = "diagnostics")]
            if emit::lds_clamped() > 0 {
                tracing::info!(
                    shader = %&hash[..16],
                    accesses = emit::lds_clamped(),
                    mesh = emit::lds_clamped_mesh(),
                    "LDS bounds kept"
                );
            }
            out
        })
        .map_err(|e| e.to_string())
    };
    let mut key = variant_key(build(), link.as_ref(), masked);
    if emit::any_ls_rules_active() {
        let rules = emit::rules_for(container);
        if rules != emit::NO_RULES {
            let mut hasher = blake3::Hasher::new();
            hasher.update(&key);
            hasher.update(b"by_hash_rules\0");
            hasher.update(&rules);
            key = *hasher.finalize().as_bytes();
        }
    }
    // S11-B (`VICTORY_LS_SHADER_REPLACE=1`, default OFF): separate cache key
    // ONLY for the 21 matched non-RT hashes when enabled; default-OFF and all
    // other shaders keep their cache key 100% byte-for-byte unchanged.
    if !masked && link.is_none() && crate::shader_replace::enabled() {
        let hash_hex = blake3::hash(container).to_hex();
        key = mix_shader_replace_key(
            key,
            crate::shader_replace::cache_key_fingerprint(&hash_hex[..16]),
        );
    }
    #[cfg(feature = "diagnostics")]
    let bypass_this = if link.is_none() {
        phase0_maybe_dump_container(container);
        phase0_should_bypass(container)
    } else {
        false
    };
    #[cfg(not(feature = "diagnostics"))]
    let bypass_this = false;
    let shader = if bypass_this {
        let hash = blake3::hash(container).to_hex();
        let sh = translate(container)?;
        tracing::info!(shader = %&hash[..16], stage = ?sh.stage, dxil_bytes = sh.dxil.len(), "PHASE0_SHADER_BYPASS translated uncached");
        sh
    } else {
        match CACHE.get() {
            Some(cache) => cached(cache, &key, container, translate),
            None => translate(container),
        }?
    };
    // Its static samplers into the list every process makes them from.
    #[cfg(windows)]
    crate::pipeline::samplers::know(&shader.static_samplers);
    Ok(shader)
}

/// The cache entry's converter: the build and the container in, the
/// encoded translation out, retaining the shader for the caller.
struct Translate<F> {
    translate: F,
    produced: Mutex<Option<HostShader>>,
}

impl<F: Fn(&[u8]) -> Result<HostShader, String> + Send + Sync> Converter for Translate<F> {
    fn id(&self) -> &'static str {
        "shader.dxil"
    }
    fn version(&self) -> u32 {
        // The build fingerprint in the input does the versioning.
        1
    }
    fn convert(&self, input: &[u8]) -> anyhow::Result<Vec<u8>> {
        let shader = (self.translate)(&input[32..]).map_err(anyhow::Error::msg)?;
        let encoded = encode(&shader);
        *self.produced.lock().unwrap_or_else(|e| e.into_inner()) = Some(shader);
        Ok(encoded)
    }
}

struct MemoryEntry {
    last_used: AtomicU64,
    len: u64,
    shader: HostShader,
}

static MEMORY_CACHE: OnceLock<RwLock<HashMap<PathBuf, MemoryEntry>>> = OnceLock::new();
static MEMORY_CLOCK: AtomicU64 = AtomicU64::new(1);

fn memory_cache() -> &'static RwLock<HashMap<PathBuf, MemoryEntry>> {
    MEMORY_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Optional in-memory `HostShader` LRU capacity (`VICTORY_SHADER_MEM_CACHE=N`,
/// default `0` = OFF so zero extra RAM is retained unless explicitly enabled).
fn mem_cache_cap() -> usize {
    static CAP: OnceLock<usize> = OnceLock::new();
    *CAP.get_or_init(|| {
        std::env::var("VICTORY_SHADER_MEM_CACHE")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0)
    })
}

fn insert_lru(mem: &mut HashMap<PathBuf, MemoryEntry>, cap: usize, path: PathBuf, len: u64, shader: HostShader) {
    if cap == 0 {
        return;
    }
    let stamp = MEMORY_CLOCK.fetch_add(1, Ordering::Relaxed);
    if !mem.contains_key(&path)
        && mem.len() >= cap
        && let Some(victim) = mem
            .iter()
            .min_by_key(|(_, entry)| entry.last_used.load(Ordering::Relaxed))
            .map(|(k, _)| k.clone())
    {
        mem.remove(&victim);
    }
    mem.insert(
        path,
        MemoryEntry {
            last_used: AtomicU64::new(stamp),
            len,
            shader,
        },
    );
}

fn memory_cache_insert(path: PathBuf, len: u64, shader: HostShader) {
    let cap = mem_cache_cap();
    if cap == 0 {
        return;
    }
    let mut mem = memory_cache().write().unwrap_or_else(|e| e.into_inner());
    insert_lru(&mut mem, cap, path, len, shader);
}

fn cache_key_for(build: &[u8; 32], container: &[u8]) -> CacheKey {
    struct Probe;
    impl Converter for Probe {
        fn id(&self) -> &'static str {
            "shader.dxil"
        }
        fn version(&self) -> u32 {
            1
        }
        fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
            unreachable!()
        }
    }
    CacheKey::from_parts(&Probe, &[build, container])
}

fn try_read_cached(path: &Path, cap: usize, hits: &AtomicU64) -> Option<HostShader> {
    if cap > 0
        && let Ok(meta) = std::fs::metadata(path)
        && meta.is_file()
    {
        let hit = {
            let mem = memory_cache().read().unwrap_or_else(|e| e.into_inner());
            mem.get(path).and_then(|entry| {
                if entry.len == meta.len()
                    && (victory_shader::emit::sampled_marks_on()
                        || !entry.shader.root_uavs.contains(&victory_shader::emit::SLOT_SAMPLED))
                {
                    entry
                        .last_used
                        .store(MEMORY_CLOCK.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
                    Some(entry.shader.clone())
                } else {
                    None
                }
            })
        };
        if let Some(hit) = hit {
            hits.fetch_add(1, Ordering::Relaxed);
            return Some(hit);
        }
    }
    if let Some(bytes) = std::fs::read(path).ok()
        && let Some(shader) = decode(&bytes)
    {
        if !victory_shader::emit::sampled_marks_on()
            && shader.root_uavs.contains(&victory_shader::emit::SLOT_SAMPLED)
        {
            tracing::debug!(
                path = %path.display(),
                "shader cache entry carries SLOT_SAMPLED while VICTORY_SAMPLED_MARKS=0; translating again"
            );
            let _ = std::fs::remove_file(path);
        } else {
            hits.fetch_add(1, Ordering::Relaxed);
            tracing::debug!(path = %path.display(), "shader from the cache");
            if cap > 0 {
                memory_cache_insert(path.to_path_buf(), bytes.len() as u64, shader.clone());
            }
            return Some(shader);
        }
    }
    None
}

fn cached(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    cached_with_counts(cache, build, container, &HITS, &MISSES, translate)
}

fn cached_with_counts(
    cache: &Cache,
    build: &[u8; 32],
    container: &[u8],
    hits: &AtomicU64,
    misses: &AtomicU64,
    translate: impl Fn(&[u8]) -> Result<HostShader, String> + Send + Sync,
) -> Result<HostShader, String> {
    let key = cache_key_for(build, container);
    let path = cache.path_for(&key);
    let cap = mem_cache_cap();
    if let Some(shader) = try_read_cached(&path, cap, hits) {
        return Ok(shader);
    }

    // Single-flight deduplication (#687): concurrent misses on the same shader
    // share one translation instead of duplicating DXC/translator work.
    let translate_on_miss = |entry_path: &Path| -> Result<HostShader, String> {
        if let Some(shader) = try_read_cached(entry_path, cap, hits) {
            return Ok(shader);
        }
        let input = [&build[..], container].concat();
        let mut converter = Translate {
            translate: &translate,
            produced: Mutex::new(None),
        };
        let published = cache.convert_and_store(&key, &converter, &input);
        if let Some(shader) = converter
            .produced
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            misses.fetch_add(1, Ordering::Relaxed);
            if cap > 0
                && published.is_ok()
                && let Ok(meta) = std::fs::metadata(entry_path)
                && meta.is_file()
            {
                memory_cache_insert(entry_path.to_path_buf(), meta.len(), shader.clone());
            }
            match published {
                Ok(()) => tracing::debug!(path = %entry_path.display(), "shader translated and cached"),
                Err(error) => tracing::debug!(path = %entry_path.display(), %error, "shader translated, cache write failed"),
            }
            return Ok(shader);
        }
        Err(format!("{:#}", published.expect_err("successful conversion retains its shader")))
    };

    match cache.with_flight(&key, |flight_path| translate_on_miss(flight_path)) {
        Ok(result) => result,
        Err(_) => translate_on_miss(&path),
    }
}

const MAGIC: &[u8; 4] = b"VSH1";
const STAGES: [HwStage; 8] = [
    HwStage::Ls,
    HwStage::Hs,
    HwStage::Es,
    HwStage::Gs,
    HwStage::Vs,
    HwStage::Ps,
    HwStage::Ms,
    HwStage::Cs,
];

fn root_code(r: RootType) -> u32 {
    match r {
        RootType::Constants => 0,
        RootType::Descriptor => 1,
        RootType::Table => 2,
        RootType::ImmediateSampler => 3,
        RootType::ResourceHeap => 4,
        RootType::SamplerHeap => 5,
        RootType::Other(x) => 6 + x,
    }
}

fn root_type(code: u32) -> RootType {
    match code {
        0 => RootType::Constants,
        1 => RootType::Descriptor,
        2 => RootType::Table,
        3 => RootType::ImmediateSampler,
        4 => RootType::ResourceHeap,
        5 => RootType::SamplerHeap,
        x => RootType::Other(x - 6),
    }
}

/// Exact VSH1 serialized size: eleven fixed words, byte payloads and records.
fn encoded_len(s: &HostShader) -> usize {
    44 + s.dxil.len()
        + 16 * s.user_data.len()
        + 16 * s.samplers.len()
        + 40 * s.static_samplers.len()
        + s.root_cbvs.len()
        + s.root_srvs.len()
        + s.root_uavs.len()
        + 20 * s.root_indexed_views.len()
        + 4 * s.code_table.len()
        + ray_queries_len(&s.ray_queries)
}

/// With `VICTORY_HW_RT=1`: the ray queries' record after the rest, none for
/// a program without any (so the entries of every other one are as before).
fn ray_queries_len(q: &victory_shader::emit::RayQueries) -> usize {
    if *q == victory_shader::emit::RayQueries::default() {
        return 0;
    }
    16 + 12 * q.tlas_srvs.len() + q.why.as_ref().map_or(0, String::len)
}

/// Little-endian words and length-prefixed lists.
fn encode(s: &HostShader) -> Vec<u8> {
    // Allocate once; avoid growing and copying a potentially large DXIL
    // payload when its metadata is appended.
    let mut out = Vec::with_capacity(encoded_len(s));
    out.extend_from_slice(MAGIC);
    let word = |out: &mut Vec<u8>, v: u32| out.extend(v.to_le_bytes());
    let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u32;
    word(&mut out, stage);
    word(&mut out, s.dxil.len() as u32);
    out.extend(&s.dxil);
    word(&mut out, s.user_data.len() as u32);
    for u in &s.user_data {
        for v in [u.index, u32::from(u.slot), root_code(u.root), u.dword] {
            word(&mut out, v);
        }
    }
    word(&mut out, s.samplers.len() as u32);
    for sampler in &s.samplers {
        for &v in sampler {
            word(&mut out, v);
        }
    }
    word(&mut out, s.static_samplers.len() as u32);
    for t in &s.static_samplers {
        let [u, v, w] = t.address;
        let words = [
            t.filter,
            u,
            v,
            w,
            t.mip_lod_bias.to_bits(),
            t.max_anisotropy,
            t.comparison,
            t.border,
            t.min_lod.to_bits(),
            t.max_lod.to_bits(),
        ];
        for v in words {
            word(&mut out, v);
        }
    }
    for slots in [&s.root_cbvs, &s.root_srvs, &s.root_uavs] {
        word(&mut out, slots.len() as u32);
        out.extend(slots);
    }
    word(&mut out, s.root_indexed_views.len() as u32);
    for view in &s.root_indexed_views {
        for value in [
            u32::from(view.table_slot),
            u32::from(view.constant_slot),
            view.constant_dword,
            view.byte_offset,
            u32::from(view.shift),
        ] {
            word(&mut out, value);
        }
    }
    word(&mut out, s.code_table.len() as u32);
    for &w in &s.code_table {
        word(&mut out, w);
    }
    let q = &s.ray_queries;
    if ray_queries_len(q) > 0 {
        word(&mut out, q.tlas_srvs.len() as u32);
        for &(tlas, table, dword) in &q.tlas_srvs {
            word(&mut out, u32::from(tlas));
            word(&mut out, u32::from(table));
            word(&mut out, dword);
        }
        word(&mut out, u32::from(q.found[0]) | u32::from(q.found[1]) << 16);
        word(&mut out, u32::from(q.lifted[0]) | u32::from(q.lifted[1]) << 16);
        let why = q.why.as_deref().unwrap_or("");
        word(&mut out, why.len() as u32);
        out.extend(why.as_bytes());
    }
    if !s.half_views.is_empty() || s.half_accesses != 0 || !s.slot_views.is_empty() {
        // Optional S8 tail (`"S8HV"`), omitted when empty so existing cached entries stay identical.
        word(&mut out, 0x5338_4856);
        word(&mut out, s.half_views.len() as u32);
        for &(slot, dword) in &s.half_views {
            word(&mut out, u32::from(slot));
            word(&mut out, dword);
        }
        word(&mut out, s.half_accesses);
        word(&mut out, s.slot_views.len() as u32);
        for &(slot, entry) in &s.slot_views {
            word(&mut out, u32::from(slot));
            word(&mut out, entry);
        }
    }
    out
}

fn decode(bytes: &[u8]) -> Option<HostShader> {
    struct Reader<'a>(&'a [u8]);
    impl<'a> Reader<'a> {
        fn take(&mut self, n: usize) -> Option<&'a [u8]> {
            let (head, rest) = self.0.split_at_checked(n)?;
            self.0 = rest;
            Some(head)
        }
        fn word(&mut self) -> Option<u32> {
            Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
        }
        // Reject impossible record counts before allocation or iteration.
        // Division avoids overflow even when a corrupt count is u32::MAX.
        fn count(&mut self, stride: usize) -> Option<usize> {
            let n = self.word()? as usize;
            (n <= self.0.len() / stride).then_some(n)
        }
        fn list(&mut self) -> Option<Vec<u8>> {
            let n = self.word()? as usize;
            Some(self.take(n)?.to_vec())
        }
    }
    let mut r = Reader(bytes);
    if r.take(4)? != MAGIC {
        return None;
    }
    let stage = *STAGES.get(r.word()? as usize)?;
    let dxil = r.list()?;
    let n = r.count(16)?;
    let mut user_data = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        user_data.push(UserData {
            index: r.word()?,
            slot: u8::try_from(r.word()?).ok()?,
            root: root_type(r.word()?),
            dword: r.word()?,
        });
    }
    let n = r.count(16)?;
    let mut samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        samplers.push([r.word()?, r.word()?, r.word()?, r.word()?]);
    }
    let n = r.count(40)?;
    let mut static_samplers = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        static_samplers.push(StaticSampler {
            filter: r.word()?,
            address: [r.word()?, r.word()?, r.word()?],
            mip_lod_bias: f32::from_bits(r.word()?),
            max_anisotropy: r.word()?,
            comparison: r.word()?,
            border: r.word()?,
            min_lod: f32::from_bits(r.word()?),
            max_lod: f32::from_bits(r.word()?),
        });
    }
    let root_cbvs = r.list()?;
    let root_srvs = r.list()?;
    let root_uavs = r.list()?;
    let n = r.count(20)?;
    let mut root_indexed_views = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        root_indexed_views.push(RootIndexedView {
            table_slot: u8::try_from(r.word()?).ok()?,
            constant_slot: u8::try_from(r.word()?).ok()?,
            constant_dword: r.word()?,
            byte_offset: r.word()?,
            shift: u8::try_from(r.word()?).ok().filter(|&s| s < 32)?,
        });
    }
    let n = r.count(4)?;
    let mut code_table = Vec::with_capacity(n.min(4096));
    for _ in 0..n {
        code_table.push(r.word()?);
    }
    let mut ray_queries = victory_shader::emit::RayQueries::default();
    let mut half_views = Vec::new();
    let mut half_accesses = 0u32;
    let mut slot_views = Vec::new();
    const S8_TAIL_MAGIC: u32 = 0x5338_4856;
    if !r.0.is_empty() {
        let peek = r.0.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
        if peek != Some(S8_TAIL_MAGIC) {
            let n = r.count(12)?;
            for _ in 0..n {
                ray_queries.tlas_srvs.push((
                    u8::try_from(r.word()?).ok()?,
                    u8::try_from(r.word()?).ok()?,
                    r.word()?,
                ));
            }
            let (found, lifted) = (r.word()?, r.word()?);
            ray_queries.found = [found as u16, (found >> 16) as u16];
            ray_queries.lifted = [lifted as u16, (lifted >> 16) as u16];
            let why = r.list()?;
            if !why.is_empty() {
                ray_queries.why = Some(String::from_utf8(why).ok()?);
            }
            if ray_queries == victory_shader::emit::RayQueries::default() {
                return None;
            }
        }
    }
    if !r.0.is_empty() {
        if r.word()? != S8_TAIL_MAGIC {
            return None;
        }
        let n = r.count(8)?;
        half_views.reserve(n.min(256));
        for _ in 0..n {
            half_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
        }
        half_accesses = r.word()?;
        let n = r.count(8)?;
        slot_views.reserve(n.min(256));
        for _ in 0..n {
            slot_views.push((u8::try_from(r.word()?).ok()?, r.word()?));
        }
    }
    r.0.is_empty().then_some(HostShader {
        stage,
        dxil,
        user_data,
        samplers,
        static_samplers,
        root_cbvs,
        root_srvs,
        root_uavs,
        root_indexed_views,
        code_table,
        ray_queries,
        half_views,
        half_accesses,
        slot_views,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shader() -> HostShader {
        HostShader {
            stage: HwStage::Ps,
            dxil: b"DXBC and the rest".to_vec(),
            user_data: vec![UserData {
                index: 8,
                slot: 1,
                root: RootType::Table,
                dword: 0,
            }],
            samplers: vec![[0x400, 0xc0_0000, 0x18f0_0000, 0]],
            static_samplers: vec![StaticSampler::from_words([
                0x400,
                0xc0_0000,
                0x18f0_0000,
                0,
            ])],
            root_cbvs: vec![2],
            root_srvs: vec![0, 3],
            root_uavs: vec![1],
            root_indexed_views: vec![RootIndexedView {
                table_slot: 1,
                constant_slot: 2,
                constant_dword: 3,
                byte_offset: 32,
                shift: 5,
            }],
            code_table: Vec::new(),
            ray_queries: Default::default(),
            half_views: Vec::new(),
            half_accesses: 0,
            slot_views: Vec::new(),
        }
    }

    #[test]
    fn a_program_with_ray_queries_comes_back_with_them_and_one_without_as_before() {
        let plain = shader();
        assert_eq!(encode(&plain).len(), encoded_len(&plain));
        let mut lifted = shader();
        lifted.ray_queries = victory_shader::emit::RayQueries {
            tlas_srvs: vec![(victory_shader::emit::SLOT_TLAS_BASE, 1, 16)],
            found: [3, 1],
            lifted: [2, 0],
            why: Some("bvh32: orphan inner/unpaired bvh32".to_owned()),
        };
        let bytes = encode(&lifted);
        assert_eq!(bytes.len(), encoded_len(&lifted));
        let back = decode(&bytes).expect("decoded");
        assert_eq!(back.ray_queries, lifted.ray_queries);
        assert_eq!(decode(&encode(&plain)).expect("decoded").ray_queries, Default::default());
        assert!(decode(&bytes[..bytes.len() - 1]).is_none(), "a cut record is no entry");
    }

    #[test]
    fn unset_and_empty_settings_do_not_reuse_a_cached_translation() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let runs = AtomicU64::new(0);
        let mut outputs = Vec::new();
        for setting in [Some(""), None, Some("skip-one"), None, Some("")] {
            let mut input = b"setting".to_vec();
            append_setting_value(&mut input, setting.map(std::ffi::OsStr::new));
            let build = blake3::hash(&input);
            let result = cached(&cache, build.as_bytes(), b"synthetic", |_| {
                runs.fetch_add(1, Ordering::Relaxed);
                let mut value = shader();
                value.dxil.push(match setting { None => 0, Some("") => 1, _ => 2 });
                Ok(value)
            }).unwrap();
            outputs.push(*result.dxil.last().unwrap());
        }
        assert_eq!(outputs, [1, 0, 2, 0, 1]);
        assert_eq!(runs.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn nv06_linked_pixel_mask_cache_identity() {
        let base = [7u8; 32];

        let linked = MeshLink::Pixel { masked: false };
        let linked_masked = MeshLink::Pixel { masked: true };
        let depth_only = MeshLink::Mesh(None);
        let paired_a = MeshLink::Mesh(Some(b"synthetic pixel A"));
        let paired_b = MeshLink::Mesh(Some(b"synthetic pixel B"));

        assert!(!variant_masked(None, false));
        assert!(variant_masked(None, true));
        assert!(!variant_masked(Some(&linked), false));
        assert!(variant_masked(Some(&linked_masked), false));
        assert!(!variant_masked(Some(&depth_only), false));

        let keys = [
            variant_key(base, None, false),
            variant_key(base, None, true),
            variant_key(base, Some(&linked), false),
            variant_key(base, Some(&linked_masked), false),
            variant_key(base, Some(&depth_only), false),
            variant_key(base, Some(&paired_a), false),
            variant_key(base, Some(&paired_b), false),
        ];

        let distinct: std::collections::HashSet<_> =
            keys.iter().collect();

        assert_eq!(distinct.len(), keys.len());
        assert_eq!(keys[0], base);

        // Existing linked-pixel cache keys remain unchanged.
        let mut hash = blake3::Hasher::new();
        hash.update(&base);
        hash.update(b"linked pixel");
        assert_eq!(keys[2], *hash.finalize().as_bytes());

        // The linked and masked modes compose into a distinct key.
        let mut hash = blake3::Hasher::new();
        hash.update(&keys[2]);
        hash.update(b"pixel-mask");
        assert_eq!(keys[3], *hash.finalize().as_bytes());

        assert_eq!(
            keys[3],
            variant_key(base, Some(&linked_masked), true)
        );
    }

    #[test]
    fn translations_come_back_from_the_cache() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7u8; 32];
        let container = b"a console container".as_slice();
        let runs = AtomicU64::new(0);
        let translate = |_: &[u8]| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        };
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1, "the second came from disk");

        // Another build translates again.
        assert_eq!(cached(&cache, &[8; 32], container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 2);

        // A damaged entry is a miss, translated and stored again.
        for e in walk(dir.path()) {
            std::fs::write(e, b"VSH1 broken").unwrap();
        }
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);
        assert_eq!(cached(&cache, &build, container, translate), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 3);

        // Failures are not stored.
        let fail = |_: &[u8]| Err::<HostShader, _>("unsupported".to_owned());
        assert!(cached(&cache, &build, b"other", fail).is_err());
    }

    #[test]
    fn concurrent_identical_misses_dedup_translation_and_allow_retry_after_failure() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [0x68u8; 32];
        let container = b"concurrent-dedup-shader".as_slice();
        let runs = AtomicU64::new(0);
        let hits = AtomicU64::new(0);
        let misses = AtomicU64::new(0);
        let start = std::sync::Barrier::new(4);

        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    let (cache, runs, hits, misses, start) =
                        (&cache, &runs, &hits, &misses, &start);
                    scope.spawn(move || {
                        start.wait();
                        cached_with_counts(cache, &build, container, hits, misses, |_| {
                            runs.fetch_add(1, Ordering::Relaxed);
                            std::thread::sleep(std::time::Duration::from_millis(30));
                            Ok(shader())
                        })
                    })
                })
                .collect();
            for worker in workers {
                assert_eq!(worker.join().unwrap(), Ok(shader()));
            }
        });
        assert_eq!(
            runs.load(Ordering::Relaxed),
            1,
            "concurrent misses must translate exactly once"
        );
        assert_eq!(misses.load(Ordering::Relaxed), 1);
        assert_eq!(hits.load(Ordering::Relaxed), 3);

        // Failed conversion must release the per-key flight lock so a retry succeeds.
        let retry_container = b"retry-after-failure-shader".as_slice();
        let retry_runs = AtomicU64::new(0);
        let retry_hits = AtomicU64::new(0);
        let retry_misses = AtomicU64::new(0);
        let first = cached_with_counts(
            &cache,
            &build,
            retry_container,
            &retry_hits,
            &retry_misses,
            |_| {
                retry_runs.fetch_add(1, Ordering::Relaxed);
                Err("transient translate error".to_owned())
            },
        );
        assert!(first.is_err());
        assert_eq!(retry_runs.load(Ordering::Relaxed), 1);
        assert_eq!(retry_misses.load(Ordering::Relaxed), 0);
        assert_eq!(retry_hits.load(Ordering::Relaxed), 0);

        let second = cached_with_counts(
            &cache,
            &build,
            retry_container,
            &retry_hits,
            &retry_misses,
            |_| {
                retry_runs.fetch_add(1, Ordering::Relaxed);
                Ok(shader())
            },
        );
        assert_eq!(second, Ok(shader()));
        assert_eq!(retry_runs.load(Ordering::Relaxed), 2);
        assert_eq!(retry_misses.load(Ordering::Relaxed), 1);
        assert_eq!(retry_hits.load(Ordering::Relaxed), 0);

        let third = cached_with_counts(
            &cache,
            &build,
            retry_container,
            &retry_hits,
            &retry_misses,
            |_| {
                retry_runs.fetch_add(1, Ordering::Relaxed);
                Ok(shader())
            },
        );
        assert_eq!(third, Ok(shader()));
        assert_eq!(retry_runs.load(Ordering::Relaxed), 2);
        assert_eq!(retry_misses.load(Ordering::Relaxed), 1);
        assert_eq!(retry_hits.load(Ordering::Relaxed), 1);
    }

    /// No more than the limit translate at once, and every one gets a turn.
    #[test]
    fn turns_hold_the_limit() {
        use std::sync::atomic::AtomicU32;
        let turns = &Turns::new(3);
        let (now, most) = (&AtomicU32::new(0), &AtomicU32::new(0));
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(move || {
                    for _ in 0..20 {
                        let _turn = turns.take();
                        most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                        std::thread::yield_now();
                        now.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            }
        });
        assert!((1..=3).contains(&most.load(Ordering::SeqCst)));
        assert_eq!(*turns.busy.lock().unwrap(), 0);
        assert_eq!(Turns::new(0).limit, 1);
    }

    #[test]
    fn unreplaceable_cache_entry_still_yields_the_translation() {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(dir.path()).unwrap();
        let build = [7; 32];
        let container = b"synthetic shader";
        assert_eq!(cached(&cache, &build, container, |_| Ok(shader())), Ok(shader()));
        let path = walk(dir.path()).pop().expect("published cache entry");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let runs = AtomicU64::new(0);
        assert_eq!(cached(&cache, &build, container, |_| {
            runs.fetch_add(1, Ordering::Relaxed);
            Ok(shader())
        }), Ok(shader()));
        assert_eq!(runs.load(Ordering::Relaxed), 1);
        assert!(path.is_dir());
        assert!(walk(dir.path()).is_empty());
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            if e.path().is_dir() {
                files.extend(walk(&e.path()));
            } else {
                files.push(e.path());
            }
        }
        files
    }

    #[test]
    fn encoded_size_matches_large_and_empty_records() {
        let mut large = shader();
        large.dxil = vec![0x5a; 1 << 20];
        large.user_data = (0..513).map(|_| shader().user_data.remove(0)).collect();
        large.samplers = vec![[1, 2, 3, 4]; 257];
        large.root_indexed_views = (0..513).map(|_| shader().root_indexed_views.remove(0)).collect();
        let encoded = encode(&large);
        assert_eq!(encoded.len(), encoded_len(&large));
        assert_eq!(decode(&encoded), Some(large));

        let mut empty = shader();
        empty.dxil.clear();
        empty.user_data.clear();
        empty.samplers.clear();
        empty.static_samplers.clear();
        empty.root_cbvs.clear();
        empty.root_srvs.clear();
        empty.root_uavs.clear();
        empty.root_indexed_views.clear();
        assert_eq!(encoded_len(&empty), 44);
        assert_eq!(decode(&encode(&empty)), Some(empty));
    }

    #[test]
    fn impossible_record_counts_and_all_truncated_prefixes_are_rejected() {
        let s = shader();
        let bytes = encode(&s);
        let user = 12 + s.dxil.len();
        let samplers = user + 4 + 16 * s.user_data.len();
        let static_samplers = samplers + 4 + 16 * s.samplers.len();
        let indexed = static_samplers + 4 + 40 * s.static_samplers.len()
            + 12 + s.root_cbvs.len() + s.root_srvs.len() + s.root_uavs.len();
        for offset in [user, samplers, static_samplers, indexed] {
            let mut corrupt = bytes.clone();
            corrupt[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert_eq!(decode(&corrupt), None, "count at {offset}");
        }
        for end in 0..bytes.len() {
            assert_eq!(decode(&bytes[..end]), None, "truncation at {end}");
        }
        assert_eq!(decode(&bytes), Some(s));
    }

    #[test]
    fn entries_round_trip_and_reject_damage() {
        let bytes = encode(&shader());
        assert_eq!(decode(&bytes), Some(shader()));
        assert_eq!(decode(&bytes[..bytes.len() - 1]), None);
        assert_eq!(decode(&[bytes.as_slice(), &[0]].concat()), None);
        assert_eq!(decode(b"VSH0"), None);
    }

    /// Toggling `VICTORY_BVH_NO_HIT` or `VICTORY_BVH_BUILDER` separates the
    /// shader cache key so no-hit translations never collide with full BVH
    /// traversal translations.
    #[test]
    fn bvh_no_hit_changes_the_shader_cache_key() {
        const CHILD: &str = "VICTORY_CACHE_BVH_NO_HIT_KEY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            println!("\nbvh-cache-key={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let key = |no_hit: Option<&str>, builder: Option<&str>| {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "bvh_no_hit_changes_the_shader_cache_key",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env_remove("VICTORY_BVH_NO_HIT")
            .env_remove("VICTORY_BVH_BUILDER");
            if let Some(v) = no_hit {
                cmd.env("VICTORY_BVH_NO_HIT", v);
            }
            if let Some(v) = builder {
                cmd.env("VICTORY_BVH_BUILDER", v);
            }
            let output = cmd.output().unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout)
                .unwrap()
                .lines()
                .find_map(|line| line.split_once("bvh-cache-key=").map(|(_, k)| k.to_owned()))
                .expect("child printed its cache key")
        };
        let default_key = key(None, None);
        let disabled = key(Some("0"), None);
        let builder_on = key(None, Some("1"));
        let builder_overrides_no_hit = key(Some("1"), Some("1"));
        let opt_in_on = key(Some("1"), None);
        let opt_in_builder_off = key(Some("1"), Some("0"));
        assert_eq!(default_key, disabled, "default is off and matches VICTORY_BVH_NO_HIT=0");
        assert_eq!(default_key, builder_on, "default shares key with VICTORY_BVH_BUILDER=1");
        assert_eq!(
            default_key, builder_overrides_no_hit,
            "VICTORY_BVH_BUILDER=1 disables VICTORY_BVH_NO_HIT=1"
        );
        assert_eq!(opt_in_on, opt_in_builder_off, "opt-in no-hit shares one key");
        assert_ne!(default_key, opt_in_on, "VICTORY_BVH_NO_HIT=1 must use a distinct key");
    }

    /// Every switch the translator reads (`victory_shader::emit::SWITCHES`,
    /// gathered from its sources at build time) is in the key by name
    /// ([`KEYED`]), in it another way, or changes no translation. A new one
    /// that is none of these fails here instead of being served translations
    /// made without it.
    #[test]
    fn every_switch_of_the_translator_is_in_the_key() {
        // `loop_limit`, `group_sync`, `early_depth`, `shader_opt`, `bvh_no_hit` (which reads
        // `VICTORY_BVH_BUILDER` too), and `host_settings` (`host_rdna`).
        const ELSEWHERE: &[&str] = &[
            "VICTORY_SHADER_LOOP_LIMIT",
            "VICTORY_GROUP_SYNC",
            "VICTORY_EARLY_DEPTH",
            "VICTORY_SHADER_OPT",
            "VICTORY_BVH_NO_HIT",
            "VICTORY_BVH_BUILDER",
            "VICTORY_RDNA_FLOAT",
            // #404: keyed only when on, beside VICTORY_BVH_NO_HIT.
            "VICTORY_PORT_CBV",
            "VICTORY_FAST_FLOAT",
            // Hardware ray tracing: keyed only when on, as VICTORY_PORT_CBV.
            "VICTORY_HW_RT",
            // Keyed only when 0 and hardware ray tracing is on (no loop lifted).
            "VICTORY_HW_RT_LIFT",
            // Wave W2 ped decoration-bake parity: keyed only when mesh parity bit is on.
            "VICTORY_W2_BAKE_PARITY",
            // Darner post-fork shader parity: keyed only when enabled (=1).
            "VICTORY_DARNER_SHADER_PARITY",
            // Larp shader translator upgrades: keyed only when enabled (=1).
            "VICTORY_LS_SHADERS",
            "VICTORY_LS_SHADERS_V120",
            "VICTORY_LS_SHADOW_PAIRS",
            // Keyed per-shader via `by_hash::rules_for(container)` (PR #2586: 10 tiled shadow shaders).
            "VICTORY_LS_TILED_SHADOW_PAIRS",
            "VICTORY_LS_UINT_BUFFER",
            "VICTORY_LS_STAGE",
            // Wave 1 shader opt-ins keyed via `host_settings()[4..7]`.
            "VICTORY_LICM_CBUF",
            "VICTORY_MOVREL_WATERFALL",
            "VICTORY_HOST_LEGACY_MUL_EXACT",
        ];
        // What it says or writes out beside a translation, the host it is told
        // of (`host_settings` holds what it learns of it), where its tools are,
        // and its tests'.
        const NOT_TRANSLATION: &[&str] = &[
            "VICTORY_WAVE_WHY",
            "VICTORY_HW_RT_WHY",
            "VICTORY_KNOWN_SHADERS",
            "VICTORY_FOLD_DUMP",
            "VICTORY_DESC_WHY",
            "VICTORY_EMIT_DUMP",
            "VICTORY_SHADER_CENSUS",
            "VICTORY_ADAPTER",
            "VICTORY_WARP",
            "VICTORY_D3D12_DEBUG",
            "VICTORY_DXIL",
            "VICTORY_PC_DXC",
            "VICTORY_CONSOLE_DXC",
            "VICTORY_DIFF_ONLY",
            "VICTORY_PROBE",
            "VICTORY_REF_VS",
            "VICTORY_REF_PS",
            "VICTORY_SHADER_SOURCE_HASH",
            "VICTORY_SHADER_SOURCES",
            "VICTORY_SHADER_SOURCE_FILES",
            "VICTORY_SHADER_SWITCHES",
            "VICTORY_REQUIRE_HW_GPU",
            "VICTORY_EXACT64_SHADERS",
            "VICTORY_HWRT_SHADER",
            "VICTORY_LOOSE_META_403",
        ];
        let read: Vec<&str> = victory_shader::emit::SWITCHES.split(',').filter(|s| !s.is_empty()).collect();
        assert!(read.contains(&"VICTORY_WAVE_WIDE"), "the translator's switches are listed: {read:?}");
        let unkeyed: Vec<&str> = read
            .iter()
            .copied()
            .filter(|s| !KEYED.contains(s) && !ELSEWHERE.contains(s) && !NOT_TRANSLATION.contains(s))
            .collect();
        assert!(unkeyed.is_empty(), "switches the translator reads that the shader cache's key leaves out: {unkeyed:?}");
        // And no name above is one the translator no longer reads.
        for name in KEYED.iter().chain(ELSEWHERE).chain(NOT_TRANSLATION) {
            assert!(read.contains(name), "{name} is not read by the translator any more");
        }
    }

    /// The key of a run with `vars` set (and the other names of `clear`
    /// unset), from a process of its own: the key is made once a process.
    fn key_with(test: &str, clear: &[&str], vars: &[(&str, &str)]) -> String {
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args([test, "--nocapture", "--test-threads=1"]).env(KEY_CHILD, "1");
        for name in clear {
            cmd.env_remove(name);
        }
        for (name, value) in vars {
            cmd.env(name, value);
        }
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .find_map(|line| line.split_once("cache-key-of-child=").map(|(_, k)| k.to_owned()))
            .expect("child printed its cache key")
    }

    const KEY_CHILD: &str = "VICTORY_CACHE_KEY_CHILD";

    /// `victory play` sets `VICTORY_BVH_MISS=1` in every run, and the menu's
    /// RAY TRACING sets `VICTORY_BVH_BUILDER=1` beside it, which turns the
    /// misses off in the translator. The two runs had one key: each was
    /// served the other's translations.
    #[test]
    fn the_builder_beside_bvh_miss_changes_the_shader_cache_key() {
        const ME: &str = "the_builder_beside_bvh_miss_changes_the_shader_cache_key";
        if std::env::var_os(KEY_CHILD).is_some() {
            println!("\ncache-key-of-child={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let clear = ["VICTORY_BVH_MISS", "VICTORY_BVH_BUILDER", "VICTORY_BVH_NO_HIT"];
        let miss = key_with(ME, &clear, &[("VICTORY_BVH_MISS", "1")]);
        let miss_and_builder = key_with(ME, &clear, &[("VICTORY_BVH_MISS", "1"), ("VICTORY_BVH_BUILDER", "1")]);
        let miss_builder_off = key_with(ME, &clear, &[("VICTORY_BVH_MISS", "1"), ("VICTORY_BVH_BUILDER", "0")]);
        let neither = key_with(ME, &clear, &[]);
        let builder_alone = key_with(ME, &clear, &[("VICTORY_BVH_BUILDER", "1")]);
        assert_ne!(miss, miss_and_builder, "rays that miss every node and rays that walk are two translations");
        assert_eq!(miss, miss_builder_off, "a builder that is off changes nothing");
        assert_ne!(miss, neither);
        assert_eq!(neither, builder_alone, "without the switch the builder changes no translation");
    }

    #[test]
    fn w3_switches_leave_default_key_unchanged_and_separate_when_enabled() {
        const ME: &str = "w3_switches_leave_default_key_unchanged_and_separate_when_enabled";
        if std::env::var_os(KEY_CHILD).is_some() {
            println!("\ncache-key-of-child={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let clear = [
            "VICTORY_W3_FINITE_MAX_MIN",
            "VICTORY_W3_MED3_FRACT",
            "VICTORY_W3_WIDE_LOADS",
            "VICTORY_W6_CULL_WIDE",
        ];
        let base = key_with(ME, &clear, &[]);
        let explicit_zeros = key_with(
            ME,
            &clear,
            &[
                ("VICTORY_W3_FINITE_MAX_MIN", "0"),
                ("VICTORY_W3_MED3_FRACT", "0"),
                ("VICTORY_W3_WIDE_LOADS", "0"),
                ("VICTORY_W6_CULL_WIDE", "0"),
            ],
        );
        assert_eq!(base, explicit_zeros, "unset and =0 must share the exact baseline cache key");
        let k_mm = key_with(ME, &clear, &[("VICTORY_W3_FINITE_MAX_MIN", "1")]);
        let k_mf = key_with(ME, &clear, &[("VICTORY_W3_MED3_FRACT", "1")]);
        let k_wl = key_with(ME, &clear, &[("VICTORY_W3_WIDE_LOADS", "1")]);
        let k_cw = key_with(ME, &clear, &[("VICTORY_W6_CULL_WIDE", "1")]);
        assert_ne!(base, k_mm);
        assert_ne!(base, k_mf);
        assert_ne!(base, k_wl);
        assert_ne!(base, k_cw);
        assert_ne!(k_mm, k_mf);
        assert_ne!(k_mm, k_wl);
        assert_ne!(k_mf, k_wl);
        assert_ne!(k_wl, k_cw);
    }

    #[test]
    fn memory_cache_lru_evicts_least_recently_used_entry_and_defaults_off() {
        assert_eq!(super::mem_cache_cap(), 0);
        let mut map = HashMap::new();
        let p1 = PathBuf::from("s1");
        let p2 = PathBuf::from("s2");
        let p3 = PathBuf::from("s3");
        let s = shader();
        super::insert_lru(&mut map, 2, p1.clone(), 10, s.clone());
        super::insert_lru(&mut map, 2, p2.clone(), 10, s.clone());
        map.get(&p1).unwrap().last_used.store(
            super::MEMORY_CLOCK.fetch_add(1, Ordering::Relaxed),
            Ordering::Relaxed,
        );
        super::insert_lru(&mut map, 2, p3.clone(), 10, s);
        assert!(map.contains_key(&p1));
        assert!(!map.contains_key(&p2));
        assert!(map.contains_key(&p3));
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Keyed {
        Revisions { profile: String },
        Sources { why: &'static str },
    }

    fn keyed_by(
        m: &victory_shader::emit::key::Manifest,
        sources: &str,
        cache_source: &str,
        signature: &str,
        revisions: &str,
        stale: bool,
    ) -> Keyed {
        if m.sources != sources {
            return Keyed::Sources { why: "the manifest is for other sources" };
        }
        if m.cache_source != cache_source {
            return Keyed::Sources { why: "the manifest is for another shader_cache.rs" };
        }
        let Some(profile) = m.profiles.iter().find(|p| p.signature == signature) else {
            return Keyed::Sources { why: "this host's translation settings are none of the manifest's profiles" };
        };
        if profile.revisions != revisions {
            return Keyed::Sources { why: "the manifest's revisions for these settings are not this build's" };
        }
        if stale {
            return Keyed::Sources { why: "a kept translation differed from this translator's" };
        }
        Keyed::Revisions { profile: profile.name.clone() }
    }

    const SPOT_CHECKS: u64 = 16;

    fn spot_check_due(hit: u64) -> bool {
        hit >= 10 && (hit - 10) % 1000 == 0 && (hit - 10) / 1000 < SPOT_CHECKS
    }

    #[test]
    fn keyed_by_revisions_only_where_the_manifest_verified_these_sources_and_settings() {
        use victory_shader::emit::key::{Manifest, Profile};
        let m = Manifest {
            sources: "src".into(),
            cache_source: "cache".into(),
            corpus: "corpus 1".into(),
            profiles: vec![Profile {
                name: "nvidia-wave32".into(),
                signature: "sig".into(),
                revisions: "rev".into(),
                outputs: "out".into(),
            }],
        };
        assert_eq!(
            keyed_by(&m, "src", "cache", "sig", "rev", false),
            Keyed::Revisions { profile: "nvidia-wave32".into() }
        );
        for (sources, cache, sig, rev, stale) in [
            ("other", "cache", "sig", "rev", false),
            ("src", "other", "sig", "rev", false),
            ("src", "cache", "other", "rev", false),
            ("src", "cache", "sig", "other", false),
            ("src", "cache", "sig", "rev", true),
        ] {
            assert!(
                matches!(keyed_by(&m, sources, cache, sig, rev, stale), Keyed::Sources { .. }),
                "{sources} {cache} {sig} {rev} {stale}"
            );
        }
        assert!(matches!(keyed_by(&Manifest::default(), "", "", "sig", "rev", false), Keyed::Sources { .. }));
    }

    #[test]
    fn spot_checks_are_the_10th_hit_then_every_1000th_up_to_16() {
        let due: Vec<u64> = (1..40_000).filter(|&n| spot_check_due(n)).collect();
        assert_eq!(due.len() as u64, SPOT_CHECKS);
        assert_eq!(due[..3], [10, 1010, 2010]);
        assert_eq!(*due.last().unwrap(), 15_010);
    }

    #[test]
    fn ls_shaders_leaves_default_key_unchanged_and_separates_when_enabled() {
        const ME: &str = "ls_shaders_leaves_default_key_unchanged_and_separates_when_enabled";
        if std::env::var_os(KEY_CHILD).is_some() {
            println!("\ncache-key-of-child={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let clear = ["VICTORY_LS_SHADERS"];
        let base = key_with(ME, &clear, &[]);
        let explicit_zero = key_with(ME, &clear, &[("VICTORY_LS_SHADERS", "0")]);
        let enabled = key_with(ME, &clear, &[("VICTORY_LS_SHADERS", "1")]);
        assert_eq!(base, explicit_zero, "unset and VICTORY_LS_SHADERS=0 must share the exact baseline key");
        assert_ne!(base, enabled, "VICTORY_LS_SHADERS=1 must use a distinct cache key");
    }

    #[test]
    fn ls_v120_flags_leave_default_key_unchanged_and_separate_when_enabled() {
        const ME: &str = "ls_v120_flags_leave_default_key_unchanged_and_separate_when_enabled";
        if std::env::var_os(KEY_CHILD).is_some() {
            println!("\ncache-key-of-child={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let clear = [
            "VICTORY_LS_SHADERS",
            "VICTORY_LS_SHADERS_V120",
            "VICTORY_LS_SHADOW_PAIRS",
            "VICTORY_LS_UINT_BUFFER",
            "VICTORY_LS_STAGE",
        ];
        let base = key_with(ME, &clear, &[]);
        let explicit_zero = key_with(
            ME,
            &clear,
            &[
                ("VICTORY_LS_SHADERS_V120", "0"),
                ("VICTORY_LS_SHADOW_PAIRS", "0"),
                ("VICTORY_LS_UINT_BUFFER", "0"),
            ],
        );
        assert_eq!(base, explicit_zero, "unset and explicit 0 for v120 flags must keep baseline key");

        let shadow_only = key_with(ME, &clear, &[("VICTORY_LS_SHADOW_PAIRS", "1")]);
        let uint_only = key_with(ME, &clear, &[("VICTORY_LS_UINT_BUFFER", "1")]);
        let v120_all = key_with(ME, &clear, &[("VICTORY_LS_SHADERS_V120", "1")]);
        let v120_no_shadow = key_with(
            ME,
            &clear,
            &[("VICTORY_LS_SHADERS_V120", "1"), ("VICTORY_LS_SHADOW_PAIRS", "0")],
        );
        assert_ne!(base, shadow_only);
        assert_ne!(base, uint_only);
        assert_ne!(base, v120_all);
        assert_ne!(shadow_only, uint_only);
        assert_ne!(v120_all, v120_no_shadow, "explicit VICTORY_LS_SHADOW_PAIRS=0 must override v120");
    }

    #[test]
    fn ls_shader_replace_leaves_default_key_unchanged_and_separates_replaced_hashes() {
        const ME: &str = "ls_shader_replace_leaves_default_key_unchanged_and_separates_replaced_hashes";
        if std::env::var_os(KEY_CHILD).is_some() {
            println!("\ncache-key-of-child={}", blake3::Hash::from_bytes(build()));
            return;
        }
        let clear = ["VICTORY_LS_SHADER_REPLACE"];
        let base = key_with(ME, &clear, &[]);
        let explicit_zero = key_with(ME, &clear, &[("VICTORY_LS_SHADER_REPLACE", "0")]);
        let enabled_global = key_with(ME, &clear, &[("VICTORY_LS_SHADER_REPLACE", "1")]);
        // Global `build()` key stays identical for all 264k non-replaced shaders.
        assert_eq!(base, explicit_zero);
        assert_eq!(base, enabled_global);

        // Per-program key separation: OFF / unmatched hash -> unchanged;
        // ON + matched hash (e.g. TV_GenerateTiles) -> separated!
        let k = [0x42u8; 32];
        assert_eq!(
            mix_shader_replace_key(
                k,
                crate::shader_replace::cache_key_fingerprint_with(
                    false,
                    "1aa247ed3653b616",
                    crate::shader_replace::ABI_NULL_SLOT,
                    victory_shader::emit::ViewRemapMode::Off,
                    false,
                    0,
                )
            ),
            k
        );
        assert_eq!(
            mix_shader_replace_key(
                k,
                crate::shader_replace::cache_key_fingerprint_with(
                    true,
                    "0000000000000000",
                    crate::shader_replace::ABI_NULL_SLOT,
                    victory_shader::emit::ViewRemapMode::Off,
                    false,
                    0,
                )
            ),
            k
        );
        let replaced_key = mix_shader_replace_key(
            k,
            crate::shader_replace::cache_key_fingerprint_with(
                true,
                "1aa247ed3653b616",
                crate::shader_replace::ABI_NULL_SLOT,
                victory_shader::emit::ViewRemapMode::Off,
                false,
                0,
            ),
        );
        assert_ne!(replaced_key, k, "matched S11-B hash must separate shader cache key");
    }
}
