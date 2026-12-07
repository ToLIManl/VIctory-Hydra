//! Rules for single programs, keyed by hash: what the general forms cannot give a program, and
//! what in its console code justifies the exception. The title is never updated, so a program's
//! code never changes and a rule here is for good. A rule belongs here when only that program
//! needs it; what many programs need is a rule of the translation itself.
//!
//! Three kinds of rule, each with the key available where it is consulted:
//!
//! - Replaced code ([`CODE`]): a stretch of the program's GFX10 code is swapped for other
//!   GFX10 code before the program is decoded (a program may have several such stretches),
//!   on a host of 32-lane waves or on every host as the rule says ([`replace_code`],
//!   consulted from [`crate::native::NativeProgram::code_for_ir`], which every translation
//!   path builds its IR from). What follows – IR, structurisation, lowering – then treats the
//!   program like any other. The key is the length and FNV-1a of the code, the only bytes
//!   that path holds.
//! - Lowering rules ([`Rules`], [`TABLE`]): what the lowering does differently for the
//!   program ([`rules`], entered in `emit` for every form tried). The key is the first 8
//!   bytes of the BLAKE3 hash of the container's `DXIL` part (the console code and its stage
//!   data): the 16 hex digits whose first 8 the `translate` tool prints as `~code` beside a
//!   container's `#hash`.
//!
//! - Rules by the program's own hash ([`Rule`], [`WHOLE`], [`IDLE_LDS_READS`], and the
//!   lowering lists [`ALIKE`], [`HALF_WAVE_LDS`], [`BATCHED_LANE_READS`], [`COUNTED_VIEWS`],
//!   [`CHOSEN_SAMPLERS`], [`OWN_BARRIERS`], [`ORDERED_VIEWS`], [`EXCHANGED_ADDS`],
//!   [`STRIPPED_GONE`]): a
//!   form chosen for the program in `emit`, or a lowering detail ([`rule`], [`idle_lds_reads`],
//!   [`lowering`], [`stripped_gone`]: the lists' analyses are general, the lists say for which
//!   programs they are on). The key is the hash a program is known by ([`hash`]): the first 16
//!   hex digits of the BLAKE3 of its container, which the saved shaders, the logs and the crash
//!   reports name it with.
//!
//! Quality-safe subset: the 10 POPS patches in `code.rs` remain omitted because `victory-shader`
//! handles `pops_collision`/`POPS_EXITING` universally via `ordered_section`, while
//! [`ORDERED_VIEWS`] guarantees every UAV handle of `PS_PedTexturedCutOutTint_Zero` is declared
//! rasterizer-ordered (bit 13 / `flags::ROVS`); AMD-only rules (`heap_first_lane`,
//! `heap_nonuniform`, `no_live_quads`) are omitted.
//!
//! Containers that differ only around the code share either of the first two keys, so such a
//! rule holds for each of them; a rule of the third kind is for the one container.

use crate::dxbc::{Container, FourCC};
use crate::ir::Reg;

/// A stretch of one program's code replaced by other code.
pub(crate) struct Code {
    /// The key: the length in bytes and the FNV-1a (64-bit) of the program's GFX10 code as
    /// stored, which is what is replaced. (Containers that differ only around the code share a
    /// rule.)
    pub len: usize,
    pub fnv: u64,
    /// The bytes replaced, `from..to`: `words`, then `s_nop` up to `to`.
    pub from: usize,
    pub to: usize,
    pub words: &'static [u32],
    /// Whether the rule holds on every host, or only on one of 32-lane waves (code that has
    /// no form there; a host with the console's waves runs the title's code as it is).
    pub every_host: bool,
}

/// The table (12 quality-safe patches; 10 redundant POPS entries excluded).
pub(crate) const CODE: &[Code] = include!("by_hash/code.rs");

/// The replacement of CS_DefragHeap_ComputeRelocations' scan (0xcc..0x5dc), for the two builds
/// of the program in [`CODE`]: see the comment of the first.
const DEFRAG_SCAN: &[u32] = include!("by_hash/defrag_scan.rs");

const S_NOP: u32 = 0xBF80_0000;

/// Whether `code` has any [`CODE`] rule on this host.
pub(crate) fn has_code_rules(code: &[u8]) -> bool {
    if !super::ls_shaders() {
        return false;
    }
    code_rules(code).next().is_some()
}

