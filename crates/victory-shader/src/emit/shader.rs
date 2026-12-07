//! A DXIL vertex, pixel, compute or mesh shader under construction: the module,
//! the `dx.op` declarations it calls, its signatures and bound resources,
//! and the metadata and container that wrap it up (SM 6.6, validator 1.6).

use super::bitcode::{Attr, Md, Module, Ty, V};
use super::container::{self, Binding, Psv, SigElement};

/// Where the shader reads its user data: `b0` in this space.
pub const USER_DATA_SPACE: u32 = 0;
/// Where immediate samplers are bound: `s<n>` in this space.
pub const SAMPLER_SPACE: u32 = 0;
/// Where root CBVs and SRVs are bound: `b<root parameter index>` and
/// `t<root parameter index>` in this space.
pub const ROOT_CBV_SPACE: u32 = 1;

/// The root SRV `t<SLOT_STRIDES>` in [`ROOT_CBV_SPACE`] of a shader that
/// reads buffers through descriptors it picks from the view heap at an
/// index it computes (SM 6.6 dynamic resources): a raw buffer of
/// [`SLOT_STRIDES_COUNT`] dwords the host keeps, dword `i` the bytes per
/// element of the buffer view at heap slot `i` (0: none or not a buffer).
/// The console's descriptor holds that stride and its hardware multiplies
/// the element index by it; the program's code does not say it, and the
/// used-resource list only names what tables hold. A shader that has this
/// root SRV also tells the host that the buffer views of the whole heap
/// must be ready when it runs, not only those its tables name.
pub const SLOT_STRIDES: u8 = 255;
/// The same table of strides and format kinds as [`SLOT_STRIDES`], bound for
/// shaders that only inspect views from descriptor tables (`RootType::Table`).
/// Kept distinct from [`SLOT_STRIDES`] so the host binds the table without
/// running the full bindless heap buffer sweep.
pub const SLOT_TABLE_STRIDES: u8 = 252;
/// S8 (`VICTORY_LS_STAGE=1`): `t<SLOT_TABLES>` in [`ROOT_CBV_SPACE`] is the raw
/// buffer of host view slots the host binds for the stage (`table_lists`).
/// Mutually exclusive with [`SLOT_TABLE_STRIDES`] (both use `t252`): emitted
/// only when `VICTORY_LS_STAGE=1`.
pub const SLOT_TABLES: u8 = 252;
/// S8 (`VICTORY_LS_STAGE=1`): `t<SLOT_SHIFTS>` in [`ROOT_CBV_SPACE`] is the raw
/// buffer of raw-view start shifts (0, 4, 8 or 12 bytes, or [`SHIFT_STRUCTURE`])
/// per host view heap slot.
pub const SLOT_SHIFTS: u8 = 253;
/// The [`SLOT_SHIFTS`] dword of a host view heap slot that shows a host
/// ray-tracing acceleration structure.
pub const SHIFT_STRUCTURE: u32 = 0x80;
/// Bit 31 of a constant view's dword in a table's list ([`SLOT_TABLES`]) that
/// says its constants lie in title memory the card reads in place at
/// [`heap_view_slot`].
pub const CONSTANTS_IN_HEAP: u32 = 1 << 31;
/// Bit 31 of a buffer view's dword in a table's list ([`SLOT_TABLES`]) that
/// says its bytes lie in title memory the card reads in place at
/// [`heap_view_slot`].
pub const BYTES_IN_HEAP: u32 = CONSTANTS_IN_HEAP;
/// Most bytes the view at [`heap_view_slot`] may show (`2^31 - 64 KiB`).
pub const CONSTANTS_REACH: u64 = 0x7fff_0000;

static VIEW_TITLE_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`view_title_limit`].
    pub(crate) static VIEW_TITLE_LIMIT_HERE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// Sets the title's view-slot ceiling (`title_end`, the null slot ending title
/// slots when `VICTORY_LS_STAGE=1`).
pub fn set_view_title_limit(limit: u32) {
    VIEW_TITLE_LIMIT.store(limit, std::sync::atomic::Ordering::Relaxed);
}

/// The title's view-slot ceiling (`title_end`, 0 if unset).
pub fn view_title_limit() -> u32 {
    #[cfg(test)]
    if let Some(limit) = VIEW_TITLE_LIMIT_HERE.get() {
        return limit;
    }
    VIEW_TITLE_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// The view-heap slot of the raw view of the fed graphics heap
/// (`view_title_limit() + 1`, e.g. `606_783` on a 1,000,000-slot portable heap).
pub fn heap_view_slot() -> u32 {
    view_title_limit() + 1
}
/// Root SRV of guest buffer addresses by resource-heap slot. The first
/// 64-bit entry holds the title slot count, followed by one address per
/// title slot and a zero address for an out-of-range index.
pub const SLOT_VIEW_ADDRESSES: u8 = 250;
/// Root SRV `t<SLOT_CODE_TABLE>` in [`ROOT_CBV_SPACE`]: the shader's constant
/// code table moved out of DXIL private constant globals into a shared upload buffer
/// (`VICTORY_CODE_TABLE_PRIVATE=1` restores inline DXIL globals).
pub const SLOT_CODE_TABLE: u8 = 249;
/// Root SRV `t<SLOT_VIEW_REMAP>` in [`ROOT_CBV_SPACE`]: logical-to-physical
/// view-heap descriptor index table (`SLOT_STRIDES_COUNT` `u32`s) when
/// [`view_remap`] is active (`VICTORY_REMAP_VIEWS=1`).
pub const SLOT_VIEW_REMAP: u8 = 248;
/// The bits of a [`SLOT_STRIDES`] dword that hold the stride when
/// [`view_start_remainder`] is off.
pub const VIEW_STRIDE_BITS: u32 = (1 << 30) - 1;
/// Byte remainder of a structured view made raw from the preceding 16-byte
/// boundary (ported from upstream Darner / foxhound).
pub const VIEW_START_SHIFT: u32 = 26;
/// Bit mask of the 4-bit start remainder in [`SLOT_STRIDES`] / [`SLOT_TABLE_STRIDES`].
pub const VIEW_START_MASK: u32 = 15 << VIEW_START_SHIFT;
/// Outside every widened view, with space for a subword access's second dword.
pub const VIEW_START_OUTSIDE: u32 = !15;

#[cfg(test)]
thread_local! {
    /// A test's choice for [`wd1_view_start`], for its thread only.
    pub(crate) static TEST_WD1_VIEW_START: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Runs `f` with [`wd1_view_start`] overridden on the current test thread.
#[cfg(test)]
pub(crate) fn with_wd1_view_start<T>(on: bool, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<bool>);
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_WD1_VIEW_START.set(self.0);
        }
    }
    let _reset = Reset(TEST_WD1_VIEW_START.replace(Some(on)));
    f()
}

/// `VICTORY_WD1_VIEW_START=1` (off by default): structured views at dword-aligned
/// starts between two multiples of 16 are raw on the original buffer, with the
/// start remainder added and logically bounded by the shader (`lower/viewstart.rs`,
/// ported from upstream Darner / foxhound). Part of the translation: the shader
/// cache keys on it.
pub fn wd1_view_start() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_WD1_VIEW_START.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WD1_VIEW_START").is_some_and(|v| v == "1"))
}

/// Alias matching Darner's `view_start_remainder()` entry point, gated behind
/// `VICTORY_WD1_VIEW_START=1` (default OFF).
pub fn view_start_remainder() -> bool {
    wd1_view_start()
}
/// In a [`SLOT_STRIDES`] dword: a typed buffer view of an integer format
/// (`UINT` or `SINT`), whose 16-bit typed accesses (`_d16`) pass bits.
/// (After VIctory 4243a96a.)
pub const VIEW_INTEGER: u32 = 1 << 31;
/// With [`VIEW_INTEGER`]: a signed (`SINT`) format.
pub const VIEW_SIGNED: u32 = 1 << 30;
/// Dwords of the [`SLOT_STRIDES`] buffer: heap indices are clamped to it.
pub const SLOT_STRIDES_COUNT: u32 = 1 << 21;

/// Title memory by address (`resource::MEMORY`): console code reads and
/// writes through raw 40-bit addresses it takes from root constants,
/// descriptors and other memory (the ray-tracing structure builder and the
/// programs that walk its structures). The host keeps copies of the title
/// memory shaders use; a shader with such an access finds the copy by the
/// address:
///
/// - the root SRV `t<SLOT_MEMORY>` in [`ROOT_CBV_SPACE`] is a directory of
///   [`MEMORY_PAGES`] entries of two dwords, one per 64 KiB of title
///   address space: the number of the host copy holding that page (0: none
///   yet; with [`MEMORY_READ_ONLY`]: stores there are dropped) and the page's
///   byte offset in that copy;
/// - copy `n` is the raw buffer view at view-heap slot `base + n`, `base`
///   the user-data dword of kind [`USER_MEMORY_BASE`]; slot `base` itself
///   reads zeros and drops writes;
/// - the root UAV `u<SLOT_FAULTS>` takes the page numbers of accesses that
///   found no copy ([`MEMORY_FAULTS`] dwords, dword 0 a sink), which the
///   host reads afterwards to make those copies for the frames to come.
pub const SLOT_MEMORY: u8 = 254;
/// See [`SLOT_MEMORY`].
pub const SLOT_FAULTS: u8 = 253;
/// With `VICTORY_SAMPLED_MARKS=1`: the root UAV `u<SLOT_SAMPLED>` in
/// [`ROOT_CBV_SPACE`], one bit per view heap slot ([`SAMPLED_MARKS`]
/// dwords), set by every texture read or sample through a slot picked from
/// the heap. The host reads from it which of the textures shaders pick by
/// index they use.
pub const SLOT_SAMPLED: u8 = 251;
/// Dwords of the [`SLOT_SAMPLED`] buffer: a bit for each of 2^22 slots
/// (the largest host view heap, raw twins included).
pub const SAMPLED_MARKS: u32 = 1 << 17;
/// Root UAV `u<SLOT_MEET>`: three dwords the face-relocation compute adds to,
/// meetings, wait iterations and wait atomics. Ours, not the title's.
pub const SLOT_MEET: u8 = 252;