/// The rules of [`CODE`] for a program's GFX10 code as stored, on this host, in the table's
/// order: a program may have several, each a stretch of its own.
fn code_rules(code: &[u8]) -> impl Iterator<Item = &'static Code> {
    let (len, fnv) = (code.len(), code_key(code));
    let wave32 = super::lower::host_max_wave() == 32;
    let defrag_off = std::env::var_os("VICTORY_DEFRAG").is_some_and(|v| v == "0");
    CODE.iter()
        .filter(move |r| r.every_host || wave32)
        .filter(move |r| !(defrag_off && std::ptr::eq(r.words.as_ptr(), DEFRAG_SCAN.as_ptr())))
        .filter(move |r| r.len == len && r.fnv == fnv)
}

/// `code` (a program's GFX10 code as stored) with what [`CODE`] replaces in that program on
/// this host. No-op unless `VICTORY_LS_SHADERS=1`.
pub(crate) fn replace_code(code: &mut [u8]) {
    if !super::ls_shaders() {
        return;
    }
    apply_code_rules(code);
}

fn apply_code_rules(code: &mut [u8]) {
    let rules: Vec<&Code> = code_rules(code).collect();
    for rule in rules {
        if rule.to > code.len() || rule.from > rule.to {
            continue;
        }
        let words = rule.words.iter().copied().chain(std::iter::repeat(S_NOP));
        for (at, word) in (rule.from..rule.to).step_by(4).zip(words) {
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
}

/// The FNV-1a (64-bit) of a program's code as stored: with the code's length, the key of a
/// [`Code`] rule.
pub fn code_key(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// What is overridden for one program. The default overrides nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Rules {
    /// `ds_swizzle_b32` gives 0 for a source lane outside EXEC, as the ISA has it (the
    /// instruction reads `thread_valid[j] ? data[j] : 0`), where every lane of the wave walks
    /// the code and EXEC is each lane's guard. Without the rule a swizzle reads whatever the
    /// source lane's register holds.
    pub swizzle_exec: bool,
    /// Registers whose values coming into a join over one of its edges the console never
    /// reads ([`Unread`]): the lowering takes those edges for dead, so a value without a host
    /// form there stops nothing. The entry's comment says why no lane that comes that way
    /// reads them.
    pub unread: &'static [Unread],
}

/// Registers no lane carries to a read over one edge into a join: the join's and the
/// predecessor's block, each by the offset of its first instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unread {
    pub join: usize,
    pub from: usize,
    pub regs: &'static [Reg],
}

/// (code hash, the saved container and the program's name, what is overridden).
const TABLE: &[(u64, &str, Rules)] = include!("by_hash/rules.rs");

/// The key of the program in `c`: see the module notes. None without a `DXIL` part.
fn key(c: &Container) -> Option<u64> {
    let code = c.part(FourCC::DXIL)?.data;
    let hash = blake3::hash(code);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.as_bytes()[..8]);
    Some(u64::from_be_bytes(first))
}

/// The rules of the program in `c` (default when `VICTORY_LS_SHADERS` is off).
pub(super) fn rules(c: &Container) -> Rules {
    if !super::ls_shaders() {
        return Rules::default();
    }
    rules_raw(c)
}

fn rules_raw(c: &Container) -> Rules {
    let Some(key) = key(c) else {
        return Rules::default();
    };
    let Some(row) = TABLE.iter().find(|row| row.0 == key) else {
        return Rules::default();
    };
    row.2
}

thread_local! {
    /// The rules of the program being emitted on this thread ([`enter`]).
    static CURRENT: std::cell::Cell<Rules> =
        const { std::cell::Cell::new(Rules { swizzle_exec: false, unread: &[] }) };
}

/// Restores the rules that held before [`enter`] when dropped.
pub(super) struct Entered(Rules);

impl Drop for Entered {
    fn drop(&mut self) {
        CURRENT.set(self.0);
    }
}

/// Makes `rules` the current ones on this thread until the result is dropped: the lowering
/// reads them ([`current`]) for every form of the program it tries.
pub(super) fn enter(rules: Rules) -> Entered {
    Entered(CURRENT.replace(rules))
}

/// The rules of the program being emitted on this thread; none outside [`enter`].
pub(super) fn current() -> Rules {
    CURRENT.get()
}

thread_local! {
    /// The hash of the program being emitted on this thread ([`enter_hash`]).
    static HASH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Restores the hash that held before [`enter_hash`] when dropped.
pub(super) struct EnteredHash(u64);

impl Drop for EnteredHash {
    fn drop(&mut self) {
        HASH.set(self.0);
    }
}

/// Makes `hash` ([`hash`]) the current program's on this thread until the result is dropped.
pub(super) fn enter_hash(hash: u64) -> EnteredHash {
    EnteredHash(HASH.replace(hash))
}

/// The hash of the program being emitted on this thread; 0 outside [`enter_hash`].
#[allow(dead_code)]
pub(super) fn current_hash() -> u64 {
    HASH.get()
}

/// What is done differently for a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: the program as it is, with the per-lane branches around its cross-lane
    /// code taken by the whole console wave (`widen` in the parent module) and the two host
    /// waves exchanging through group memory – before the forms that leave skips out and
    /// before any approximate form.
    WaveWide,
    /// A console wave64 compute program on a host of 32-lane waves: before any other form
    /// for such a host, the program as the console runs it with every thread carrying two
    /// console lanes (`paired` in the parent module).
    LanePairs,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: before any approximate form, the program as the console runs it.
    ConsoleBranches,
    /// A console wave64 compute program whose thread group is one console wave, on a host of
    /// 32-lane waves: as `WaveWide`, and its first-lane reads of values made of scalars alone
    /// given as what each thread's scalars make (`lower::with_made`, `made`), with no exchange.
    WaveWideMade,
    /// A console wave64 compute program on a host of 32-lane waves whose only wave-wide values
    /// are the allocation idiom's (`lower::wave_local` proves it, or the rule does nothing):
    /// before any other form, each host wave as a wave of its own (`lower::with_local_waves`).
    LocalWaves,
}

const WHOLE: &[(u64, Rule)] = include!("by_hash/whole.rs");

/// Programs whose LDS reads stay inside the group's memory in the lanes outside EXEC
/// (`lower::with_idle_lds_reads`).
const IDLE_LDS_READS: &[u64] = include!("by_hash/idle_lds_reads.rs");

/// Whether the program in `c` is one of [`IDLE_LDS_READS`] (false when `VICTORY_LS_SHADERS` is off).
pub(super) fn idle_lds_reads(c: &Container) -> bool {
    super::ls_shaders() && idle_lds_reads_of(hash(c))
}

fn idle_lds_reads_of(h: u64) -> bool {
    IDLE_LDS_READS.contains(&h)
}

/// Programs that are one console wave per group and keep wave-uniform data in VGPRs: the
/// lowering asks [`super::alike`] what every lane of the console wave holds alike and which
/// blocks the wave reaches together, instead of the plainer `lower::lane_uniform` and
/// `lower::all_lane_blocks`.
const ALIKE: &[u64] = include!("by_hash/alike.rs");

/// Programs whose LDS is read and written in one lane-branch region that only lanes of one
/// half of the console wave enter (`lower::lds_meetings` with the lane's number).
const HALF_WAVE_LDS: &[u64] = include!("by_hash/half_wave_lds.rs");

/// Programs whose lane reads (`v_readlane_b32` at a lane of the other host wave, in a block
/// every lane runs) that stand together in one block share their two group barriers, one LDS
/// dword each (`Lower::lane_reads`).
const BATCHED_LANE_READS: &[u64] = include!("by_hash/batched_lane_reads.rs");

/// Programs that load a 4-dword buffer view from their table only to read its record count
/// (dword 2) as a number, and use the view for nothing else (`Lower::descriptor_data`).
const COUNTED_VIEWS: &[u64] = include!("by_hash/counted_views.rs");

/// Programs whose immediate sampler is one of two constants by the branch the wave took
/// (`Lower::chosen_samplers`): each constant gets a static sampler of its own, the sample is
/// made with each at the same place and coordinates, and each channel is taken from the sample
/// of the edge the wave came into the join by.
const CHOSEN_SAMPLERS: &[u64] = include!("by_hash/chosen_samplers.rs");

/// Programs of several console waves per group, on a host of 32-lane waves, whose LDS needs no
/// barrier beyond the console's own when each host wave runs as a wave of its own (local waves,
/// `lower::with_local_waves`).
const OWN_BARRIERS: &[(u64, u32)] = include!("by_hash/own_barriers.rs");

/// Pixel programs whose unordered-access views are rasterizer ordered (primitive-ordered pixel
/// shading: `Shader::ordered_views`).
const ORDERED_VIEWS: &[u64] = include!("by_hash/ordered_views.rs");

/// Compute programs whose LDS atomic adds (`ds_add_u32`, `ds_add_rtn_u32`) are emitted as a
/// compare-exchange loop on the dword (`lower::Lower::lds_exchanged_add`) instead of an
/// `atomicrmw add`: the same value stored, the same old value returned, for a host driver that
/// refuses the pipeline of the program with the atomic add (NVIDIA 0x8007000E).
const EXCHANGED_ADDS: &[u64] = include!("by_hash/exchanged_adds.rs");