/// The root UAV `u<SLOT_PAIR_MISSES>` in [`ROOT_CBV_SPACE`]: where the two
/// host waves of a console wave note a meeting that ran out (one half waited
/// its bound for the other, `lower/pair.rs`). [`PAIR_MISS_ENTRIES`] pairs of
/// dwords: a program's key ([`program_key`] of its container) at entry
/// `key % PAIR_MISS_ENTRIES`, then the number of waves that ran out. The host
/// reads it back and names the programs in its frame log.
pub const SLOT_PAIR_MISSES: u8 = 250;
/// First root SRV `t<n>` in [`ROOT_CBV_SPACE`] of the hardware ray-tracing
/// acceleration structures (`VICTORY_HW_RT=1`, `rayquery.rs`): a console
/// traversal loop lifted to a DXR 1.1 `RayQuery` reads its top-level
/// structure through a root `RaytracingAccelerationStructure` SRV here, which
/// the host binds to the host structure it built for the console one the
/// title's descriptor names. Twelve slots, `t230..=t241`: below our own root
/// views (249 and up), above any title root parameter.
/// (Ported from Leslie-d-a/VIctory-NVIDIA-HWRT 570a7f7c; original by
/// dakisback2/VIctory-Nvidia-Linux 85b0b11b, which used `t240..=t251`.)
pub const SLOT_TLAS_BASE: u8 = 230;
/// Last root SRV slot of [`SLOT_TLAS_BASE`]'s range.
pub const SLOT_TLAS_MAX: u8 = 241;
/// Entries of the [`SLOT_PAIR_MISSES`] buffer (two dwords each).
pub const PAIR_MISS_ENTRIES: u32 = 256;

/// The 32-bit key a translated program notes in [`SLOT_PAIR_MISSES`] by: the
/// FNV-1a hash of its container's bytes, which the host computes the same way
/// for the containers it translates.
pub fn program_key(container: &[u8]) -> u32 {
    container
        .iter()
        .fold(0x811C_9DC5u32, |h, &b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193))
}

/// Entries of the [`SLOT_MEMORY`] directory: title addresses below 128 GiB.
pub const MEMORY_PAGES: u32 = 1 << 21;
/// In a directory entry's first dword: shaders do not store there by address
/// (a title buffer the structure builder has not been given to write).
pub const MEMORY_READ_ONLY: u32 = 1 << 31;
/// Dwords of the [`SLOT_FAULTS`] buffer.
pub const MEMORY_FAULTS: u32 = 4096;
/// `RootType::Other` code of a user-data dword the host computes: the view
/// heap slot of the memory copies' views ([`SLOT_MEMORY`]).
pub const USER_MEMORY_BASE: u32 = 0x100;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address of the buffer view at dword `dword` of the
/// descriptor table of root parameter `slot`; [`USER_VIEW_ADDRESS`] + 1:
/// its bits from 32 up. (Console code reads the address out of a buffer
/// descriptor and uses it as a pointer.)
pub const USER_VIEW_ADDRESS: u32 = 0x101;
/// `RootType::Other` code of a user-data dword the host computes: the
/// bytes (0 to 15) by which the raw view the host binds for the root view
/// of root parameter `slot` begins before the title's address. A raw view
/// begins on 16 bytes of its host buffer; the console's root views begin
/// anywhere (the structure builder's counters sit at addresses ending in
/// 4 and c). The shader adds the dword to every byte offset through that
/// view. Asked for every root UAV.
pub const USER_VIEW_BIAS: u32 = 0x103;
/// `RootType::Other` code of a user-data dword the host computes: the low
/// 32 bits of the title address in the root view of root parameter `slot`;
/// [`USER_ROOT_ADDRESS`] + 1: its bits from 32 up. Programs with a spilled
/// user-data table (the ray-tracing structure builder's) reach what their
/// root views name as title memory by address ([`SLOT_MEMORY`]): a root view
/// has no size, and the host's copy of what it names may end in the middle of
/// it (a structure of megabytes crosses the 4 MiB windows).
pub const USER_ROOT_ADDRESS: u32 = 0x104;
/// `RootType::Other` code of a user-data dword the host sets at a dispatch
/// counted in threads (the console's `DispatchX`): how many of the threads
/// numbered along X run (0: all of every group). The metadata's `dword` is
/// the group's width. Asked for by the structure builder's programs
/// ([`crate::spill::is_spilled`]).
pub const USER_DISPATCH_THREADS_X: u32 = 0x106;
/// `RootType::Other` code of a user-data dword the host sets at a draw of a
/// pixel program translated for the console's sample mask
/// ([`super::with_pixel_mask`]): bit `i` set when pixel `i` of each 2x2 quad
/// is drawn (`i` = x & 1 | (y & 1) << 1 in render-target pixels). The
/// console's `OMSetSampleMaskX` gives 16 sample bits a pixel; a host target of
/// one sample keeps a pixel when its sample 0 bit is set.
pub const USER_PIXEL_MASK: u32 = 0x108;

/// `ShaderFlags` bits (metadata) and their `SFI0` feature bits.
pub(crate) mod flags {
    /// ForceEarlyDepthStencil: HLSL's `[earlydepthstencil]` (no `SFI0` bit).
    pub const EARLY_DEPTH_STENCIL: u64 = 1 << 3;
    pub const RAW_BUFFERS: u64 = 1 << 4;
    pub const DOUBLES: u64 = 1 << 2;
    pub const STENCIL_REF: u64 = 1 << 11;
    pub const TYPED_UAV_LOADS: u64 = 1 << 13;
    /// Unordered views in a vertex, geometry or mesh program.
    pub const UAVS_EVERY_STAGE: u64 = 1 << 16;
    pub const ROVS: u64 = 1 << 18;
    pub const WAVE_OPS: u64 = 1 << 19;
    pub const BARYCENTRICS: u64 = 1 << 22;
    pub const INT64: u64 = 1 << 20;
    /// DXR 1.1 inline ray tracing (`RayQuery`), `ShaderFlags` bit 25 (`SFI0` `0x10_0000`).
    pub const RAYTRACING_TIER_1_1: u64 = 1 << 25;
    pub const ATOMIC_TYPED64: u64 = 1 << 27;
    pub const ATOMIC_HEAP64: u64 = 1 << 32;
    pub const RESOURCE_HEAP: u64 = 1 << 30;
    pub const SAMPLER_HEAP: u64 = 1 << 31;
}

/// DXIL `dx.op.rayQuery_*` opcodes (SM 6.5/6.6, DXR 1.1).
/// (Ported from Leslie-d-a/VIctory-NVIDIA-HWRT 570a7f7c; original by dakisback2 85b0b11b.)
#[allow(dead_code)]
pub(crate) mod rq_op {
    pub const ALLOCATE: u32 = 178;
    pub const TRACE_INLINE: u32 = 179;
    pub const PROCEED: u32 = 180;
    pub const ABORT: u32 = 181;
    pub const COMMIT_NON_OPAQUE_TRIANGLE: u32 = 182;
    pub const COMMITTED_STATUS: u32 = 184;
    pub const CANDIDATE_TYPE: u32 = 185;
    pub const CANDIDATE_OBJ_TO_WORLD_3X4: u32 = 186;
    // DXIL.rst / DxilConstants.h: both candidate matrices (186, 187), then both committed
    // ones (188, 189). These two were swapped, so a committed hit's object-to-world rows read
    // the candidate's world-to-object matrix (interior light flicker with hardware RT, #214).
    pub const CANDIDATE_WORLD_TO_OBJ_3X4: u32 = 187;
    pub const COMMITTED_OBJ_TO_WORLD_3X4: u32 = 188;
    pub const COMMITTED_WORLD_TO_OBJ_3X4: u32 = 189;
    pub const CANDIDATE_TRIANGLE_FRONT_FACE: u32 = 191;
    pub const COMMITTED_TRIANGLE_FRONT_FACE: u32 = 192;
    pub const CANDIDATE_TRIANGLE_BARYCENTRICS: u32 = 193;
    pub const COMMITTED_TRIANGLE_BARYCENTRICS: u32 = 194;
    pub const RAY_FLAGS: u32 = 195;
    pub const WORLD_RAY_ORIGIN: u32 = 196;
    pub const WORLD_RAY_DIR: u32 = 197;
    pub const RAY_T_MIN: u32 = 198;
    pub const CANDIDATE_TRIANGLE_RAY_T: u32 = 199;
    pub const COMMITTED_RAY_T: u32 = 200;
    pub const CANDIDATE_INSTANCE_INDEX: u32 = 201;
    pub const CANDIDATE_INSTANCE_ID: u32 = 202;
    pub const CANDIDATE_GEOMETRY_INDEX: u32 = 203;
    pub const CANDIDATE_PRIMITIVE_INDEX: u32 = 204;
    pub const CANDIDATE_OBJECT_RAY_ORIGIN: u32 = 205;
    pub const CANDIDATE_OBJECT_RAY_DIR: u32 = 206;
    pub const COMMITTED_INSTANCE_INDEX: u32 = 207;
    pub const COMMITTED_INSTANCE_ID: u32 = 208;
    pub const COMMITTED_GEOMETRY_INDEX: u32 = 209;
    pub const COMMITTED_PRIMITIVE_INDEX: u32 = 210;
    pub const COMMITTED_OBJECT_RAY_ORIGIN: u32 = 211;
    pub const COMMITTED_OBJECT_RAY_DIR: u32 = 212;
    pub const CANDIDATE_INSTANCE_CONTRIBUTION: u32 = 214;
    pub const COMMITTED_INSTANCE_CONTRIBUTION: u32 = 215;
}

pub(crate) struct Types {
    pub void: Ty,
    pub i1: Ty,
    pub i32: Ty,
    pub f32: Ty,
    pub handle: Ty,
    pub props: Ty,
    pub bind: Ty,
    pub cbuf_ret: Ty,
    pub res_ret: Ty,
}

/// What a mesh shader declares beyond its thread-group size.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mesh {
    pub max_vertices: u32,
    pub max_primitives: u32,
    /// 1 lines, 2 triangles.
    pub topology: u8,
}