/// The lowering details switched on for one program. The default switches nothing on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Lowering {
    /// [`ALIKE`].
    pub alike: bool,
    /// [`HALF_WAVE_LDS`].
    pub halves: bool,
    /// [`BATCHED_LANE_READS`].
    pub batch: bool,
    /// [`COUNTED_VIEWS`].
    pub counted: bool,
    /// [`CHOSEN_SAMPLERS`].
    pub chosen_samplers: bool,
    /// [`OWN_BARRIERS`]: the dwords of LDS the program's own arrays take.
    pub own_barriers: Option<u32>,
    /// [`ORDERED_VIEWS`].
    pub ordered_views: bool,
    /// [`EXCHANGED_ADDS`].
    pub exchanged_adds: bool,
    /// Table view containing a scalar unsigned UAV: user-data index and table dword
    /// (`VICTORY_LS_UINT_BUFFER=1` or `VICTORY_LS_SHADERS_V120=1`).
    pub uint_buffer: Option<(u8, u32)>,
}

/// `CS_ShadowRenderTiledMiscCB` (issue #391 / B4 staircase local-light shadow tiles):
/// controlled by `VICTORY_LS_SHADOW_PAIRS=1` (also ON under `VICTORY_LS_SHADERS_V120=1`
/// unless explicitly disabled with `VICTORY_LS_SHADOW_PAIRS=0`).
pub(super) const SHADOW_PAIRS_HASH: u64 = 0x804b_342c_b4b9_d1e9;

/// Remaining 10 tiled shadow shaders moved from `STRIPPED_GONE` to `Rule::LanePairs`
/// (upstream larp PR #2586, controlled by `VICTORY_LS_TILED_SHADOW_PAIRS`, default `1`;
/// keyed per-shader via `rules_for` so `=0` only changes those 10 shaders' cache keys).
pub(super) const TILED_SHADOW_PAIRS_HASHES: [u64; 10] = [
    0xb4b0_4272_3270_7598, // CS_ShadowRenderTiledMiscHairPPPC
    0xabd7_a221_0689_8c66, // CS_ShadowRenderTiledMiscHairAlphaPPPC
    0xd7db_5773_1ada_919b, // CS_ShadowRenderTiledCascadesAlphaPPPC
    0x65de_113e_23fa_4fdd, // CS_ShadowRenderTiledMisc
    0x466e_c41d_3f9d_24c0, // CS_ShadowRenderTiledMiscPPPC
    0x56f3_bf2d_9388_e5a7, // CS_ShadowRenderTiledMiscCBPPPC
    0x31d7_0320_7b51_549a, // CS_ShadowRenderTiledMiscAlpha
    0x240c_b516_c1af_0bc3, // CS_ShadowRenderTiledMiscHair
    0x1d44_a723_bdeb_bf27, // CS_ShadowRenderTiledMiscHairAlpha
    0xab54_55fc_6abb_804f, // CS_ShadowRenderTiledCascadesAlpha
];

/// `TV_GenerateTiles` (water dark 8x4 tile blocks on native Windows D3D12):
/// enabled under `VICTORY_LS_SHADERS=1` or `VICTORY_LS_SHADERS_V120=1`.
pub(super) const WATER_TILES_HASH: u64 = 0x1aa2_47ed_3653_b616;

/// Shadow and raster tile-flag classifier shaders accessing packed tile flags
/// through R32_UINT (`VICTORY_LS_UINT_BUFFER=1` or `VICTORY_LS_SHADERS_V120=1`).
fn uint_buffer_of(h: u64) -> Option<(u8, u32)> {
    matches!(h, 0x9991e29feaa26e3e | 0x67353810417f6c19 | 0x4e9b58cc637d9272)
        .then_some((4, 480))
}

/// The lowering details of the program in `c` (default when `VICTORY_LS_SHADERS`
/// and `VICTORY_LS_UINT_BUFFER` are both off).
pub(super) fn lowering(c: &Container) -> Lowering {
    let h = hash(c);
    let mut l = if super::ls_shaders() {
        lowering_of(h)
    } else {
        Lowering::default()
    };
    l.uint_buffer = if super::ls_uint_buffer() {
        uint_buffer_of(h)
    } else {
        None
    };
    l
}

fn lowering_of(h: u64) -> Lowering {
    Lowering {
        alike: ALIKE.contains(&h),
        halves: HALF_WAVE_LDS.contains(&h),
        batch: BATCHED_LANE_READS.contains(&h),
        counted: COUNTED_VIEWS.contains(&h),
        chosen_samplers: CHOSEN_SAMPLERS.contains(&h),
        own_barriers: OWN_BARRIERS.iter().find(|e| e.0 == h).map(|e| e.1),
        ordered_views: ORDERED_VIEWS.contains(&h),
        exchanged_adds: EXCHANGED_ADDS.contains(&h),
        uint_buffer: uint_buffer_of(h),
    }
}