/// What a geometry shader declares: triangles in, triangle strips out on
/// stream 0, one instance.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Geometry {
    pub max_vertices: u32,
}

/// The null slot every host view heap keeps at its end (0: no limit). Shaders translated while
/// it is set read that slot for any view index at or past it. A read past a heap's end is
/// undefined: a host that caps its heap (NVIDIA at 1 000 000 views; a retail game's heap is
/// larger) hung its GPU (GPU-based validation: "descriptor heap index out of bounds"), and AMD
/// RDNA3 took a page fault and removed the device.
static VIEW_LIMIT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// See [`VIEW_LIMIT`]: `null_slot` is the last slot of the host's view heap, kept null.
pub fn set_view_heap_limit(null_slot: u32) {
    VIEW_LIMIT.store(null_slot, std::sync::atomic::Ordering::Relaxed);
}

/// See [`VIEW_LIMIT`]: the null slot shaders translated now clamp view indices to (0: none).
pub fn view_heap_limit() -> u32 {
    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// End of RAGE 9's lower persistent bindless region (`0xB4000`, 64-KiB guest-page-aligned).
pub const TAIL_REMAP_LOWER_END: u32 = 737_280;
/// Start of RAGE 9's upper top-down persistent bindless region (`0x12E000`, 64-KiB guest-page-aligned).
pub const TAIL_REMAP_UPPER_START: u32 = 1_236_992;
/// Downward shift (`0x7A000 = 499,712`) mapping `[1,236,992 .. 1,499,711)` -> `[737,280 .. 999,999)`.
pub const TAIL_REMAP_SHIFT: u32 = TAIL_REMAP_UPPER_START - TAIL_REMAP_LOWER_END;
/// Null sentinel slot on `1,000,000`-view portable heaps (`PORTABLE_VIEWS - 1`).
pub const TAIL_REMAP_NULL_SLOT: u32 = 999_999;
/// End of RAGE 9's upper persistent bindless region (`0x130000 = 1,245,184`).
pub const TAIL_REMAP_UPPER_END: u32 = 1_245_184;
/// Start of the `65,536`-slot physical ring window for `ViewRemapMode::TailRing` (`737,280 + 8,192`).
pub const TAIL_RING_PHYS_START: u32 = 745_472;
/// Power-of-two physical window size (`65,536` slots, >1.5x per-frame ring writes) for middle-ring `[737,280..1,236,992)`.
pub const TAIL_RING_WINDOW: u32 = 65_536;
/// Bitmask for wrapping middle-ring offsets into `[0 .. 65,536)`.
pub const TAIL_RING_MASK: u32 = TAIL_RING_WINDOW - 1;
/// Downward shift for dynamic slots `[1,245,184 .. 1,434,175)` -> `[811,008 .. 999,999)`.
pub const TAIL_RING_DYN_SHIFT: u32 = TAIL_REMAP_UPPER_END - (TAIL_RING_PHYS_START + TAIL_RING_WINDOW);

/// Pure logical-to-physical slot mapping for [`ViewRemapMode::Tail`]:
/// - `[0 .. 737,280)` -> `index` (`1:1` lower persistent allocator);
/// - `[737,280 .. 1,236,992)` -> `999,999` (`null`, transient per-frame table ring);
/// - `[1,236,992 .. 1,499,711)` -> `index - 499,712` (`[737,280 .. 999,999)` upper persistent + dynamic);
/// - `>= 1,499,711` -> `999,999` (`null`).
#[inline]
pub const fn tail_remap_slot(index: u32) -> u32 {
    if index < TAIL_REMAP_LOWER_END {
        index
    } else if index >= TAIL_REMAP_UPPER_START {
        let shifted = index - TAIL_REMAP_SHIFT;
        if shifted < TAIL_REMAP_NULL_SLOT {
            shifted
        } else {
            TAIL_REMAP_NULL_SLOT
        }
    } else {
        TAIL_REMAP_NULL_SLOT
    }
}

/// Pure logical-to-physical slot mapping for [`ViewRemapMode::TailRing`] (`VICTORY_B5_RING_REMAP=1`):
/// - `[0 .. 737,280)` -> `index` (`1:1` lower persistent);
/// - `[737,280 .. 1,236,992)` -> `745,472 + ((index - 737,280) & 0xFFFF)` (`65,536`-slot active ring window, eliminating the `NULL` gap!);
/// - `[1,236,992 .. 1,245,184)` -> `index - 499,712` (`[737,280 .. 745,472)` upper persistent);
/// - `[1,245,184 .. 1,434,175)` -> `index - 434,176` (`[811,008 .. 999,999)` dynamic table slots);
/// - `>= 1,434,175` -> `999,999` (`null`).
#[inline]
pub const fn tail_ring_remap_slot(index: u32) -> u32 {
    if index < TAIL_REMAP_LOWER_END {
        index
    } else if index < TAIL_REMAP_UPPER_START {
        TAIL_RING_PHYS_START + ((index - TAIL_REMAP_LOWER_END) & TAIL_RING_MASK)
    } else if index < TAIL_REMAP_UPPER_END {
        index - TAIL_REMAP_SHIFT
    } else {
        let shifted = index - TAIL_RING_DYN_SHIFT;
        if shifted < TAIL_REMAP_NULL_SLOT {
            shifted
        } else {
            TAIL_REMAP_NULL_SLOT
        }
    }
}

/// Logical-to-physical view-heap index remapping mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ViewRemapMode {
    /// Disabled: view indices clamp directly to [`view_heap_limit`].
    Off = 0,
    /// Zero-load piecewise ALU tail compaction (`[1,236,992 .. 1,499,711)` -> `[737,280 .. 999,999)`).
    Tail = 1,
    /// Legacy full-table indirection through root SRV `t<SLOT_VIEW_REMAP>` (`t248`).
    TableV3 = 2,
    /// Zero-load piecewise ALU tail + 65,536-slot active middle-ring window (`VICTORY_B5_RING_REMAP=1`).
    TailRing = 3,
}

impl ViewRemapMode {
    #[inline]
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Tail,
            2 => Self::TableV3,
            3 => Self::TailRing,
            _ => Self::Off,
        }
    }
}

/// Active view-heap remapping mode (`0` = `Off`, `1` = `Tail`, `2` = `TableV3`).
static VIEW_REMAP_MODE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`view_remap_mode`].
    pub(crate) static VIEW_REMAP_MODE_HERE: std::cell::Cell<Option<ViewRemapMode>> = const { std::cell::Cell::new(None) };
}

/// Sets the active logical-to-physical view-heap remapping mode.
pub fn set_view_remap_mode(mode: ViewRemapMode) {
    VIEW_REMAP_MODE.store(mode as u8, std::sync::atomic::Ordering::Relaxed);
}

/// Returns the active logical-to-physical view-heap remapping mode.
pub fn view_remap_mode() -> ViewRemapMode {
    #[cfg(test)]
    if let Some(mode) = VIEW_REMAP_MODE_HERE.get() {
        return mode;
    }
    ViewRemapMode::from_u8(VIEW_REMAP_MODE.load(std::sync::atomic::Ordering::Relaxed))
}

/// Enables or disables legacy `t<SLOT_VIEW_REMAP>` (`t248`) table remapping.
pub fn set_view_remap(on: bool) {
    set_view_remap_mode(if on {
        ViewRemapMode::TableV3
    } else {
        ViewRemapMode::Off
    });
}

/// Whether translated shaders remap view-heap indices via root SRV `t<SLOT_VIEW_REMAP>` (`TableV3`).
pub fn view_remap() -> bool {
    view_remap_mode() == ViewRemapMode::TableV3
}