thread_local! {
    /// The lowering details of the program being emitted on this thread ([`enter_lowering`]).
    static LOWERING: std::cell::Cell<Lowering> =
        const { std::cell::Cell::new(Lowering {
            alike: false,
            halves: false,
            batch: false,
            counted: false,
            chosen_samplers: false,
            own_barriers: None,
            ordered_views: false,
            exchanged_adds: false,
            uint_buffer: None,
        }) };
}

/// Restores the details that held before [`enter_lowering`] when dropped.
pub(super) struct EnteredLowering(Lowering);

impl Drop for EnteredLowering {
    fn drop(&mut self) {
        LOWERING.set(self.0);
    }
}

/// Makes `l` the current details on this thread until the result is dropped: the lowering
/// reads them ([`current_lowering`]) for every form of the program it tries.
pub(super) fn enter_lowering(l: Lowering) -> EnteredLowering {
    EnteredLowering(LOWERING.replace(l))
}

/// The lowering details of the program being emitted on this thread; none outside
/// [`enter_lowering`].
pub(super) fn current_lowering() -> Lowering {
    LOWERING.get()
}

/// Programs whose stripped forms (`ir::without_early_outs`, `ir::without_skips`) are tracked
/// for empty-wave protection (`stripped_gone`).
pub(super) const STRIPPED_GONE: &[u64] = include!("by_hash/stripped_gone.rs");

/// Whether the program in `c` is one of [`STRIPPED_GONE`] (false when `VICTORY_LS_SHADERS` is off).
#[allow(dead_code)]
pub(super) fn stripped_gone(c: &Container) -> bool {
    super::ls_shaders() && stripped_gone_of(hash(c))
}

fn stripped_gone_of(h: u64) -> bool {
    STRIPPED_GONE.contains(&h)
        || (!super::ls_tiled_shadow_pairs() && TILED_SHADOW_PAIRS_HASHES.contains(&h))
}

/// The hash `c` is known by, as a number (its 16 hex digits).
pub(super) fn hash(c: &Container) -> u64 {
    let h = blake3::hash(c.raw);
    u64::from_be_bytes(h.as_bytes()[..8].try_into().expect("8 bytes"))
}

/// The rule for the program in `c`, if it has one (respecting `VICTORY_LS_SHADERS`,
/// `VICTORY_LS_SHADOW_PAIRS`, `VICTORY_LS_TILED_SHADOW_PAIRS`, and `VICTORY_LS_SHADERS_V120`).
pub(super) fn rule(c: &Container) -> Option<Rule> {
    active_rule_of(hash(c))
}

fn active_rule_of(h: u64) -> Option<Rule> {
    if h == SHADOW_PAIRS_HASH {
        return super::ls_shadow_pairs().then_some(Rule::LanePairs);
    }
    if h == WATER_TILES_HASH {
        return (super::ls_shaders() || super::ls_shaders_v120()).then_some(Rule::LocalWaves);
    }
    if !super::ls_shaders() {
        return None;
    }
    if TILED_SHADOW_PAIRS_HASHES.contains(&h) {
        return super::ls_tiled_shadow_pairs().then_some(Rule::LanePairs);
    }
    rule_of(h)
}

fn rule_of(h: u64) -> Option<Rule> {
    WHOLE.iter().find(|e| e.0 == h).map(|e| e.1)
}

/// [`rules_for`] of a program no table names.
pub const NO_RULES: [u8; 32] = [0; 32];