/// Where the host's raw twins of its buffer views start in its view heaps (0: there are none).
///
/// A buffer a shader picks from the heap by an index it computes is read as raw bytes whatever
/// view the title has there, and the index comes from data: a record of a mesh long gone, a list
/// entry nothing wrote. On AMD a raw load through a view that is not raw (typed, structured, a
/// constant buffer's) has no end: it reads whatever lies there, up to 4 GiB on, and loses the
/// device where nothing does; and a texture's descriptor read as a buffer's is a wild address.
/// So the host keeps, for slot `i`, a raw view of the same bytes at this place + `i` (a constant
/// buffer view of a constant buffer in a title slot, a null raw view of everything else), and
/// shaders translated while this is set read picked buffers there, and tables' buffers that they
/// read as raw bytes.
/// A power of two above every slot index.
static RAW_VIEWS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(test)]
thread_local! {
    /// For a test's thread alone.
    pub(crate) static RAW_VIEWS_HERE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// See [`RAW_VIEWS`].
pub fn set_raw_views(first: u32) {
    debug_assert!(first == 0 || first.is_power_of_two());
    RAW_VIEWS.store(first, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    /// For a test's thread alone: [`constants_raw`].
    pub(crate) static CONSTANTS_RAW_HERE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Renderer port 5 (`VICTORY_PORT_CBV=1`; off by default): constant buffers are read as raw
/// bytes, a table's through the raw twin of its slot ([`raw_views`]), a root one as a root SRV,
/// so the host can give the card the title's bytes where they are (16-byte aligned, which a
/// constant buffer view cannot take) instead of a copy made at every submission. The host's
/// views must follow: the twin of every constant buffer's slot a raw view of its bytes. Part of
/// the translation: the shader cache keys on the switch.
pub fn constants_raw() -> bool {
    #[cfg(test)]
    if let Some(on) = CONSTANTS_RAW_HERE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_CBV").is_ok_and(|v| v.trim() == "1"))
}

/// See [`RAW_VIEWS`]: where shaders translated now read the buffers they pick (0: in place).
pub fn raw_views() -> u32 {
    #[cfg(test)]
    if let Some(first) = RAW_VIEWS_HERE.get() {
        return first;
    }
    RAW_VIEWS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) struct Shader {
    pub m: Module,
    pub t: Types,
    pub pixel: bool,
    pub inputs: Vec<SigElement>,
    pub outputs: Vec<SigElement>,
    /// A mesh shader's per-primitive outputs.
    pub prims: Vec<SigElement>,
    /// A mesh shader (`threads` is its thread-group size).
    pub mesh: Option<Mesh>,
    /// A geometry shader (the rectangle stage, `rect.rs`); `pixel` is false.
    pub geometry: Option<Geometry>,
    /// Dwords of user data the shader reads (0: no user-data buffer).
    pub user_data: u32,
    /// Immediate samplers, bound as `s0..` in [`SAMPLER_SPACE`].
    pub samplers: u32,
    /// Bit n: immediate sampler n is a comparison sampler.
    pub cmp_samplers: u64,
    /// Root CBVs read, by root parameter index, with their handles.
    pub root_cbvs: Vec<(u8, V)>,
    /// Root SRVs (raw buffers) read, likewise.
    pub root_srvs: Vec<(u8, V)>,
    /// Root UAVs (raw buffers) read or written, likewise.
    pub root_uavs: Vec<(u8, V)>,
    /// Root `RaytracingAccelerationStructure` SRVs ([`SLOT_TLAS_BASE`]), likewise.
    pub root_tlas: Vec<(u8, V)>,
    pub flags: u64,
    /// Rasterizer-ordered views: every UAV handle this program makes is rasterizer ordered
    /// (`by_hash::ORDERED_VIEWS`).
    pub ordered_views: bool,
    /// Heap handles made with a non-uniform index.
    pub nonuniform_handles: u32,
    /// A compute shader with this thread-group size.
    pub threads: Option<[u32; 3]>,
    /// The wave size a compute shader requires (`WaveSize`).
    pub wave_size: Option<u32>,
    /// Thread-group shared memory, in dwords.
    pub lds_dwords: u32,
    /// Of those, the program's own (the first ones; ours follow).
    pub title_lds_dwords: u32,
    lds: Option<V>,
    main: V,
    pub entry: usize,
}

impl Shader {
    pub fn new(pixel: bool) -> Self {
        let mut m = Module::default();
        let void = m.void();
        let i1 = m.int(1);
        let i8 = m.int(8);
        let i32 = m.int(32);
        let f32 = m.float();
        let i8p = m.ptr(i8);
        let handle = m.named_struct("dx.types.Handle", vec![i8p]);
        let props = m.named_struct("dx.types.ResourceProperties", vec![i32, i32]);
        let bind = m.named_struct("dx.types.ResBind", vec![i32, i32, i32, i8]);
        let cbuf_ret = m.named_struct("dx.types.CBufRet.i32", vec![i32, i32, i32, i32]);
        let res_ret = m.named_struct("dx.types.ResRet.f32", vec![f32, f32, f32, f32, i32]);
        let main_ty = m.func_ty(void, vec![]);
        m.ptr(main_ty);
        let main = m.function("main", main_ty, None, true);
        let entry = m.new_block();
        Shader {
            m,
            t: Types {
                void,
                i1,
                i32,
                f32,
                handle,
                props,
                bind,
                cbuf_ret,
                res_ret,
            },
            pixel,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh: None,
            geometry: None,
            user_data: 0,
            samplers: 0,
            cmp_samplers: 0,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_tlas: Vec::new(),
            flags: 0,
            ordered_views: false,
            nonuniform_handles: 0,
            threads: None,
            wave_size: None,
            lds_dwords: 0,
            title_lds_dwords: 0,
            lds: None,
            main,
            entry,
        }
    }

    /// The thread-group shared memory: `[lds_dwords x i32]` in address
    /// space 3.
    pub fn lds(&mut self) -> V {
        if let Some(g) = self.lds {
            return g;
        }
        let arr = self.m.array(self.lds_dwords, self.t.i32);
        let g = self.m.global("lds", arr, 3);
        self.lds = Some(g);
        g
    }

    /// Calls `dx.op.<name>` (class and overload) with `opcode` and `args`.
    pub fn op(
        &mut self,
        block: usize,
        name: &str,
        attr: Attr,
        ret: Ty,
        opcode: u32,
        args: &[V],
    ) -> V {
        let f = if let Some(f) = self.m.existing_dx_op(name, ret, self.t.i32, args) {
            f
        } else {
            let mut params = Vec::with_capacity(1 + args.len());
            params.push(self.t.i32);
            params.extend(args.iter().map(|&a| self.m.type_of(a)));
            let fty = self.m.func_ty(ret, params);
            self.m.ptr(fty);
            self.m
                .function(&format!("dx.op.{name}"), fty, Some(attr), false)
        };
        let mut all = Vec::with_capacity(1 + args.len());
        all.push(self.m.i32(opcode));
        all.extend_from_slice(args);
        self.m.call(block, f, all)
    }

    /// The handle of the user-data constant buffer, made in the entry block.
    pub fn user_data_handle(&mut self) -> V {
        let bind = [
            self.m.i32(0),
            self.m.i32(0),
            self.m.i32(USER_DATA_SPACE),
            self.m.i8(2), // CBV
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let block = self.entry;
        let (i, f) = (self.m.i32(0), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        // The size is known in `finish`, which fixes this placeholder.
        self.annotate(block, h, 13, u32::MAX)
    }

    /// The handle of the root CBV of root parameter `slot`, made in the
    /// entry block.
    pub fn root_cbv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_cbvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(2)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 13, 65536);
        self.root_cbvs.push((slot, h));
        h
    }

    /// The handle of the root SRV (a raw buffer) of root parameter `slot`.
    pub fn root_srv_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_srvs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_srvs.push((slot, h));
        h
    }

    /// The handle of a root `RaytracingAccelerationStructure` SRV at `t<slot>`
    /// in [`ROOT_CBV_SPACE`], made in the entry block.
    pub fn root_tlas_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_tlas.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(0)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        // DXIL ResourceKind::RTAccelerationStructure = 16, props1 = 0.
        let h = self.annotate(block, h, 16, 0);
        self.root_tlas.push((slot, h));
        h
    }

    /// Allocates a DXR 1.1 `RayQuery` handle (`dx.op.allocateRayQuery`).
    pub fn allocate_ray_query(&mut self, block: usize, const_ray_flags: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f = self.m.i32(const_ray_flags);
        let i32t = self.t.i32;
        self.op(block, "allocateRayQuery", Attr::NoUnwind, i32t, rq_op::ALLOCATE, &[f])
    }

    /// Starts an inline ray traversal (`dx.op.rayQuery_TraceRayInline`).
    #[allow(clippy::too_many_arguments)]
    pub fn ray_query_trace_inline(
        &mut self,
        block: usize,
        rq: V,
        tlas: V,
        ray_flags: V,
        instance_mask: V,
        origin: [V; 3],
        tmin: V,
        dir: [V; 3],
        tmax: V,
    ) {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let void = self.t.void;
        self.op(
            block,
            "rayQuery_TraceRayInline",
            Attr::NoUnwind,
            void,
            rq_op::TRACE_INLINE,
            &[
                rq,
                tlas,
                ray_flags,
                instance_mask,
                origin[0],
                origin[1],
                origin[2],
                tmin,
                dir[0],
                dir[1],
                dir[2],
                tmax,
            ],
        );
    }

    /// Advances an inline ray query (`dx.op.rayQuery_Proceed.i1`); returns `i1`.
    pub fn ray_query_proceed(&mut self, block: usize, rq: V) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let i1t = self.t.i1;
        self.op(block, "rayQuery_Proceed.i1", Attr::NoUnwind, i1t, rq_op::PROCEED, &[rq])
    }

    /// Aborts traversal (`dx.op.rayQuery_Abort`).
    pub fn ray_query_abort(&mut self, block: usize, rq: V) {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let void = self.t.void;
        self.op(block, "rayQuery_Abort", Attr::NoUnwind, void, rq_op::ABORT, &[rq]);
    }

    /// Commits the current non-opaque triangle candidate (`dx.op.rayQuery_CommitNonOpaqueTriangleHit`).
    pub fn ray_query_commit_non_opaque(&mut self, block: usize, rq: V) {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let void = self.t.void;
        self.op(
            block,
            "rayQuery_CommitNonOpaqueTriangleHit",
            Attr::NoUnwind,
            void,
            rq_op::COMMIT_NON_OPAQUE_TRIANGLE,
            &[rq],
        );
    }

    /// Scalar `i32` state getter (`dx.op.rayQuery_StateScalar.i32`).
    pub fn ray_query_state_i32(&mut self, block: usize, rq: V, opcode: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let i32t = self.t.i32;
        self.op(block, "rayQuery_StateScalar.i32", Attr::ReadOnly, i32t, opcode, &[rq])
    }

    /// Scalar `i1` state getter (`dx.op.rayQuery_StateScalar.i1`).
    pub fn ray_query_state_i1(&mut self, block: usize, rq: V, opcode: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let i1t = self.t.i1;
        self.op(block, "rayQuery_StateScalar.i1", Attr::ReadOnly, i1t, opcode, &[rq])
    }

    /// Scalar `f32` state getter (`dx.op.rayQuery_StateScalar.f32`).
    pub fn ray_query_state_f32(&mut self, block: usize, rq: V, opcode: u32) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f32t = self.t.f32;
        self.op(block, "rayQuery_StateScalar.f32", Attr::ReadOnly, f32t, opcode, &[rq])
    }

    /// Vector `f32` component state getter (`dx.op.rayQuery_StateVector.f32`).
    pub fn ray_query_state_vec_f32(&mut self, block: usize, rq: V, opcode: u32, comp: u8) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f32t = self.t.f32;
        let c = self.m.i8(comp);
        self.op(block, "rayQuery_StateVector.f32", Attr::ReadOnly, f32t, opcode, &[rq, c])
    }

    /// Matrix `f32` (3x4) element state getter (`dx.op.rayQuery_StateMatrix.f32`).
    pub fn ray_query_state_matrix_f32(
        &mut self,
        block: usize,
        rq: V,
        opcode: u32,
        row: u8,
        col: u8,
    ) -> V {
        self.flags |= flags::RAYTRACING_TIER_1_1;
        let f32t = self.t.f32;
        let r = self.m.i32(u32::from(row));
        let c = self.m.i8(col);
        self.op(block, "rayQuery_StateMatrix.f32", Attr::ReadOnly, f32t, opcode, &[rq, r, c])
    }

    /// The handle of the root UAV (a raw buffer) of root parameter `slot`:
    /// `u<slot>` in [`ROOT_CBV_SPACE`].
    pub fn root_uav_handle(&mut self, slot: u8) -> V {
        if let Some(&(_, h)) = self.root_uavs.iter().find(|r| r.0 == slot) {
            return h;
        }
        let r = self.m.i32(u32::from(slot));
        let bind = [r, r, self.m.i32(ROOT_CBV_SPACE), self.m.i8(1)];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let f = self.m.bool(false);
        let block = self.entry;
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, r, f],
        );
        let h = self.annotate(block, h, 11 | 0x1000, 0);
        self.flags |= flags::RAW_BUFFERS;
        self.root_uavs.push((slot, h));
        h
    }

    /// The handle of immediate sampler `n` (a comparison sampler when its
    /// bit in `cmp_samplers` is set).
    pub fn sampler_handle(&mut self, block: usize, n: u32) -> V {
        let bind = [
            self.m.i32(n),
            self.m.i32(n),
            self.m.i32(SAMPLER_SPACE),
            self.m.i8(3), // sampler
        ];
        let bind = self.m.aggregate(self.t.bind, &bind);
        let (i, f) = (self.m.i32(n), self.m.bool(false));
        let h = self.op(
            block,
            "createHandleFromBinding",
            Attr::ReadNone,
            self.t.handle,
            217,
            &[bind, i, f],
        );
        let cmp = if self.cmp_samplers >> n & 1 != 0 {
            0x8000
        } else {
            0
        };
        self.annotate(block, h, 14 | cmp, 0)
    }

    pub fn annotate(&mut self, block: usize, h: V, props0: u32, props1: u32) -> V {
        let p = [self.m.i32(props0), self.m.i32(props1)];
        let p = self.m.aggregate(self.t.props, &p);
        self.op(
            block,
            "annotateHandle",
            Attr::ReadNone,
            self.t.handle,
            216,
            &[h, p],
        )
    }

    /// A descriptor heap handle, annotated with `props`; `nonuniform` when
    /// the index may differ between lanes (`NonUniformResourceIndex`).
    pub fn heap_handle(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
    ) -> V {
        self.heap_handle_at(block, index, sampler, nonuniform, props, false)
    }

    /// [`Shader::heap_handle`]; `bounded`: the index is inside the host's heap already
    /// ([`raw_views`]).
    pub fn heap_handle_at(
        &mut self,
        block: usize,
        index: V,
        sampler: bool,
        nonuniform: bool,
        props: (u32, u32),
        bounded: bool,
    ) -> V {
        let remap_mode = if !sampler && !bounded {
            view_remap_mode()
        } else {
            ViewRemapMode::Off
        };
        let index = match remap_mode {
            ViewRemapMode::TableV3 => {
                let max_slot = self.m.i32(SLOT_STRIDES_COUNT - 1);
                let i32t = self.t.i32;
                let clamped = self.op(
                    block,
                    "binary.i32",
                    Attr::ReadNone,
                    i32t,
                    40,
                    &[index, max_slot],
                );
                self.m.tag(clamped, super::bitcode::Tag::Clamp);
                let two = self.m.i32(2);
                let byte = self.m.bin(block, super::bitcode::Bin::Shl, clamped, two);
                let remap_h = self.root_srv_handle(SLOT_VIEW_REMAP);
                let (undef_i32, mask_1_i8, align_4_i32) =
                    (self.m.undef(i32t), self.m.i8(1), self.m.i32(4));
                let load = self.op(
                    block,
                    "rawBufferLoad.f32",
                    Attr::ReadOnly,
                    self.t.res_ret,
                    139,
                    &[remap_h, byte, undef_i32, mask_1_i8, align_4_i32],
                );
                let f = self.m.extract(block, load, 0);
                self.m.cast(block, super::bitcode::Cast::Bitcast, f, i32t)
            }
            ViewRemapMode::Tail => {
                use super::bitcode::{Bin, pred};
                let limit = VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
                let null_slot = if limit == 0 {
                    TAIL_REMAP_NULL_SLOT
                } else {
                    limit
                };
                let i32t = self.t.i32;
                let k_lo = self.m.i32(TAIL_REMAP_LOWER_END);
                let k_hi = self.m.i32(TAIL_REMAP_UPPER_START);
                let k_shift = self.m.i32(TAIL_REMAP_SHIFT);
                let k_null = self.m.i32(null_slot);
                let lo_ok = self.m.cmp(block, pred::IULT, index, k_lo);
                let hi_ok = self.m.cmp(block, pred::IUGE, index, k_hi);
                let shifted = self.m.bin(block, Bin::Sub, index, k_shift);
                let hi_clamped = self.op(
                    block,
                    "binary.i32",
                    Attr::ReadNone,
                    i32t,
                    40,
                    &[shifted, k_null],
                );
                self.m.tag(hi_clamped, super::bitcode::Tag::Clamp);
                let hi_or_null = self.m.select(block, hi_ok, hi_clamped, k_null);
                self.m.select(block, lo_ok, index, hi_or_null)
            }
            ViewRemapMode::TailRing => {
                use super::bitcode::{Bin, pred};
                let limit = VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed);
                let null_slot = if limit == 0 {
                    TAIL_REMAP_NULL_SLOT
                } else {
                    limit
                };
                let i32t = self.t.i32;
                let k_lo = self.m.i32(TAIL_REMAP_LOWER_END);
                let k_up_start = self.m.i32(TAIL_REMAP_UPPER_START);
                let k_up_end = self.m.i32(TAIL_REMAP_UPPER_END);
                let k_up_shift = self.m.i32(TAIL_REMAP_SHIFT);
                let k_ring_phys = self.m.i32(TAIL_RING_PHYS_START);
                let k_ring_mask = self.m.i32(TAIL_RING_MASK);
                let k_dyn_shift = self.m.i32(TAIL_RING_DYN_SHIFT);
                let k_null = self.m.i32(null_slot);

                let lo_ok = self.m.cmp(block, pred::IULT, index, k_lo);
                let mid_ok = self.m.cmp(block, pred::IULT, index, k_up_start);
                let up_ok = self.m.cmp(block, pred::IULT, index, k_up_end);

                // Middle ring: 745,472 + ((index - 737,280) & 0xFFFF)
                let mid_rel = self.m.bin(block, Bin::Sub, index, k_lo);
                let mid_wrap = self.m.bin(block, Bin::And, mid_rel, k_ring_mask);
                let mid_phys = self.m.bin(block, Bin::Add, k_ring_phys, mid_wrap);

                // Upper persistent: index - 499,712 -> [737,280 .. 745,472)
                let up_phys = self.m.bin(block, Bin::Sub, index, k_up_shift);

                // Dynamic slots: umin(index - 434,176, null_slot) -> [811,008 .. 999,999]
                let dyn_raw = self.m.bin(block, Bin::Sub, index, k_dyn_shift);
                let dyn_clamped = self.op(
                    block,
                    "binary.i32",
                    Attr::ReadNone,
                    i32t,
                    40,
                    &[dyn_raw, k_null],
                );
                self.m.tag(dyn_clamped, super::bitcode::Tag::Clamp);

                let up_or_dyn = self.m.select(block, up_ok, up_phys, dyn_clamped);
                let mid_or_rest = self.m.select(block, mid_ok, mid_phys, up_or_dyn);
                self.m.select(block, lo_ok, index, mid_or_rest)
            }
            ViewRemapMode::Off => {
                // a view index past the host heap (`set_view_heap_limit`) reads its null slot instead
                // (the raw twins of buffer views lie past it: such an index comes bounded)
                let limit = if bounded {
                    0
                } else {
                    VIEW_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
                };
                // (as `dx.op.binary` UMin: a compare and select emitted here made the bitcode invalid)
                if !sampler && limit != 0 {
                    let null = self.m.i32(limit);
                    let i32t = self.t.i32;
                    let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, null]);
                    self.m.tag(v, super::bitcode::Tag::Clamp);
                    v
                } else if sampler {
                    // A sampler heap has at most 2,048 samplers on any host: an
                    // index past that (a number read from memory the host has not
                    // got yet) stays inside the largest heap there is.
                    // shortcut: not the bound heap's own count, which a title
                    // heap smaller than 2,048 would need.
                    let last = self.m.i32(2047);
                    let i32t = self.t.i32;
                    let v = self.op(block, "binary.i32", Attr::ReadNone, i32t, 40, &[index, last]);
                    self.m.tag(v, super::bitcode::Tag::Clamp);
                    v
                } else {
                    index
                }
            }
        };
        self.flags |= if sampler {
            flags::SAMPLER_HEAP
        } else {
            flags::RESOURCE_HEAP
        };
        self.nonuniform_handles += u32::from(nonuniform);
        let (s, n) = (self.m.bool(sampler), self.m.bool(nonuniform));
        let h = self.op(
            block,
            "createHandleFromHeap",
            Attr::ReadNone,
            self.t.handle,
            218,
            &[index, s, n],
        );
        // a UAV (bit 12) of a program of ordered views: rasterizer ordered (bit 13)
        let props0 = if self.ordered_views && props.0 & 0x1000 != 0 {
            self.flags |= flags::ROVS;
            props.0 | 0x2000
        } else {
            props.0
        };
        self.annotate(block, h, props0, props.1)
    }

    /// The finished container.
    pub fn finish(mut self) -> Vec<u8> {
        if self.pixel {
            // Reading a per-vertex value with attributeAtVertex needs a
            // constant input, even when the source declaration was smooth.
            // D3D requires all components packed into the same register to
            // share a mode, including the ones the shader never reads.
            for index in 0..self.inputs.len() {
                let unused = &self.inputs[index];
                if unused.kind != 0 || unused.usage != 0 || unused.row.is_none() {
                    continue;
                }
                let mut modes = self.inputs.iter()
                    .filter(|e| e.row == unused.row && e.usage != 0)
                    .map(|e| e.interp);
                if let Some(mode) = modes.next()
                    && (mode == 1 || unused.comp == 9)
                    && modes.all(|other| other == mode)
                {
                    self.inputs[index].interp = mode;
                }
            }
        }
        let ud_size = (self.user_data * 4).next_multiple_of(16);
        self.fix_user_data_size(ud_size);
        // The clean-up, before anything is declared about the code: a
        // feature whose last use it removed must not be declared (the
        // validator compares the flags with what the code uses).
        let passes = super::shader_opt() & super::bitcode::opt::MODULE;
        if passes != 0 {
            self.m.optimise(passes);
            let used = self.m.usage();
            for (flag, used) in [
                (flags::ROVS, used.rovs),
                (flags::WAVE_OPS, used.wave_ops),
                (flags::INT64, used.int64),
                (flags::TYPED_UAV_LOADS, used.typed_uav_loads),
                (flags::RESOURCE_HEAP, used.heap_views),
                (flags::SAMPLER_HEAP, used.heap_samplers),
                (flags::ATOMIC_TYPED64 | flags::ATOMIC_HEAP64, used.atomic64),
                (flags::RAYTRACING_TIER_1_1, used.raytracing_tier_1_1),
            ] {
                if !used {
                    self.flags &= !flag;
                }
            }
        }
        // Unordered views outside pixel and compute programs (memory by
        // address), as DXC counts them: ranges declared below, not views
        // picked from the heap (VIctory a1a2077a).
        let compute = self.threads.is_some() && self.mesh.is_none() && self.geometry.is_none();
        if !self.root_uavs.is_empty() && !self.pixel && !compute {
            self.flags |= flags::UAVS_EVERY_STAGE;
        }
        let mut resources = None;
        let mut bindings = Vec::new();
        let i32c = |s: &mut Self, v: u32| {
            let c = s.m.i32(v);
            s.m.md_value(c)
        };
        if self.user_data > 0
            || self.samplers > 0
            || !self.root_cbvs.is_empty()
            || !self.root_srvs.is_empty()
            || !self.root_tlas.is_empty()
            || !self.root_uavs.is_empty()
        {
            let empty = self.m.md_str("");
            let mut cbvs = None;
            let mut cbv_list = Vec::new();
            if self.user_data > 0 {
                let arr = self.m.array(self.user_data.next_multiple_of(4), self.t.i32);
                let ty = self.m.named_struct("UserData", vec![arr]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let ops = vec![
                    Some(i32c(&mut self, 0)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, USER_DATA_SPACE)),
                    Some(i32c(&mut self, 0)),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, ud_size)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: USER_DATA_SPACE,
                    register: 0,
                    dxil_kind: 13,
                });
            }
            let blob = self.m.array(16384, self.t.i32);
            let ty = self.m.named_struct("RootCbv", vec![blob]);
            let p = self.m.ptr(ty);
            let u = self.m.undef(p);
            for (slot, _) in self.root_cbvs.clone() {
                let ops = vec![
                    Some(i32c(&mut self, cbv_list.len() as u32)),
                    Some(self.m.md_value(u)),
                    Some(empty),
                    Some(i32c(&mut self, ROOT_CBV_SPACE)),
                    Some(i32c(&mut self, u32::from(slot))),
                    Some(i32c(&mut self, 1)),
                    Some(i32c(&mut self, 65536)),
                    None,
                ];
                cbv_list.push(Some(self.m.md_node(ops)));
                bindings.push(Binding {
                    kind: 2,
                    space: ROOT_CBV_SPACE,
                    register: u32::from(slot),
                    dxil_kind: 13,
                });
            }
            if !cbv_list.is_empty() {
                cbvs = Some(self.m.md_node(cbv_list));
            }
            let mut srvs = None;
            let mut list = Vec::new();
            if !self.root_srvs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.ByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                for (n, (slot, _)) in self.root_srvs.clone().into_iter().enumerate() {
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(i32c(&mut self, 0)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 4,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 11,
                    });
                }
            }
            if !self.root_tlas.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.RaytracingAccelerationStructure", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                // Extra tag 0 (ElementType) = 4 (I32), as DXC writes it.
                let e0 = Some(i32c(&mut self, 0));
                let e4 = Some(i32c(&mut self, 4));
                let elem_ty = self.m.md_node(vec![e0, e4]);
                for (slot, _) in self.root_tlas.clone() {
                    let id = list.len() as u32;
                    let ops = vec![
                        Some(i32c(&mut self, id)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 16)),
                        Some(i32c(&mut self, 0)),
                        Some(elem_ty),
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 4,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 16,
                    });
                }
            }
            if !list.is_empty() {
                srvs = Some(self.m.md_node(list));
            }
            let mut uavs = None;
            if !self.root_uavs.is_empty() {
                let ty = self
                    .m
                    .named_struct("struct.RWByteAddressBuffer", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let no = self.m.bool(false);
                let no = self.m.md_value(no);
                let mut list = Vec::new();
                for (n, (slot, _)) in self.root_uavs.clone().into_iter().enumerate() {
                    // Id, variable, name, space, lower bound, range size,
                    // shape (11: raw buffer), globally coherent, counter,
                    // rasterizer ordered, no extra properties.
                    let ops = vec![
                        Some(i32c(&mut self, n as u32)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, ROOT_CBV_SPACE)),
                        Some(i32c(&mut self, u32::from(slot))),
                        Some(i32c(&mut self, 1)),
                        Some(i32c(&mut self, 11)),
                        Some(no),
                        Some(no),
                        Some(no),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 7,
                        space: ROOT_CBV_SPACE,
                        register: u32::from(slot),
                        dxil_kind: 11,
                    });
                }
                uavs = Some(self.m.md_node(list));
            }
            let mut samplers = None;
            if self.samplers > 0 {
                let ty = self.m.named_struct("struct.SamplerState", vec![self.t.i32]);
                let p = self.m.ptr(ty);
                let u = self.m.undef(p);
                let mut list = Vec::new();
                for n in 0..self.samplers {
                    let kind = (self.cmp_samplers >> n & 1) as u32;
                    let ops = vec![
                        Some(i32c(&mut self, n)),
                        Some(self.m.md_value(u)),
                        Some(empty),
                        Some(i32c(&mut self, SAMPLER_SPACE)),
                        Some(i32c(&mut self, n)),
                        Some(i32c(&mut self, 1)),
                        // Sampler kind: 1 comparison.
                        Some(i32c(&mut self, kind)),
                        None,
                    ];
                    list.push(Some(self.m.md_node(ops)));
                    bindings.push(Binding {
                        kind: 1,
                        space: SAMPLER_SPACE,
                        register: n,
                        dxil_kind: 14,
                    });
                }
                samplers = Some(self.m.md_node(list));
            }
            resources = Some(self.m.md_node(vec![srvs, uavs, cbvs, samplers]));
            // PSV0 lists them as the module does: CBVs, samplers, SRVs, UAVs.
            bindings.sort_by_key(|b| match b.kind {
                2 => 0,
                1 => 1,
                7 => 3,
                _ => 2,
            });
        }
        if let Some(r) = resources {
            self.m.named_md("dx.resources", vec![r]);
        }

        let graphics = self.threads.is_none() || self.mesh.is_some();
        if graphics {
            // shortcut: every output is declared to depend on every input; the
            // exact sets need a dependence pass. Drivers read this state.
            let scalars = |els: &[SigElement]| {
                els.iter()
                    .filter_map(|e| e.row.map(|r| r * 4 + u32::from(e.col + e.cols)))
                    .max()
                    .unwrap_or(0)
            };
            let (ni, no) = (scalars(&self.inputs), scalars(&self.outputs));
            let mut view = vec![ni, no];
            // Mesh shaders have no inputs: then the primitive outputs' count.
            if self.mesh.is_some() {
                view.push(scalars(&self.prims));
            }
            for _ in 0..ni {
                for k in 0..no.div_ceil(32) {
                    let bits = (no - 32 * k).min(32);
                    view.push(if bits == 32 {
                        u32::MAX
                    } else {
                        (1 << bits) - 1
                    });
                }
            }
            // A geometry shader lists four streams: the other three have
            // no outputs.
            if self.geometry.is_some() {
                view.extend([0, 0, 0]);
            }
            let arr = self.m.array(view.len() as u32, self.t.i32);
            let elems: Vec<V> = view.iter().map(|&v| self.m.i32(v)).collect();
            let arr = self.m.aggregate(arr, &elems);
            let arr = self.m.md_value(arr);
            let view_node = self.m.md_node(vec![Some(arr)]);
            self.m.named_md("dx.viewIdState", vec![view_node]);
        }

        // DXIL requires every signature element packed into the same row to
        // share one interpolation mode. Integer / SV_IsFrontFace elements must
        // stay constant (1); otherwise a read element's mode wins over unread
        // siblings in the same row.
        if self.pixel {
            reconcile_row_interp(&mut self.inputs);
        } else if graphics {
            reconcile_row_interp(&mut self.outputs);
        }

        let sigs = if graphics {
            let ins = self.signature_md(self.inputs.clone());
            let outs = self.signature_md(self.outputs.clone());
            let prims = self.signature_md(self.prims.clone());
            Some(self.m.md_node(vec![ins, outs, prims]))
        } else {
            None
        };
        // A pixel shader with an SV_StencilRef output (as DXC collects it).
        if self.pixel && self.outputs.iter().any(|o| o.kind == 20) {
            self.flags |= flags::STENCIL_REF;
        }
        // Entry properties: shader flags (tag 0), geometry state (1),
        // thread-group size (4), wave size (11).
        let mut props = Vec::new();
        if self.flags != 0 {
            props.push(i32c(&mut self, 0));
            let i64t = self.m.int(64);
            let f = self.m.int_const(i64t, self.flags as i64);
            props.push(self.m.md_value(f));
        }
        if let Some(g) = self.geometry {
            // Input primitive (3: triangles), maximum vertices, stream
            // mask, output topology (5: triangle strips), instances.
            props.push(i32c(&mut self, 1));
            let state = [3, g.max_vertices, 1, 5, 1].map(|n| Some(i32c(&mut self, n)));
            props.push(self.m.md_node(state.to_vec()));
        }
        if let Some(threads) = self.threads {
            let t = threads.map(|n| Some(i32c(&mut self, n)));
            let t = self.m.md_node(t.to_vec());
            match self.mesh {
                // Mesh state (tag 9): threads, maximum vertices and
                // primitives, topology, payload bytes.
                Some(mesh) => {
                    props.push(i32c(&mut self, 9));
                    let state = [
                        mesh.max_vertices,
                        mesh.max_primitives,
                        mesh.topology.into(),
                        0,
                    ]
                    .map(|n| Some(i32c(&mut self, n)));
                    let mut node = vec![Some(t)];
                    node.extend(state);
                    props.push(self.m.md_node(node));
                }
                None => {
                    props.push(i32c(&mut self, 4));
                    props.push(t);
                }
            }
        }
        if let Some(n) = self.wave_size {
            props.push(i32c(&mut self, 11));
            let n = Some(i32c(&mut self, n));
            props.push(self.m.md_node(vec![n]));
        }
        let props =
            (!props.is_empty()).then(|| self.m.md_node(props.into_iter().map(Some).collect()));
        let main = self.m.md_value(self.main);
        let name = self.m.md_str("main");
        let entry = self
            .m
            .md_node(vec![Some(main), Some(name), sigs, resources, props]);

        let ident = self.m.md_str("victory");
        let ident = self.m.md_node(vec![Some(ident)]);
        self.m.named_md("llvm.ident", vec![ident]);
        let one = i32c(&mut self, 1);
        let six = i32c(&mut self, 6);
        let version = self.m.md_node(vec![Some(one), Some(six)]);
        self.m.named_md("dx.version", vec![version]);
        self.m.named_md("dx.valver", vec![version]);
        // Program kinds: 0 pixel, 1 vertex, 2 geometry, 5 compute, 13 mesh.
        let (name, kind) = match (self.threads, self.pixel) {
            _ if self.mesh.is_some() => ("ms", 13u32),
            _ if self.geometry.is_some() => ("gs", 2),
            (Some(_), _) => ("cs", 5u32),
            (None, true) => ("ps", 0),
            (None, false) => ("vs", 1),
        };
        let name = self.m.md_str(name);
        let sm = self.m.md_node(vec![Some(name), Some(six), Some(six)]);
        self.m.named_md("dx.shaderModel", vec![sm]);
        self.m.named_md("dx.entryPoints", vec![entry]);

        self.m.single_latches();
        let bitcode = self.m.write();
        super::bitcode::census::note(&self.m, &bitcode);
        let mut dxil = Vec::with_capacity(24 + bitcode.len());
        dxil.extend((kind << 16 | 0x66).to_le_bytes());
        dxil.extend((((24 + bitcode.len()) / 4) as u32).to_le_bytes());
        dxil.extend(b"DXIL");
        dxil.extend(0x106u32.to_le_bytes());
        dxil.extend(16u32.to_le_bytes());
        dxil.extend((bitcode.len() as u32).to_le_bytes());
        dxil.extend(&bitcode);

        let mut features = 0u64;
        if self.flags & flags::DOUBLES != 0 {
            features |= 0x1;
        }
        if self.flags & flags::UAVS_EVERY_STAGE != 0 {
            features |= 0x4;
        }
        if self.flags & flags::STENCIL_REF != 0 {
            features |= 0x200;
        }
        if self.flags & flags::TYPED_UAV_LOADS != 0 {
            features |= 0x800;
        }
        if self.flags & flags::ROVS != 0 {
            features |= 0x1000;
        }
        if self.flags & flags::WAVE_OPS != 0 {
            features |= 0x4000;
        }
        if self.flags & flags::INT64 != 0 {
            features |= 0x8000;
        }
        if self.flags & flags::BARYCENTRICS != 0 {
            features |= 0x2_0000;
        }
        if self.flags & flags::RAYTRACING_TIER_1_1 != 0 {
            features |= 0x10_0000;
        }
        if self.flags & flags::RESOURCE_HEAP != 0 {
            features |= 0x200_0000;
        }
        if self.flags & flags::SAMPLER_HEAP != 0 {
            features |= 0x400_0000;
        }
        if self.flags & flags::ATOMIC_TYPED64 != 0 {
            features |= 0x40_0000;
        }
        if self.flags & flags::ATOMIC_HEAP64 != 0 {
            features |= 0x1000_0000;
        }
        let sfi0 = features.to_le_bytes();
        let isg1 = container::signature(&self.inputs, true);
        let osg1 = container::signature(&self.outputs, false);
        let flag = if self.pixel {
            self.outputs.iter().any(|o| (17..=19).contains(&o.kind))
        } else {
            self.outputs.iter().any(|o| o.kind == 3)
        };
        let psv0 = container::psv(&Psv {
            stage: kind as u8,
            flag: flag && self.threads.is_none(),
            inputs: &self.inputs,
            outputs: &self.outputs,
            prims: &self.prims,
            mesh: self.mesh.map(|m| (m, self.lds_dwords * 4)),
            geometry: self.geometry.map(|g| g.max_vertices),
            bindings: &bindings,
            threads: self.threads.unwrap_or_default(),
            wave_size: self.wave_size,
        });
        let hash = [0u8; 20];
        let psg1 = container::signature(&self.prims, false);
        let mut parts: Vec<(&[u8; 4], &[u8])> =
            vec![(b"SFI0", &sfi0), (b"ISG1", &isg1), (b"OSG1", &osg1)];
        if self.mesh.is_some() {
            parts.push((b"PSG1", &psg1));
        }
        parts.extend([(b"PSV0", &psv0[..]), (b"HASH", &hash), (b"DXIL", &dxil)]);
        container::build(&parts)
    }

    /// The user-data buffer's annotation carries its size, known only now.
    fn fix_user_data_size(&mut self, size: u32) {
        let old = [self.m.i32(13), self.m.i32(u32::MAX)];
        let old = self.m.aggregate(self.t.props, &old);
        let new = [self.m.i32(13), self.m.i32(size)];
        let new = self.m.aggregate(self.t.props, &new);
        self.m.replace_const(old, new);
    }

    fn signature_md(&mut self, elements: Vec<SigElement>) -> Option<Md> {
        if elements.is_empty() {
            return None;
        }
        let mut list = Vec::new();
        for (id, e) in elements.iter().enumerate() {
            let c32 = |s: &mut Self, v: u32| {
                let c = s.m.i32(v);
                Some(s.m.md_value(c))
            };
            let c8 = |s: &mut Self, v: u8| {
                let c = s.m.i8(v);
                Some(s.m.md_value(c))
            };
            let idx = c32(self, e.index);
            let indices = Some(self.m.md_node(vec![idx]));
            let usage = if e.usage != 0 {
                let (tag, mask) = (c32(self, 3), c32(self, u32::from(e.usage)));
                Some(self.m.md_node(vec![tag, mask]))
            } else {
                None
            };
            let ops = vec![
                c32(self, id as u32),
                Some(self.m.md_str(&e.name)),
                c8(self, e.comp),
                c8(self, e.kind),
                indices,
                c8(self, e.interp),
                c32(self, 1),
                c8(self, e.cols),
                c32(self, e.row.unwrap_or(u32::MAX)),
                c8(self, if e.row.is_some() { e.col } else { u8::MAX }),
                usage,
            ];
            list.push(Some(self.m.md_node(ops)));
        }
        Some(self.m.md_node(list))
    }
}