/// The rules by hash that apply to the program in `container`, as one digest of their values
/// (not of their source text, so that a comment or the order of a table's entries changes
/// nothing): what each lookup above gives for it, the same lookups [`super::translate`]
/// consults, each in a canonical encoding behind a tag of its own; [`NO_RULES`] when none
/// applies. The shader cache keys each translation on it (`victory-gpu` `shader_cache` when
/// any `VICTORY_LS_*` shader rule flag is active), and the tables' data files
/// (`by_hash/*.rs`) are not among the translator's sources ([`crate::SOURCES`]): an entry
/// edited, added or removed changes the key of the programs it applies to and of no other.
pub fn rules_for(container: &[u8]) -> [u8; 32] {
    let Ok(c) = Container::parse(container) else {
        return NO_RULES;
    };
    let h = hash(&c);
    let ls = super::ls_shaders();
    let mut f = Feed(blake3::Hasher::new());
    let mut any = false;
    if ls {
        // [`CODE`], by the code of the program `translate` builds from, on this host
        let program = c
            .part(FourCC::DXIL)
            .or(c.part(FourCC::ACCC))
            .and_then(|dxil| crate::native_programs(dxil.data).ok())
            .and_then(|ps| {
                ps.into_iter().find(|p| {
                    matches!(
                        p.stage,
                        crate::HwStage::Vs
                            | crate::HwStage::Ps
                            | crate::HwStage::Cs
                            | crate::HwStage::Ms
                    )
                })
            });
        for rule in program.iter().flat_map(|p| code_rules(&p.code)) {
            let Code { len, fnv, from, to, words, every_host } = rule;
            f.u64(1);
            f.usize(*len);
            f.u64(*fnv);
            f.usize(*from);
            f.usize(*to);
            f.list(words, |f, &w| f.u32(w));
            f.bool(*every_host);
            any = true;
        }
        // [`TABLE`], by the code's key
        let r = rules_raw(&c);
        if r != Rules::default() {
            let Rules { swizzle_exec, unread } = r;
            f.u64(2);
            f.bool(swizzle_exec);
            f.list(unread, |f, u| {
                let Unread { join, from, regs } = u;
                f.usize(*join);
                f.usize(*from);
                f.list(regs, |f, &r| f.reg(r));
            });
            any = true;
        }
    }
    // [`WHOLE`] (including `SHADOW_PAIRS_HASH` under `VICTORY_LS_SHADOW_PAIRS` and
    // `WATER_TILES_HASH` under `VICTORY_LS_SHADERS` or `VICTORY_LS_SHADERS_V120`)
    if let Some(rule) = active_rule_of(h) {
        f.u64(3);
        f.u64(match rule {
            Rule::WaveWide => 0,
            Rule::LanePairs => 1,
            Rule::ConsoleBranches => 2,
            Rule::WaveWideMade => 3,
            Rule::LocalWaves => 4,
        });
        any = true;
    }
    // the lowering lists (base fields under `VICTORY_LS_SHADERS`, `uint_buffer` under
    // `VICTORY_LS_UINT_BUFFER` / `VICTORY_LS_SHADERS_V120`)
    let mut l = if ls { lowering_of(h) } else { Lowering::default() };
    l.uint_buffer = if super::ls_uint_buffer() { uint_buffer_of(h) } else { None };
    if l != Lowering::default() {
        let Lowering {
            alike,
            halves,
            batch,
            counted,
            chosen_samplers,
            own_barriers,
            ordered_views,
            exchanged_adds,
            uint_buffer,
        } = l;
        f.u64(4);
        for on in [alike, halves, batch, counted, chosen_samplers] {
            f.bool(on);
        }
        match own_barriers {
            None => f.u64(0),
            Some(dwords) => {
                f.u64(1);
                f.u32(dwords);
            }
        }
        f.bool(ordered_views);
        f.bool(exchanged_adds);
        if let Some((user_data, dword)) = uint_buffer {
            f.u64(8);
            f.u64(u64::from(user_data));
            f.u32(dword);
        }
        any = true;
    }
    if ls && idle_lds_reads_of(h) {
        f.u64(5);
        any = true;
    }
    if ls && stripped_gone_of(h) {
        f.u64(6);
        any = true;
    }
    if any { *f.0.finalize().as_bytes() } else { NO_RULES }
}

/// The encoding [`rules_for`] digests: every number as 8 bytes little-endian, a list with its
/// length first, a choice by a number of its own.
pub(super) struct Feed(blake3::Hasher);

impl Feed {
    pub(super) fn u64(&mut self, v: u64) {
        self.0.update(&v.to_le_bytes());
    }

    pub(super) fn usize(&mut self, v: usize) {
        self.u64(v as u64);
    }

    pub(super) fn u32(&mut self, v: u32) {
        self.u64(u64::from(v));
    }

    pub(super) fn u8(&mut self, v: u8) {
        self.u64(u64::from(v));
    }

    pub(super) fn bool(&mut self, v: bool) {
        self.u64(u64::from(v));
    }

    pub(super) fn reg(&mut self, r: Reg) {
        match r {
            Reg::S(n) => {
                self.u64(0);
                self.u8(n);
            }
            Reg::Scc => self.u64(1),
            Reg::V(n) => {
                self.u64(2);
                self.u64(u64::from(n));
            }
        }
    }

    pub(super) fn list<T>(&mut self, items: &[T], mut each: impl FnMut(&mut Self, &T)) {
        self.usize(items.len());
        for item in items {
            each(self, item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn by_hash_tables_have_quality_safe_entries_and_no_redundant_pops() {
        // 12 quality-safe GFX10 patches (10 PS_PedTexturedCutOutTint_Zero POPS patches omitted).
        assert_eq!(CODE.len(), 12);
        // None of the 10 POPS FNVs should be in CODE.
        assert!(!CODE.iter().any(|c| c.fnv == 0xc0b5_fee4_8189_eac6));
        // Core quality/stability tables are populated.
        assert_eq!(TABLE.len(), 11);
        assert_eq!(WHOLE.len(), 40);
        assert_eq!(CHOSEN_SAMPLERS.len(), 40);
        assert_eq!(IDLE_LDS_READS.len(), 27);
        assert_eq!(ORDERED_VIEWS.len(), 10);
        assert_eq!(STRIPPED_GONE.len(), 40);
        assert_eq!(OWN_BARRIERS.len(), 4);
        assert_eq!(ALIKE.len(), 3);
        assert_eq!(EXCHANGED_ADDS.len(), 1);
        assert_eq!(HALF_WAVE_LDS.len(), 1);
        assert_eq!(BATCHED_LANE_READS.len(), 1);
        assert_eq!(COUNTED_VIEWS.len(), 1);
        // #1691 shadow mask, reflection/probe, and light-cluster wave32 fixes.
        for (h, want) in [
            (0xbc76_c37f_9fa3_672b, Rule::WaveWide),
            (0x12b0_005a_30bc_18a9, Rule::WaveWide),
            (0x40bc_5fd0_52ac_fdf4, Rule::WaveWideMade),
            (0xf8f7_1293_0c60_6707, Rule::WaveWideMade),
            (0x294e_7cdd_91eb_d1f1, Rule::WaveWideMade),
            (0xb271_1644_ca55_66cc, Rule::WaveWide),
            (0x0903_8027_4598_5664, Rule::WaveWide),
            (0xa893_b565_f109_94b2, Rule::WaveWide),
            (0x55d2_bce9_1ec9_abcc, Rule::WaveWideMade),
        ] {
            assert_eq!(rule_of(h), Some(want), "missing #1691 WHOLE entry {h:016x}");
        }
        for h in [
            0xbc76_c37f_9fa3_672b, // CS_GenerateShadowMasks
            0x12b0_005a_30bc_18a9, // CS_GenerateShadowMasks_Raytraced
            0x5dc3_b259_8662_2949, // CS_TV_Tiled (coexists with STRIPPED_GONE)
            0x6f22_5b64_1c5b_0708, // TV_Tiled_LocalLights
        ] {
            assert!(idle_lds_reads_of(h), "missing IDLE_LDS_READS entry {h:016x}");
        }
        assert!(stripped_gone_of(0x5dc3_b259_8662_2949));
        // PS_PedTexturedCutOutTint_Zero rasterizer-ordered views (10 builds).
        for &h in ORDERED_VIEWS {
            assert!(lowering_of(h).ordered_views, "missing ORDERED_VIEWS lowering for {h:016x}");
        }
        assert!(!lowering_of(0x1234_5678).ordered_views);
        // B4 staircase local-light shadow fix (`CS_ShadowRenderTiledMiscCB`, issue #391).
        assert_eq!(rule_of(SHADOW_PAIRS_HASH), Some(Rule::LanePairs));
        super::super::with_ls_shadow_pairs(false, || {
            assert_eq!(active_rule_of(SHADOW_PAIRS_HASH), None);
        });
        super::super::with_ls_shadow_pairs(true, || {
            super::super::with_ls_shaders(false, || {
                assert_eq!(active_rule_of(SHADOW_PAIRS_HASH), Some(Rule::LanePairs));
            });
        });
        // R32_UINT shadow & tile classifier buffers.
        for h in [0x9991e29feaa26e3e, 0x67353810417f6c19, 0x4e9b58cc637d9272] {
            assert_eq!(lowering_of(h).uint_buffer, Some((4, 480)));
        }
        assert_eq!(lowering_of(0x1234_5678).uint_buffer, None);
        // CS_BeginUpdate NVIDIA 0x8007000E fix is present.
        assert!(lowering_of(0x7f61_193d_2c0e_5f22).exchanged_adds);
        // TV_GenerateTiles water dark-blocks fix is present.
        assert_eq!(rule_of(WATER_TILES_HASH), Some(Rule::LocalWaves));
        super::super::with_ls_shaders(false, || {
            super::super::with_ls_shaders_v120(true, || {
                assert_eq!(active_rule_of(WATER_TILES_HASH), Some(Rule::LocalWaves));
            });
        });
        // GI SH integration has alike + half_wave_lds + batched_lane_reads.
        let gi = lowering_of(0x0a5d_4f90_47b3_dce4);
        assert!(gi.alike && gi.halves && gi.batch);
    }

    #[test]
    fn by_hash_rules_for_returns_no_rules_for_unknown_and_is_gated_off_by_default() {
        assert_eq!(rules_for(b"not a dxbc container"), NO_RULES);
        // Verify code_key FNV-1a determinism and replace_code gating.
        let mut sample = vec![0u8; 768];
        let k1 = code_key(&sample);
        let k2 = code_key(&sample);
        assert_eq!(k1, k2);
        let before = sample.clone();
        super::super::with_ls_shaders(false, || {
            replace_code(&mut sample);
        });
        assert_eq!(sample, before);
    }

    #[test]
    fn by_hash_enter_guards_restore_previous_state() {
        assert_eq!(current(), Rules::default());
        assert_eq!(current_lowering(), Lowering::default());
        {
            let _r = enter(Rules { swizzle_exec: true, unread: &[] });
            let _l = enter_lowering(Lowering { exchanged_adds: true, ..Lowering::default() });
            let _h = enter_hash(0x1234_5678_9abc_def0);
            assert!(current().swizzle_exec);
            assert!(current_lowering().exchanged_adds);
            assert_eq!(current_hash(), 0x1234_5678_9abc_def0);
        }
        assert_eq!(current(), Rules::default());
        assert_eq!(current_lowering(), Lowering::default());
        assert_eq!(current_hash(), 0);
    }

    #[test]
    fn tables_name_each_program_once() {
        let tables: [(&str, Vec<u64>); 12] = [
            ("TABLE", TABLE.iter().map(|e| e.0).collect()),
            ("WHOLE", WHOLE.iter().map(|e| e.0).collect()),
            ("OWN_BARRIERS", OWN_BARRIERS.iter().map(|e| e.0).collect()),
            ("IDLE_LDS_READS", IDLE_LDS_READS.to_vec()),
            ("ALIKE", ALIKE.to_vec()),
            ("HALF_WAVE_LDS", HALF_WAVE_LDS.to_vec()),
            ("BATCHED_LANE_READS", BATCHED_LANE_READS.to_vec()),
            ("COUNTED_VIEWS", COUNTED_VIEWS.to_vec()),
            ("CHOSEN_SAMPLERS", CHOSEN_SAMPLERS.to_vec()),
            ("ORDERED_VIEWS", ORDERED_VIEWS.to_vec()),
            ("EXCHANGED_ADDS", EXCHANGED_ADDS.to_vec()),
            ("STRIPPED_GONE", STRIPPED_GONE.to_vec()),
        ];
        for (name, table) in tables {
            let mut seen = std::collections::HashSet::new();
            let twice: Vec<String> = table
                .iter()
                .filter(|&&h| !seen.insert(h))
                .map(|h| format!("{h:016x}"))
                .collect();
            assert!(twice.is_empty(), "{name} names {twice:?} more than once");
        }
    }

    #[test]
    fn lane_pairs_does_not_overlap_stripped_gone_and_flag_gates_pr2586() {
        // Static invariant (PR #2586): no `Rule::LanePairs` program may also appear in `STRIPPED_GONE`.
        let overlap: Vec<String> = WHOLE
            .iter()
            .filter(|&&(_, rule)| rule == Rule::LanePairs)
            .map(|&(h, _)| h)
            .filter(|h| STRIPPED_GONE.contains(h))
            .map(|h| format!("{h:016x}"))
            .collect();
        assert!(
            overlap.is_empty(),
            "LanePairs entries must not overlap STRIPPED_GONE: {overlap:?}"
        );
        // `CS_ShadowRenderTiledCascades` (`191ecaed66eea3b1`) stays in `STRIPPED_GONE`, not `WHOLE`.
        assert!(STRIPPED_GONE.contains(&0x191e_caed_66ee_a3b1));
        assert_eq!(rule_of(0x191e_caed_66ee_a3b1), None);
        // `CS_ShadowRenderTiledMiscCB` (`804b342cb4b9d1e9`) is `LanePairs` and removed from `STRIPPED_GONE`.
        assert!(!STRIPPED_GONE.contains(&SHADOW_PAIRS_HASH));
        // All 10 PR #2586 hashes are `LanePairs` by default (`VICTORY_LS_TILED_SHADOW_PAIRS=1`)
        // and revert cleanly to `STRIPPED_GONE` when `VICTORY_LS_TILED_SHADOW_PAIRS=0`.
        super::super::with_ls_shaders(true, || {
            super::super::with_ls_tiled_shadow_pairs(true, || {
                for &h in &TILED_SHADOW_PAIRS_HASHES {
                    assert_eq!(rule_of(h), Some(Rule::LanePairs), "WHOLE missing {h:016x}");
                    assert_eq!(active_rule_of(h), Some(Rule::LanePairs));
                    assert!(!stripped_gone_of(h));
                }
            });
            super::super::with_ls_tiled_shadow_pairs(false, || {
                for &h in &TILED_SHADOW_PAIRS_HASHES {
                    assert_eq!(active_rule_of(h), None);
                    assert!(stripped_gone_of(h));
                }
            });
        });
    }
}