/// Ensures elements sharing a signature row declare one DXIL interpolation
/// mode. Any integer or `SV_IsFrontFace` element forces the row to `constant`
/// (`1`); otherwise, a used element's mode overrides unread siblings.
fn reconcile_row_interp(elems: &mut [SigElement]) {
    let mut row_mode: std::collections::HashMap<u32, (bool, Option<u8>)> =
        std::collections::HashMap::new();
    for e in elems.iter() {
        let Some(row) = e.row else { continue };
        if e.interp == 0 {
            continue;
        }
        let entry = row_mode.entry(row).or_insert((false, None));
        if e.kind == 13 || e.comp != 9 {
            entry.0 = true;
        } else if e.usage != 0 && entry.1.is_none() {
            entry.1 = Some(e.interp);
        }
    }
    for e in elems.iter_mut() {
        let Some(row) = e.row else { continue };
        if e.interp == 0 {
            continue;
        }
        if let Some(&(force_const, used_mode)) = row_mode.get(&row) {
            if force_const {
                e.interp = 1;
            } else if e.usage == 0
                && let Some(m) = used_mode
            {
                e.interp = m;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn elem(name: &str, kind: u8, comp: u8, interp: u8, row: u32, col: u8, usage: u8) -> SigElement {
        SigElement {
            name: name.into(),
            index: 0,
            kind,
            comp,
            interp,
            row: Some(row),
            col,
            cols: 1,
            usage,
            half: false,
        }
    }

    #[test]
    fn reconcile_row_interp_matches_constant_and_used_siblings() {
        let mut elems = vec![
            elem("TEXCOORD", 0, 9, 2, 7, 0, 0),
            elem("SV_IsFrontFace", 13, 5, 1, 7, 1, 1),
            elem("TEXCOORD", 0, 9, 2, 8, 0, 0),
            elem("TEXCOORD", 0, 9, 3, 8, 1, 1),
        ];
        reconcile_row_interp(&mut elems);
        assert_eq!(elems[0].interp, 1);
        assert_eq!(elems[1].interp, 1);
        assert_eq!(elems[2].interp, 3);
        assert_eq!(elems[3].interp, 3);
    }

    #[test]
    fn heap_handle_at_remaps_unbound_views_via_t248_and_leaves_samplers_and_twins_alone() {
        struct Reset(Option<ViewRemapMode>);
        impl Drop for Reset {
            fn drop(&mut self) {
                VIEW_REMAP_MODE_HERE.set(self.0);
            }
        }
        let _reset = Reset(VIEW_REMAP_MODE_HERE.replace(Some(ViewRemapMode::TableV3)));

        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let idx = s.m.i32(900_000);
        // Sampler and bounded twin handles must NOT touch `SLOT_VIEW_REMAP`.
        let _samp = s.heap_handle_at(entry, idx, true, false, (14, 0), false);
        let _twin = s.heap_handle_at(entry, idx, false, false, (11, 0), true);
        assert!(
            !s.root_srvs.iter().any(|&(slot, _)| slot == SLOT_VIEW_REMAP),
            "sampler and bounded twin handles must not emit SLOT_VIEW_REMAP"
        );

        // Unbounded view handle emits `SLOT_VIEW_REMAP` (`t248`) once and loads a dword.
        let view_h = s.heap_handle_at(entry, idx, false, false, (11 | 0x1000, 0), false);
        let view_h2 = s.heap_handle_at(entry, idx, false, false, (11, 0), false);
        assert_eq!(
            s.root_srvs.iter().filter(|&&(slot, _)| slot == SLOT_VIEW_REMAP).count(),
            1,
            "SLOT_VIEW_REMAP root SRV must be declared once"
        );
        // Keep both handles live so DCE does not strip them before DXIL validation.
        let (z, u, mask, align) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
        let loaded = s.op(
            entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s.t.res_ret,
            139,
            &[view_h2, z, u, mask, align],
        );
        let val = s.m.extract(entry, loaded, 0);
        let uf = s.m.undef(s.t.f32);
        let _ = s.op(
            entry,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[view_h, z, u, val, uf, uf, uf, mask, align],
        );
        s.m.terminate(entry, super::super::bitcode::Term::Ret);
        let mut dxil = s.finish();
        #[cfg(windows)]
        if let Ok(mut validator) = super::super::validator::Validator::load(None) {
            validator.validate(&mut dxil).expect("remapped view-heap DXIL must validate");
        }
    }

    #[test]
    fn tail_remap_validates_dxil_without_t248_and_maps_exact_boundaries() {
        assert_eq!(tail_remap_slot(0), 0);
        assert_eq!(tail_remap_slot(737_279), 737_279);
        assert_eq!(tail_remap_slot(737_280), 999_999);
        assert_eq!(tail_remap_slot(999_999), 999_999);
        assert_eq!(tail_remap_slot(1_236_991), 999_999);
        assert_eq!(tail_remap_slot(1_236_992), 737_280);
        assert_eq!(tail_remap_slot(1_241_085), 741_373);
        assert_eq!(tail_remap_slot(1_245_183), 745_471);
        assert_eq!(tail_remap_slot(1_245_184), 745_472);
        assert_eq!(tail_remap_slot(1_499_710), 999_998);
        assert_eq!(tail_remap_slot(1_499_711), 999_999);
        assert_eq!(tail_remap_slot(u32::MAX), 999_999);

        struct Reset(Option<ViewRemapMode>);
        impl Drop for Reset {
            fn drop(&mut self) {
                VIEW_REMAP_MODE_HERE.set(self.0);
            }
        }
        let _reset = Reset(VIEW_REMAP_MODE_HERE.replace(Some(ViewRemapMode::Tail)));

        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let ub = s.user_data_handle();
        let row0 = s.m.i32(0);
        let cb = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[ub, row0]);
        let dyn_idx = s.m.extract(entry, cb, 0);
        s.user_data = 4;

        let view_uav = s.heap_handle_at(entry, dyn_idx, false, false, (11 | 0x1000, 0), false);
        let const_upper = s.m.i32(1_245_183);
        let view_srv = s.heap_handle_at(entry, const_upper, false, false, (11, 0), false);
        assert!(
            !s.root_srvs.iter().any(|&(slot, _)| slot == SLOT_VIEW_REMAP),
            "Tail remap must never declare SLOT_VIEW_REMAP (t248)"
        );
        // Verify DXIL SSA evaluation matches `tail_remap_slot` for every region.
        let heap_args: Vec<Vec<V>> = s
            .m
            .call_args("dx.op.createHandleFromHeap")
            .map(|a| a.to_vec())
            .collect();
        assert_eq!(heap_args.len(), 2);
        for &(input, expected) in &[
            (0u32, 0u32),
            (737_279, 737_279),
            (737_280, 999_999),
            (1_000_000, 999_999),
            (1_236_991, 999_999),
            (1_236_992, 737_280),
            (1_245_183, 745_471),
            (1_245_184, 745_472),
            (1_499_710, 999_998),
            (1_499_711, 999_999),
            (u32::MAX, 999_999),
        ] {
            assert_eq!(
                s.m.address_value(heap_args[0][1], &[input]),
                Some(expected),
                "mismatch for input {input}"
            );
        }

        let (z, u, mask, align) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
        let loaded = s.op(
            entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s.t.res_ret,
            139,
            &[view_srv, z, u, mask, align],
        );
        let val = s.m.extract(entry, loaded, 0);
        let uf = s.m.undef(s.t.f32);
        let _ = s.op(
            entry,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[view_uav, z, u, val, uf, uf, uf, mask, align],
        );
        s.m.terminate(entry, super::super::bitcode::Term::Ret);
        let mut dxil = s.finish();
        #[cfg(windows)]
        if let Ok(mut validator) = super::super::validator::Validator::load(None) {
            validator.validate(&mut dxil).expect("Tail-remapped view-heap DXIL must validate");
        }
    }

    #[test]
    fn tail_ring_remap_validates_dxil_and_maps_middle_ring_without_null_gap() {
        assert_eq!(tail_ring_remap_slot(0), 0);
        assert_eq!(tail_ring_remap_slot(737_279), 737_279);
        // Middle ring maps into [745,472 .. 811,008) with 65,536-slot wrap instead of NULL 999,999!
        assert_eq!(tail_ring_remap_slot(737_280), 745_472);
        assert_eq!(tail_ring_remap_slot(737_280 + 65_535), 811_007);
        assert_eq!(tail_ring_remap_slot(737_280 + 65_536), 745_472);
        assert_eq!(tail_ring_remap_slot(1_236_991), 745_472 + ((1_236_991 - 737_280) & 0xFFFF));
        // Upper persistent maps identically to [737,280 .. 745,472).
        assert_eq!(tail_ring_remap_slot(1_236_992), 737_280);
        assert_eq!(tail_ring_remap_slot(1_245_183), 745_471);
        // Dynamic table slots start cleanly at 811,008 up to 999,998.
        assert_eq!(tail_ring_remap_slot(1_245_184), 811_008);
        assert_eq!(tail_ring_remap_slot(1_434_174), 999_998);
        assert_eq!(tail_ring_remap_slot(1_434_175), 999_999);
        assert_eq!(tail_ring_remap_slot(u32::MAX), 999_999);

        struct Reset(Option<ViewRemapMode>);
        impl Drop for Reset {
            fn drop(&mut self) {
                VIEW_REMAP_MODE_HERE.set(self.0);
            }
        }
        let _reset = Reset(VIEW_REMAP_MODE_HERE.replace(Some(ViewRemapMode::TailRing)));

        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let entry = s.entry;
        let ub = s.user_data_handle();
        let row0 = s.m.i32(0);
        let cb = s.op(entry, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[ub, row0]);
        let dyn_idx = s.m.extract(entry, cb, 0);
        s.user_data = 4;

        let view_uav = s.heap_handle_at(entry, dyn_idx, false, false, (11 | 0x1000, 0), false);
        let const_mid = s.m.i32(800_000);
        let view_srv = s.heap_handle_at(entry, const_mid, false, false, (11, 0), false);
        assert!(!s.root_srvs.iter().any(|&(slot, _)| slot == SLOT_VIEW_REMAP));
        let heap_args: Vec<Vec<V>> = s
            .m
            .call_args("dx.op.createHandleFromHeap")
            .map(|a| a.to_vec())
            .collect();
        assert_eq!(heap_args.len(), 2);
        for &(input, expected) in &[
            (0u32, 0u32),
            (737_279, 737_279),
            (737_280, 745_472),
            (802_815, 811_007),
            (802_816, 745_472),
            (1_236_992, 737_280),
            (1_245_183, 745_471),
            (1_245_184, 811_008),
            (1_434_174, 999_998),
            (1_434_175, 999_999),
            (u32::MAX, 999_999),
        ] {
            assert_eq!(
                s.m.address_value(heap_args[0][1], &[input]),
                Some(expected),
                "TailRing DXIL SSA mismatch for input {input}"
            );
        }

        let (z, u, mask, align) = (s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
        let loaded = s.op(
            entry,
            "rawBufferLoad.f32",
            Attr::ReadOnly,
            s.t.res_ret,
            139,
            &[view_srv, z, u, mask, align],
        );
        let val = s.m.extract(entry, loaded, 0);
        let uf = s.m.undef(s.t.f32);
        let _ = s.op(
            entry,
            "rawBufferStore.f32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[view_uav, z, u, val, uf, uf, uf, mask, align],
        );
        s.m.terminate(entry, super::super::bitcode::Term::Ret);
        let mut dxil = s.finish();
        #[cfg(windows)]
        if let Ok(mut validator) = super::super::validator::Validator::load(None) {
            validator.validate(&mut dxil).expect("TailRing-remapped view-heap DXIL must validate");
        }
    }

    #[test]
    fn ordered_views_marks_uav_heap_handles_as_rov_only() {
        // Without `ordered_views`, a UAV heap handle does not set ROVS.
        let mut plain = Shader::new(true);
        let entry = plain.entry;
        let idx = plain.m.i32(42);
        let _uav = plain.heap_handle(entry, idx, false, false, (2 | 0x1000, 0x409));
        assert_eq!(plain.flags & flags::ROVS, 0);
        assert!(!plain.m.usage().rovs);

        // With `ordered_views`, SRVs and samplers stay unordered, while UAVs (bit 12) get
        // bit 13 (0x2000) and `flags::ROVS`.
        let mut rov = Shader::new(true);
        rov.ordered_views = true;
        let entry = rov.entry;
        let idx = rov.m.i32(42);
        let _srv = rov.heap_handle(entry, idx, false, false, (2, 0x409));
        let _samp = rov.heap_handle(entry, idx, true, false, (14, 0));
        assert_eq!(rov.flags & flags::ROVS, 0);
        assert!(!rov.m.usage().rovs);

        let _uav = rov.heap_handle(entry, idx, false, false, (2 | 0x1000, 0x409));
        assert_ne!(rov.flags & flags::ROVS, 0);
        assert!(rov.m.usage().rovs);
    }
}
