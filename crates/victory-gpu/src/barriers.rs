//! The title's barrier groups and the layer's own waits on host lists
//! (S9 — D3D12 Enhanced Barriers: `ID3D12Device10` + `ID3D12GraphicsCommandList7`).
//!
//! Ported from `larp-amd-main\crates\larp-gpu\src\barriers.rs`, gated behind
//! **`VICTORY_LS_ENHANCED_BARRIERS=1`** (default OFF; falls back cleanly to
//! legacy `ResourceBarrier` when the host GPU/OS lacks `Options12` enhanced
//! barriers, `ID3D12Device10`, or `ID3D12GraphicsCommandList7`).
//!
//! When enabled:
//! - The title records its orderings as barrier groups (`BarrierX`,
//!   `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//!   texture barriers, the values PC sync, access and layout constants.
//! - Each call goes to the host as one `Barrier` call: its buffer entries as
//!   global barriers, one per entry with its four values unchanged (those that
//!   order nothing on the host, SyncBefore or SyncAfter NONE, are dropped), and
//!   its texture entries as texture barriers on the host textures
//!   ([`Read::texture`]).
//! - A title texture's host texture is created via `ID3D12Device10`
//!   (`CreateCommittedResource3` / `CreatePlacedResource2`) in its initial
//!   layout and stays in the layout the title's records state, subresource by
//!   subresource, at every point of submission order.
//! - A host texture named by enhanced barriers is named by no legacy
//!   `ResourceBarrier` (the specification allows the two on one texture only
//!   through the `COMMON` layout): a legacy transition of the title's is
//!   recorded as the texture barrier it stands for ([`title_transition`]), and
//!   external legacy libraries (Streamline DLSS / FSR3) either receive staged
//!   legacy copies or are bracketed strictly through `LAYOUT_COMMON`.
//! - The layer's own textures (a depth texture's twins, placed streaming
//!   textures with `HostTexture::rest().is_some()`) keep legacy states via
//!   `HostList::own_use` / `own_back`, and title barrier entries naming one are
//!   not passed.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_GROUP, D3D12_BARRIER_GROUP_0, D3D12_BARRIER_LAYOUT, D3D12_BARRIER_TYPE_GLOBAL,
    D3D12_BARRIER_TYPE_TEXTURE, D3D12_CLEAR_VALUE, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_FEATURE_D3D12_OPTIONS12, D3D12_FEATURE_DATA_D3D12_OPTIONS12, D3D12_GLOBAL_BARRIER,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_MIP_REGION, D3D12_RESOURCE_DESC,
    D3D12_RESOURCE_DESC1, D3D12_TEXTURE_BARRIER, ID3D12CommandAllocator, ID3D12Device,
    ID3D12Device10, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Heap,
    ID3D12ProtectedResourceSession, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::core::Interface;

use crate::host::HostList;

// ---------------------------------------------------------------------------
// Feature switch, host capability probe, fallback & mutual-exclusion guards
// ---------------------------------------------------------------------------

const ENV_VAR: &str = "VICTORY_LS_ENHANCED_BARRIERS";

static INITIALIZED: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static DEVICE10: OnceLock<Option<ID3D12Device10>> = OnceLock::new();
static FALLBACK_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn warn_fallback_once(reason: &str) {
    let seen = FALLBACK_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| {
        tracing::warn!(
            reason = %reason,
            repeats = seen,
            "VICTORY_LS_ENHANCED_BARRIERS=1 requested, but D3D12 enhanced barriers unavailable: falling back to legacy barriers"
        );
    });
}

fn parse_env_flag(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        let s = v.trim();
        s == "1" || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true")
    })
}

/// Whether `VICTORY_LS_ENHANCED_BARRIERS=1` was requested in the environment
/// (default OFF). Use [`on`] for the live runtime state after device capability
/// probing.
#[inline]
pub(crate) fn requested() -> bool {
    static REQ: OnceLock<bool> = OnceLock::new();
    *REQ.get_or_init(|| parse_env_flag(std::env::var(ENV_VAR).ok().as_deref()))
}

/// Whether S9 Enhanced Barriers are active on this host device (requires
/// `VICTORY_LS_ENHANCED_BARRIERS=1` AND `Options12.EnhancedBarriersSupported` +
/// `ID3D12Device10` + `ID3D12GraphicsCommandList7`). Zero-cost atomic read when
/// OFF.
#[inline]
pub(crate) fn on() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Whether Enhanced Barriers are either already active or requested before
/// device initialization completed. Used by legacy mutual-exclusion guards
/// (`VICTORY_NARROW_BARRIERS`, `VICTORY_ALIAS_TARGETS`, `VICTORY_ASYNC_QUEUE`)
/// so they are cleanly disabled when S9 is active, while re-enabling normally
/// if S9 falls back on unsupported hardware.
#[inline]
pub(crate) fn active_or_pending() -> bool {
    if INITIALIZED.load(Ordering::Acquire) {
        ACTIVE.load(Ordering::Relaxed)
    } else {
        requested()
    }
}

/// Pure conflict classifier between S9 Enhanced Barriers and legacy barrier /
/// aliasing flags. Returns `(disable_narrow, disable_alias_rt)`.
#[inline]
pub(crate) const fn conflicts_legacy(enhanced: bool, narrow: bool, alias_rt: bool) -> (bool, bool) {
    (enhanced && narrow, enhanced && alias_rt)
}

/// Cached `ID3D12Device10` probed during [`init`] (or cast from the live host
/// device if available). Exposed for `resource.rs`, S6 (`poolheap.rs`), and S7
/// (`copyback.rs`).
pub(crate) fn device10() -> Option<&'static ID3D12Device10> {
    if let Some(dev) = DEVICE10.get() {
        return dev.as_ref();
    }
    crate::host::host().and_then(crate::host::Host::device10)
}

/// Probes `OPTIONS12.EnhancedBarriersSupported`, `ID3D12Device10`, and
/// `ID3D12GraphicsCommandList7` on `device`.
///
/// - When `VICTORY_LS_ENHANCED_BARRIERS` is unset/`0`: returns `false` silently
///   (leaving 100% of legacy `ResourceBarrier` / `HostList::states` untouched).
/// - When `VICTORY_LS_ENHANCED_BARRIERS=1` and supported: caches `ID3D12Device10`,
///   activates [`on()`], logs the startup info line once, and logs `ERROR` for
///   any conflicting legacy flags (`VICTORY_NARROW_BARRIERS`,
///   `VICTORY_W6_POSTFX_FAST`, `VICTORY_ALIAS_TARGETS`).
/// - When `VICTORY_LS_ENHANCED_BARRIERS=1` and unsupported: logs `WARN` and
///   falls back cleanly to legacy barriers (`on() == false`).
pub(crate) fn init(device: &ID3D12Device) -> bool {
    static DONE: std::sync::Once = std::sync::Once::new();
    DONE.call_once(|| {
        // Always cache `ID3D12Device10` opportunistically so future S6/S7 helpers
        // can query `barriers::device10()` regardless of flag state.
        let dev10 = device.cast::<ID3D12Device10>().ok();
        let _ = DEVICE10.set(dev10.clone());

        if !requested() {
            ACTIVE.store(false, Ordering::Release);
            INITIALIZED.store(true, Ordering::Release);
            return;
        }

        match probe_support(device, dev10.as_ref()) {
            Ok(()) => {
                ACTIVE.store(true, Ordering::Release);
                INITIALIZED.store(true, Ordering::Release);
                tracing::info!(
                    "VICTORY_LS_ENHANCED_BARRIERS on: D3D12 Enhanced Barriers (ID3D12Device10 + ID3D12GraphicsCommandList7, BarrierX pass-through + per-subresource layouts)"
                );
                log_legacy_conflicts();
            }
            Err(reason) => {
                ACTIVE.store(false, Ordering::Release);
                INITIALIZED.store(true, Ordering::Release);
                warn_fallback_once(&reason);
            }
        }
    });
    on()
}

fn probe_support(device: &ID3D12Device, dev10: Option<&ID3D12Device10>) -> Result<(), String> {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
    // SAFETY: writes `options` of its exact size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS12,
                (&raw mut options).cast(),
                size_of_val(&options) as u32,
            )
            .is_ok()
    };
    if !ok || !options.EnhancedBarriersSupported.as_bool() {
        return Err("D3D12_OPTIONS12.EnhancedBarriersSupported is false".to_owned());
    }
    if dev10.is_none() {
        return Err("host device does not implement ID3D12Device10".to_owned());
    }
    // Verify command lists expose `ID3D12GraphicsCommandList7`.
    // SAFETY: plain temporary DIRECT allocator & list creation to validate COM interface.
    let list_ok: windows::core::Result<()> = (|| unsafe {
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)?;
        let _ = list.Close();
        let _list7: ID3D12GraphicsCommandList7 = list.cast()?;
        Ok(())
    })();
    if let Err(e) = list_ok {
        return Err(format!("command lists do not implement ID3D12GraphicsCommandList7 ({e})"));
    }
    Ok(())
}

fn log_legacy_conflicts() {
    let narrow_env = std::env::var("VICTORY_NARROW_BARRIERS")
        .ok()
        .is_some_and(|v| {
            let s = v.trim();
            !s.is_empty()
                && !s.eq_ignore_ascii_case("0")
                && !s.eq_ignore_ascii_case("off")
                && !s.eq_ignore_ascii_case("false")
                && !s.eq_ignore_ascii_case("none")
        });
    let postfx_env = parse_env_flag(std::env::var("VICTORY_W6_POSTFX_FAST").ok().as_deref());
    let alias_env = parse_env_flag(std::env::var("VICTORY_ALIAS_TARGETS").ok().as_deref());
    let (disable_narrow, disable_alias) = conflicts_legacy(true, narrow_env || postfx_env, alias_env);
    if disable_narrow {
        tracing::error!(
            narrow = narrow_env,
            postfx_fast = postfx_env,
            "VICTORY_LS_ENHANCED_BARRIERS=1 conflicts with legacy VICTORY_NARROW_BARRIERS / VICTORY_W6_POSTFX_FAST: disabling legacy narrow barriers"
        );
    }
    if disable_alias {
        tracing::error!(
            "VICTORY_LS_ENHANCED_BARRIERS=1 conflicts with legacy VICTORY_ALIAS_TARGETS=1 (alias_rt): disabling legacy alias_rt"
        );
    }
}

// ---------------------------------------------------------------------------
// ID3D12Device10 creation helpers for resource.rs, S6 (poolheap) & S7 (copyback)
// ---------------------------------------------------------------------------

/// Converts a plain `D3D12_RESOURCE_DESC` into `D3D12_RESOURCE_DESC1` (empty
/// sampler feedback mip region) for `CreateCommittedResource3` /
/// `CreatePlacedResource2`.
#[inline]
pub(crate) fn desc_to_desc1(plain: &D3D12_RESOURCE_DESC) -> D3D12_RESOURCE_DESC1 {
    D3D12_RESOURCE_DESC1 {
        Dimension: plain.Dimension,
        Alignment: plain.Alignment,
        Width: plain.Width,
        Height: plain.Height,
        DepthOrArraySize: plain.DepthOrArraySize,
        MipLevels: plain.MipLevels,
        Format: plain.Format,
        SampleDesc: plain.SampleDesc,
        Layout: plain.Layout,
        Flags: plain.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    }
}

/// Creates a committed texture/resource with an explicit initial enhanced
/// barrier layout (`D3D12_BARRIER_LAYOUT`) and optional castable format list
/// via `ID3D12Device10::CreateCommittedResource3`.
///
/// # Safety
/// Same requirements as `ID3D12Device10::CreateCommittedResource3`: `desc` and
/// optional `clear_value` must be valid for the duration of the call.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn create_committed_resource3(
    device: &ID3D12Device10,
    heap: &D3D12_HEAP_PROPERTIES,
    heap_flags: D3D12_HEAP_FLAGS,
    desc: &D3D12_RESOURCE_DESC1,
    initial_layout: u32,
    clear_value: Option<*const D3D12_CLEAR_VALUE>,
    castable_formats: Option<&[DXGI_FORMAT]>,
) -> windows::core::Result<ID3D12Resource> {
    let mut texture: Option<ID3D12Resource> = None;
    let castable = castable_formats.filter(|f| !f.is_empty());
    // SAFETY: caller guarantees valid descriptors and pointers.
    unsafe {
        device.CreateCommittedResource3(
            heap,
            heap_flags,
            desc,
            D3D12_BARRIER_LAYOUT(initial_layout as i32),
            clear_value,
            None::<&ID3D12ProtectedResourceSession>,
            castable,
            &mut texture,
        )?;
    }
    texture.ok_or_else(windows::core::Error::empty)
}

/// Creates a placed texture/resource in `heap` at `offset` with an explicit
/// initial enhanced barrier layout (`D3D12_BARRIER_LAYOUT`) and optional
/// castable format list via `ID3D12Device10::CreatePlacedResource2`.
/// Exposed for S6 (`poolheap.rs`) and `resource.rs`.
///
/// # Safety
/// Same requirements as `ID3D12Device10::CreatePlacedResource2`: `heap` must be
/// live, `offset` aligned to the resource's placement requirements, and `desc`/
/// `clear_value` valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn create_placed_resource2(
    device: &ID3D12Device10,
    heap: &ID3D12Heap,
    offset: u64,
    desc: &D3D12_RESOURCE_DESC1,
    initial_layout: u32,
    clear_value: Option<*const D3D12_CLEAR_VALUE>,
    castable_formats: Option<&[DXGI_FORMAT]>,
) -> windows::core::Result<ID3D12Resource> {
    let mut texture: Option<ID3D12Resource> = None;
    let castable = castable_formats.filter(|f| !f.is_empty());
    // SAFETY: caller guarantees live heap, valid offset and descriptors.
    unsafe {
        device.CreatePlacedResource2(
            heap,
            offset,
            desc,
            D3D12_BARRIER_LAYOUT(initial_layout as i32),
            clear_value,
            castable,
            &mut texture,
        )?;
    }
    texture.ok_or_else(windows::core::Error::empty)
}

// ---------------------------------------------------------------------------
// Per-subresource layout tracker (used by HostTexture & S6 poolheap)
// ---------------------------------------------------------------------------

/// The layouts of a host texture's subresources: one for all, or one each
/// (by subresource index: `mip + slice * mips + plane * mips * slices`) once
/// the title named a subset apart, collapsing back to `all` when every
/// subresource converges to the same layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Layouts {
    pub(crate) all: u32,
    pub(crate) each: Vec<u32>,
}

impl Layouts {
    #[inline]
    pub(crate) const fn new(initial: u32) -> Self {
        Self { all: initial, each: Vec::new() }
    }

    /// Snapshot as barrier `(subresource_range, layout)` entries: either a
    /// single `(WHOLE, all)` entry or one `[index, 0, 0, 0, 0, 0]` entry per
    /// subresource.
    pub(crate) fn snapshot(&self) -> Vec<([u32; 6], u32)> {
        if self.each.is_empty() {
            vec![(WHOLE, self.all)]
        } else {
            self.each
                .iter()
                .enumerate()
                .map(|(i, &layout)| ([i as u32, 0, 0, 0, 0, 0], layout))
                .collect()
        }
    }

    /// Applies a barrier transition leaving subresource range `sub` in host
    /// layout `layout` for a texture of `shape = [mips, slices, planes]`.
    pub(crate) fn apply(&mut self, shape: [u32; 3], sub: [u32; 6], layout: u32) {
        let [mips, slices, planes] = shape;
        if sub[1] == 0 && sub[0] == ALL_SUBRESOURCES {
            self.all = layout;
            self.each.clear();
            return;
        }
        if self.each.is_empty() {
            if self.all == layout {
                return;
            }
            let total = (mips as usize)
                .saturating_mul(slices as usize)
                .saturating_mul(planes as usize)
                .max(1);
            self.each = vec![self.all; total];
        }
        if sub[1] == 0 {
            if let Some(l) = self.each.get_mut(sub[0] as usize) {
                *l = layout;
            }
        } else {
            let p_end = sub[4].saturating_add(sub[5]).min(planes);
            let s_end = sub[2].saturating_add(sub[3]).min(slices);
            let m_end = sub[0].saturating_add(sub[1]).min(mips);
            for plane in sub[4]..p_end {
                for slice in sub[2]..s_end {
                    for mip in sub[0]..m_end {
                        let idx = (mip + slice * mips + plane * mips * slices) as usize;
                        if let Some(slot) = self.each.get_mut(idx) {
                            *slot = layout;
                        }
                    }
                }
            }
        }
        if !self.each.is_empty() && self.each.iter().all(|&l| l == layout) {
            self.all = layout;
            self.each.clear();
        }
    }
}

// ---------------------------------------------------------------------------
// D3D12 Enhanced Barrier constants (exact PC values from larp barriers.rs)
// ---------------------------------------------------------------------------

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
pub(crate) const SYNC_DEPTH_STENCIL: u32 = 0x20;
const SYNC_COMPUTE_SHADING: u32 = 0x80;
pub(crate) const SYNC_COPY: u32 = 0x200;
const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
#[allow(dead_code)]
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
pub(crate) const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_NO_ACCESS: u32 = 0x8000_0000;
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
const LAYOUT_GENERIC_READ: u32 = 1;
pub(crate) const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
pub(crate) const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DISPLAYED: u32 = 31;

/// `D3D12_BARRIER_FLAG_DISCARD` (used by S6 alias pool transitions from
/// `LAYOUT_UNDEFINED`).
#[allow(dead_code)]
pub(crate) const FLAG_DISCARD: u32 = 1;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL,
/// INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 =
    0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000 | 0x2000 | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [
    0x80 | 0x400 | 0x800 | 0x10,
    0x80 | 0x800 | 0x40 | 0x2000 | 0x10000,
    0x8,
    0x20 | 0x40,
    0x1000,
];

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[repr(C)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}

/// `D3D12_BUFFER_BARRIER`.
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}

/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    pub(crate) flags: u32,
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, the direct
/// queue's of these).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23)
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)`.
/// `depth_unordered`: the texture is a depth texture the title also asks
/// unordered access for.
pub(crate) fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| {
        if sync & SYNC_ALL != 0 || sync == SYNC_NONE {
            sync
        } else {
            sync | SYNC_COPY
        }
    };
    match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ => {
            let layout = if layout == LAYOUT_SHADER_RESOURCE {
                LAYOUT_GENERIC_READ
            } else {
                layout
            };
            if access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    }
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout, by the specification's table of the accesses each layout is
/// compatible with.
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23),
        _ => false,
    }
}

/// Pure core of [`bracket`]: builds `(there, back)` barriers for a raw resource
/// pointer and a slice of `(subresource_range, current_layout)` pairs.
fn bracket_raw(
    resource: *mut core::ffi::c_void,
    layouts: &[([u32; 6], u32)],
    access: u32,
) -> (Vec<Texture>, Vec<Texture>) {
    let mut there = Vec::new();
    let mut back = Vec::new();
    for &(sub, layout) in layouts {
        if holds(layout, access) {
            continue;
        }
        let [to, from] = around_raw(resource, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    (there, back)
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(
    texture: &crate::resource::HostTexture,
    access: u32,
) -> (Vec<Texture>, Vec<Texture>) {
    let layouts = texture.layouts();
    let (there, back) = bracket_raw(texture.texture.as_raw(), &layouts, access);
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// Brackets explicit `(subresource, current_layout)` pairs of `texture` into
/// the layout holding `access` (`ACCESS_COPY_SOURCE` / `ACCESS_COPY_DEST` /
/// `ACCESS_SHADER_RESOURCE`) and back. Used with `HostList::layouts_now` so
/// multi-subresource enhanced textures reflect in-list transitions.
pub(crate) fn bracket_layouts(
    texture: &ID3D12Resource,
    layouts: &[([u32; 6], u32)],
    access: u32,
) -> (Vec<Texture>, Vec<Texture>) {
    let (there, back) = bracket_raw(texture.as_raw(), layouts, access);
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// Brackets every subresource of `texture` that is not already in `target_layout`
/// into `(target_layout, target_sync, target_access)` and back. Used for
/// Streamline / FSR3 interop (`LAYOUT_COMMON` bridge) and `fg_rect` depth
/// clears (`LAYOUT_DEPTH_STENCIL_WRITE`).
pub(crate) fn bracket_layout(
    texture: &crate::resource::HostTexture,
    target_layout: u32,
    target_sync: u32,
    target_access: u32,
) -> (Vec<Texture>, Vec<Texture>) {
    let resource = texture.texture.as_raw();
    let mut there = Vec::new();
    let mut back = Vec::new();
    for (sub, layout) in texture.layouts() {
        if layout == target_layout {
            continue;
        }
        let [to, from] = around_layout_raw(resource, sub, layout, target_layout, target_sync, target_access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

/// Brackets every subresource of `texture` into `LAYOUT_COMMON` (with
/// `SYNC_ALL` / `ACCESS_COMMON`) and back. Per D3D12 Enhanced Barriers spec,
/// `COMMON` is the sole legal bridge when handing an enhanced-barrier resource
/// to a legacy-barrier library (Streamline DLSS / FSR3).
pub(crate) fn bracket_common(
    texture: &crate::resource::HostTexture,
) -> (Vec<Texture>, Vec<Texture>) {
    bracket_layout(texture, LAYOUT_COMMON, SYNC_ALL, ACCESS_COMMON)
}

/// Brackets explicit `(subresource, current_layout)` pairs of `texture` into
/// `LAYOUT_COMMON` (`SYNC_ALL` / `ACCESS_COMMON`) and back. Used with
/// `HostList::layouts_now(&copy)` so multi-subresource enhanced textures
/// (e.g. 2-plane depth+stencil) reflect transitions already recorded in the
/// current open command list before handing off to Streamline / FSR3.
pub(crate) fn bracket_common_layouts(
    texture: &ID3D12Resource,
    layouts: &[([u32; 6], u32)],
) -> (Vec<Texture>, Vec<Texture>) {
    let resource = texture.as_raw();
    let mut there = Vec::new();
    let mut back = Vec::new();
    for &(sub, layout) in layouts {
        if layout == LAYOUT_COMMON {
            continue;
        }
        let [to, from] =
            around_layout_raw(resource, sub, layout, LAYOUT_COMMON, SYNC_ALL, ACCESS_COMMON);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back)
}

fn around_raw(resource: *mut core::ffi::c_void, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    around_layout_raw(resource, sub, layout, to, used, access)
}

fn around_layout_raw(
    resource: *mut core::ffi::c_void,
    sub: [u32; 6],
    layout: u32,
    to: u32,
    used: u32,
    access: u32,
) -> [Texture; 2] {
    // `UNDEFINED` is left with `SYNC_NONE` / `ACCESS_NO_ACCESS`, but returning
    // to `UNDEFINED` with `SyncAfter = SYNC_NONE` forbids any subsequent access
    // in the same `ExecuteCommandLists` (D3D12 debug layer `id=1417`). Return
    // to `LAYOUT_COMMON` (`SYNC_ALL` / `ACCESS_COMMON`) instead: any subsequent
    // title barrier with `LayoutBefore = UNDEFINED` is still valid from `COMMON`.
    let (sync, held) = if layout == LAYOUT_UNDEFINED {
        (SYNC_NONE, ACCESS_NO_ACCESS)
    } else {
        (SYNC_ALL, ACCESS_COMMON)
    };
    let (back_sync, back_access, back_layout) = if layout == LAYOUT_UNDEFINED {
        (SYNC_ALL, ACCESS_COMMON, LAYOUT_COMMON)
    } else {
        (sync, held, layout)
    };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, back_sync], access: [access, back_access], layout: [to, back_layout], resource, sub, flags: 0 },
    ]
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`] or [`ACCESS_SHADER_RESOURCE`]) and back.
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    around_raw(texture.as_raw(), sub, layout, access)
}

/// The two barriers that take `sub` of `texture` from `layout` to `LAYOUT_COMMON`
/// (`SYNC_ALL`/`ACCESS_COMMON`) and back. Used inside a command list around
/// legacy-barrier external libraries (`streamline.rs` `slEvaluateFeature`).
pub(crate) fn around_common(texture: &ID3D12Resource, sub: [u32; 6], layout: u32) -> [Texture; 2] {
    around_layout_raw(texture.as_raw(), sub, layout, LAYOUT_COMMON, SYNC_ALL, ACCESS_COMMON)
}

/// Diagnostics: the two barriers around a copy out of the first subresource of
/// title texture `texture` where a command of the title's in the list just used
/// it with legacy state `last`.
#[cfg(feature = "diagnostics")]
#[allow(dead_code)]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`),
/// where an entry takes the whole texture out of UNORDERED_ACCESS.
pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global {
    sync: [SYNC_ALL, SYNC_ALL],
    access: [ACCESS_COMMON, ACCESS_COMMON],
};

impl Global {
    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]). Any access before (COMMON) goes
    /// with any after alone, and NO_ACCESS is no global barrier's.
    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_COMMON || after == ACCESS_COMMON {
            return after == ACCESS_COMMON && before != ACCESS_NO_ACCESS;
        }
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        let textures = (before | after) & LAYOUTS.iter().fold(0, |all, l| all | l);
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (0x2000, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX {
        "UNDEFINED".to_owned()
    } else {
        layout.to_string()
    }
}

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Kept entries given the clamp's read ([`Read::widen`]).
    widened: u32,
    /// Kept entries given any access ([`Read::host_access`]).
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they borrow.
    textures: Vec<Texture>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    /// What each of `textures` says of its texture to the list
    /// (`crate::host::HostList::stated`): its place in `copies`, and
    /// whether the entry goes to a layout the title writes it in.
    says: Vec<(usize, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range.
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
pub(crate) fn read(count: u32, groups: *const u8, read: &mut Read) {
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.widened = 0;
    read.any_access = 0;
    read.textures.clear();
    read.copies.clear();
    read.says.clear();
    read.twins.clear();
    read.refused = 0;
    #[cfg(feature = "diagnostics")]
    {
        read.told.clear();
        read.ranged_named.clear();
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        #[cfg(feature = "diagnostics")]
        let mut pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let pairs = pairs.get_or_insert_with(Default::default);
        #[cfg(feature = "diagnostics")]
        let mut objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let objects = objects.get_or_insert_with(Default::default);
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        read.take(g);
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, read.kept.len() as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.kept.is_empty() && read.textures.is_empty() {
            stats::add(stats::EMPTY_CALLS, 1);
        }
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    fn widen(&mut self) {
        for g in &mut self.kept {
            let before = *g;
            if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
            if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
                g.access[1] |= ACCESS_SHADER_RESOURCE;
            }
            self.widened += u32::from(*g != before);
        }
    }

    /// The kept entries whose access pair D3D12 refuses in a global barrier
    /// ([`Global::global_takes`]: the title states them of one buffer)
    /// keep their syncs, which order, and name any access before and
    /// after.
    fn host_access(&mut self) {
        for g in &mut self.kept {
            if !g.global_takes() {
                g.access = [ACCESS_COMMON, ACCESS_COMMON];
                self.any_access += 1;
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not), with what it says to the list and to
    /// the texture's twin.
    fn texture(&mut self, r: &TextureRecord) {
        let resource = r.resource as crate::object::This;
        let Some((copy, twin)) = (!resource.is_null()).then(|| crate::resource::host_side(resource)).flatten() else {
            self.refused += 1;
            return;
        };
        // A texture of the layer's own (placed streaming texture, twin):
        // its uses move it via `own_use`/`own_back`.
        if copy.rest().is_some() {
            return;
        }
        let depth_unordered = crate::resource::depth_and_unordered(resource);
        let [before, after] = [0, 1].map(|i| side(r.layout[i], r.access[i], r.sync[i], depth_unordered));
        let at = match self.copies.iter().position(|c| std::sync::Arc::ptr_eq(c, &copy)) {
            Some(at) => at,
            None => {
                self.copies.push(copy.clone());
                self.copies.len() - 1
            }
        };
        if let Some(twin) = twin {
            // The shaders' unordered access is the twin's, a texture the
            // entry does not name: its sync and access also as a global
            // barrier, which orders the twin's writes and reads as the
            // entry orders the depth texture's.
            self.take(Global { sync: r.sync, access: r.access });
            let [from, to] = r.layout;
            if from == LAYOUT_UNDEFINED || to == LAYOUT_UNDEFINED {
                // S6 alias lifetime boundary: discard any stale legacy B4/twin
                // dirty state so an aliased depth target cannot inherit stale
                // shadow data from a previous pass/owner.
                twin.behind.store(0, Ordering::Relaxed);
                crate::resource::clear_dsv_write(resource);
            }
            if to == LAYOUT_UNORDERED_ACCESS && !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
                self.twins.push((true, at, twin, r.sub));
            } else if from == LAYOUT_UNORDERED_ACCESS && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
                self.twins.push((false, at, twin, r.sub));
            }
        }
        self.textures.push(Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags: r.flags,
        });
        self.says.push((at, written_layout(r.layout[1])));
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else {
            self.keep(g);
        }
    }
}

// ---------------------------------------------------------------------------
// THIN=1 serialization of BarrierX groups
// ---------------------------------------------------------------------------

/// Serializes the title's stack-allocated `BarrierX(count, groups)` payloads
/// synchronously into a flat byte buffer for `list/thin.rs` deferred replay.
///
/// Wire format (all little-endian, 8-byte aligned records):
/// - `[group_count: u32, flags: u32]` (if `flags & 1 != 0`, the original call
///   had `groups.is_null() || count > MOST_GROUPS` and replays as `FULL`).
/// - For each group (`group_count` times):
///   - `[kind: u32, rec_count: u32]`
///   - If `rec_count > 0 && rec_count <= MOST_RECORDS` and `records != null`:
///     - `GROUP_BUFFER`: `rec_count * size_of::<BufferRecord>()` raw bytes
///     - `GROUP_TEXTURE`: `rec_count * size_of::<TextureRecord>()` raw bytes
///     - Other/unknown: 0 payload bytes (header preserved so replay emits `FULL`).
///   - If `records.is_null()` or `rec_count > MOST_RECORDS`: encoded with
///     `kind = u32::MAX, rec_count = 0` so replay emits `FULL` without reading
///     invalid guest memory.
pub(crate) fn pack_thin(count: u32, groups: *const u8) -> Vec<u8> {
    if groups.is_null() || count > MOST_GROUPS {
        let mut out = Vec::with_capacity(8);
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        return out;
    }
    // SAFETY: title passed `count` `Group` headers valid for this call.
    let slice = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let mut est = 8usize;
    for g in slice {
        est += 8;
        if !g.records.is_null() && g.count > 0 && g.count <= MOST_RECORDS {
            est += match g.kind {
                GROUP_BUFFER => g.count as usize * size_of::<BufferRecord>(),
                GROUP_TEXTURE => g.count as usize * size_of::<TextureRecord>(),
                _ => 0,
            };
        }
    }
    let mut out = Vec::with_capacity(est);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for g in slice {
        if g.records.is_null() || g.count == 0 || g.count > MOST_RECORDS {
            out.extend_from_slice(&u32::MAX.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            continue;
        }
        out.extend_from_slice(&g.kind.to_le_bytes());
        out.extend_from_slice(&g.count.to_le_bytes());
        let byte_len = match g.kind {
            GROUP_BUFFER => g.count as usize * size_of::<BufferRecord>(),
            GROUP_TEXTURE => g.count as usize * size_of::<TextureRecord>(),
            _ => 0,
        };
        if byte_len > 0 {
            // SAFETY: title passed `g.count` records of `g.kind`.
            let bytes = unsafe { std::slice::from_raw_parts(g.records, byte_len) };
            out.extend_from_slice(bytes);
        }
    }
    out
}

/// Replays a buffer produced by [`pack_thin`] through [`title_groups`].
/// Returns `true` if any kept barrier orders `EXECUTE_INDIRECT`.
pub(crate) fn replay_thin(list: &HostList, packed: &[u8]) -> bool {
    let Some(groups) = unpack_thin_groups(packed) else {
        return title_groups(list, 1, std::ptr::null());
    };
    if groups.is_empty() {
        return false;
    }
    title_groups(list, groups.len() as u32, groups.as_ptr().cast())
}

/// Reconstructs `Group` views borrowing directly from `packed` (zero copy of
/// records). Returns `None` if `packed` is flagged invalid or truncated (which
/// translates to `FULL`).
fn unpack_thin_groups(packed: &[u8]) -> Option<Vec<Group>> {
    if packed.len() < 8 {
        return None;
    }
    let group_count = u32::from_le_bytes(packed[0..4].try_into().ok()?);
    let flags = u32::from_le_bytes(packed[4..8].try_into().ok()?);
    if flags & 1 != 0 || group_count > MOST_GROUPS {
        return None;
    }
    let mut off = 8usize;
    let mut groups = Vec::with_capacity(group_count as usize);
    for _ in 0..group_count {
        if off + 8 > packed.len() {
            return None;
        }
        let kind = u32::from_le_bytes(packed[off..off + 4].try_into().ok()?);
        let rec_count = u32::from_le_bytes(packed[off + 4..off + 8].try_into().ok()?);
        off += 8;
        let byte_len = match kind {
            GROUP_BUFFER if rec_count > 0 && rec_count <= MOST_RECORDS => {
                rec_count as usize * size_of::<BufferRecord>()
            }
            GROUP_TEXTURE if rec_count > 0 && rec_count <= MOST_RECORDS => {
                rec_count as usize * size_of::<TextureRecord>()
            }
            _ => 0,
        };
        if off + byte_len > packed.len() {
            return None;
        }
        let records = if byte_len > 0 {
            // SAFETY: `off + byte_len <= packed.len()`, and `packed` is borrowed
            // for the entire lifetime of the returned `Vec<Group>` within the
            // caller.
            unsafe { packed.as_ptr().add(off) }
        } else {
            std::ptr::null()
        };
        off += byte_len;
        groups.push(Group { kind, count: rec_count, records });
    }
    Some(groups)
}

#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1],
        read.dropped[0],
        read.dropped[1],
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Wait {
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// Before a copy on the card.
    CopyBefore,
    /// Between two copies through a list buffer.
    CopyBetween,
    /// After a copy on the card (used by S7 `copyback`).
    CopyAfter,
    /// Before the byte dump's copies.
    #[cfg(feature = "diagnostics")]
    Dump,
}

#[allow(dead_code)]
impl Wait {
    fn global(self) -> Global {
        match self {
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            // v1.2.0 tightened CopyBefore / CopyAfter (upstream Larp v1.2.0).
            Wait::CopyBefore => Global {
                sync: [SYNC_ALL, SYNC_COPY],
                access: [ACCESS_COMMON, ACCESS_COMMON],
            },
            Wait::CopyBetween => Global {
                sync: [SYNC_COPY, SYNC_COPY],
                access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST],
            },
            Wait::CopyAfter => Global {
                sync: [SYNC_COPY, SYNC_ALL],
                access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON],
            },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global {
                sync: [SYNC_ALL, SYNC_COPY],
                access: [ACCESS_COMMON, ACCESS_COMMON],
            },
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampAfter => "after a clamp",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]). Exposed for `indirect.rs`, `list.rs`, and S7
/// (`copyback.rs`).
#[allow(dead_code)]
pub(crate) fn wait(list: &HostList, wait: Wait) {
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        list.note_op(line);
        recorded(list, wait.site());
    }
    if let Some(list7) = list.list7() {
        record(list7, &[wait.global()], &[]);
    } else if let Ok(list7) = list.list.cast::<ID3D12GraphicsCommandList7>() {
        record(&list7, &[wait.global()], &[]);
    }
}

/// One `Barrier` call of the global barriers `globals` and the texture
/// barriers `textures` (not both empty), a group of each kind there is.
fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    let mut groups = [D3D12_BARRIER_GROUP::default(), D3D12_BARRIER_GROUP::default()];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    if count == 0 {
        return;
    }
    crate::barstat::enhanced(globals.len(), 0, textures.len());
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout
    // and `Texture` `D3D12_TEXTURE_BARRIER`'s, the barriers outlive the
    // call, and the textures they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// A title call `(count, groups)` on `list`: read, and recorded as one
/// `Barrier` call of its buffer entries as global barriers (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::widen`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated`). Whether an entry orders
/// execute-indirect after it.
pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    READ.with_borrow_mut(|read| {
        self::read(count, groups, read);
        read.widen();
        read.host_access();
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if read.kept.is_empty() && read.textures.is_empty() {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        for (texture, &(at, says)) in read.textures.iter().zip(&read.says) {
            list.stated(&read.copies[at], texture.sub, texture.layout[1], says);
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
            list.twin_out(&read.copies[*at], twin, *sub);
        }
        if !(read.kept.is_empty() && read.textures.is_empty()) {
            if let Some(list7) = list.list7() {
                record(list7, &read.kept, &read.textures);
            } else if let Ok(list7) = list.list.cast::<ID3D12GraphicsCommandList7>() {
                record(&list7, &read.kept, &read.textures);
            }
            #[cfg(feature = "diagnostics")]
            recorded(list, stats::SITE_TITLE);
        }
        for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
            list.twin_in(&read.copies[*at], twin, *sub);
        }
        // (The list holds the textures from here: `HostList::stated`.)
        read.textures.clear();
        read.copies.clear();
        read.twins.clear();
        read.orders_indirect
    })
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
pub(crate) fn title_transition(
    list: &HostList,
    resource: usize,
    subresource: u32,
    before: u32,
    after: u32,
) {
    let record = TextureRecord {
        sync: [SYNC_ALL, SYNC_ALL],
        access: [ACCESS_COMMON, ACCESS_COMMON],
        layout: [state_layout(before), state_layout(after)],
        resource,
        sub: [subresource, 0, 0, 0, 0, 0],
        flags: 0,
        _pad: 0,
    };
    let group = Group {
        kind: GROUP_TEXTURE,
        count: 1,
        records: std::ptr::from_ref(&record).cast(),
    };
    title_groups(list, 1, std::ptr::from_ref(&group).cast());
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    if let Some(list7) = list.list7() {
        record(list7, &[FULL], &[]);
    } else if let Ok(list7) = list.list.cast::<ID3D12GraphicsCommandList7>() {
        record(&list7, &[FULL], &[]);
    }
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours.
#[allow(dead_code)]
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[]);
    Ok(())
}

// ---------------------------------------------------------------------------
// Diagnostics (`Marks` & `stats`) — ported from larp barriers.rs
// ---------------------------------------------------------------------------

#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    targets: u64,
    since_draw: u32,
    calls: u64,
    ordering: u64,
    stated: std::collections::HashMap<usize, Option<u32>>,
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> std::sync::MutexGuard<'_, Marks> {
    let mut marks = list.barrier_marks();
    let id = list.epoch_id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    marks
}

#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let mut marks = marks(list);
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        6 => SHADER | 0x800,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        31 => SHADER | 0x400 | 0x800,
        18 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        20 => 0x8,
        21 => SHADER,
        22 => 0x800,
        23 => 0x400,
        _ => 0,
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) fn used(
    list: &HostList,
    resource: usize,
    wanted: u32,
    at: &'static std::panic::Location<'static>,
) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let mut marks = marks(list);
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let mut marks = marks(list);
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(
                said,
                wanted,
                site,
                [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged],
            ),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

#[cfg(feature = "diagnostics")]
fn count_move(
    said: Option<u32>,
    wanted: u32,
    site: (&'static str, u32),
    classes: [stats::Moved; 3],
) {
    let holds = |layout: u32| {
        if wanted == 0 {
            matches!(layout, 0 | 18)
        } else {
            layout_holds(layout) & wanted == wanted
        }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other
                .get_or_insert_with(Default::default)
                .entry((layout, wanted))
                .or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved
        .get_or_insert_with(Default::default)
        .entry(site)
        .or_insert([0; 7])[class as usize] += 1;
}

#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let mut marks = marks(list);
    marks.since_draw += 1;
    marks.calls += 1;
}

#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    marks(list).calls += 1;
}

#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    marks(list).ordering += 1;
}

#[cfg(feature = "diagnostics")]
#[allow(dead_code)]
pub(crate) fn epochs(list: &HostList) -> (u64, u64) {
    let marks = marks(list);
    (marks.calls, marks.ordering)
}

#[cfg(feature = "diagnostics")]
#[allow(dead_code)]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let mut marks = marks(list);
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

#[cfg(feature = "diagnostics")]
#[allow(dead_code)]
pub(crate) enum Execution {
    Bound(bool),
    Elsewhere,
    Clamped,
}

#[cfg(feature = "diagnostics")]
#[allow(dead_code)]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

#[cfg(feature = "diagnostics")]
#[allow(dead_code)]
pub(crate) fn unordered(indirect: bool) {
    stats::add(
        if indirect {
            stats::UNORDERED_INDIRECT
        } else {
            stats::UNORDERED_OTHER
        },
        1,
    );
}

#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    const COUNTERS: usize = 34;

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        if !super::on() || frames <= 0.0 {
            return;
        }
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE and {:.1} with SyncAfter NONE; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| {
                    format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n))
                })
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame: {} in all; by site: {}; mismatches: {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> = pairs
            .iter()
            .take(10)
            .map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames))
            .collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} title, {:.1} copy_before, {:.1} copy_between, \
             {:.1} copy_after, {:.1} dump, {:.1} sync, {:.1} clamp_after; {:.1} between draws; syncs: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
    }
}

// ---------------------------------------------------------------------------
// Pure-logic unit tests (no GPU / game process required)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 1. Title `BarrierX` translation: `side()` rules for `LAYOUT_DISPLAYED`,
    /// depth+UAV twin mapping, SRV -> `GENERIC_READ` + `COPY_SOURCE` + `SYNC_COPY`,
    /// `SYNC_ALL`/`SYNC_NONE` preservation, and `pack_thin` / `unpack_thin_groups`
    /// lossless roundtrip.
    #[test]
    fn barriers_side_and_thin_roundtrip() {
        // Console displayed backbuffer (31) -> COMMON / COMMON / SYNC_ALL.
        assert_eq!(
            side(LAYOUT_DISPLAYED, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, false),
            (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL)
        );
        // Depth texture with UAV -> COMMON + SYNC_COPY (unless NO_ACCESS).
        assert_eq!(
            side(LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, true),
            (LAYOUT_COMMON, ACCESS_COMMON, SYNC_COMPUTE_SHADING | SYNC_COPY)
        );
        assert_eq!(
            side(LAYOUT_UNORDERED_ACCESS, ACCESS_NO_ACCESS, SYNC_NONE, true),
            (LAYOUT_COMMON, ACCESS_NO_ACCESS, SYNC_NONE)
        );
        // Non-depth UAV stays UNORDERED_ACCESS unchanged.
        assert_eq!(
            side(LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING, false),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING)
        );
        // SRV layout -> GENERIC_READ + ACCESS_COPY_SOURCE + SYNC_COPY.
        assert_eq!(
            side(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_ALL_SHADING, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_ALL_SHADING | SYNC_COPY)
        );
        // SYNC_ALL must NOT have SYNC_COPY OR'd into it; SYNC_NONE stays NONE.
        assert_eq!(
            side(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_ALL, false),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_ALL)
        );
        assert_eq!(
            side(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE)
        );

        // `pack_thin` + `unpack_thin_groups` preserves BufferRecord and TextureRecord
        // bytes faithfully so THIN=1 replay reads the exact title barriers.
        let buf = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            resource: 0x1234,
            offset: 0,
            size: u64::MAX,
        };
        let tex = TextureRecord {
            sync: [SYNC_ALL_SHADING, SYNC_COPY],
            access: [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE],
            resource: 0x5678,
            sub: [1, 2, 0, 1, 0, 1],
            flags: FLAG_DISCARD,
            _pad: 0,
        };
        let groups = [
            Group { kind: GROUP_BUFFER, count: 1, records: std::ptr::from_ref(&buf).cast() },
            Group { kind: GROUP_TEXTURE, count: 1, records: std::ptr::from_ref(&tex).cast() },
        ];
        let packed = pack_thin(2, groups.as_ptr().cast());
        let unpacked = unpack_thin_groups(&packed).expect("valid thin barrier packet");
        assert_eq!(unpacked.len(), 2);
        assert_eq!(unpacked[0].kind, GROUP_BUFFER);
        assert_eq!(unpacked[0].count, 1);
        let ubuf = unsafe { &*unpacked[0].records.cast::<BufferRecord>() };
        assert_eq!(ubuf.sync, buf.sync);
        assert_eq!(ubuf.access, buf.access);
        assert_eq!(ubuf.resource, buf.resource);
        assert_eq!(unpacked[1].kind, GROUP_TEXTURE);
        assert_eq!(unpacked[1].count, 1);
        let utex = unsafe { &*unpacked[1].records.cast::<TextureRecord>() };
        assert_eq!(utex.layout, tex.layout);
        assert_eq!(utex.sub, tex.sub);
        assert_eq!(utex.flags, FLAG_DISCARD);
    }

    /// 2. `Global::global_takes` D3D12 Debug Layer ID 1331 guard, `Read::host_access`,
    /// `SyncBefore/After == NONE` dropping, `Read::widen` for execute-indirect,
    /// and `FULL` fallback for invalid group headers.
    #[test]
    fn barriers_global_takes_id1331_and_widen() {
        // Compatible pair in COMMON layout (UAV -> SHADER_RESOURCE).
        assert!(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        }
        .global_takes());
        // Incompatible pair (DEPTH_STENCIL_WRITE -> SHADER_RESOURCE): ID 1331 refusal.
        assert!(!Global {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL_SHADING],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
        }
        .global_takes());
        // One-sided ACCESS_COMMON before -> non-COMMON after: refused.
        assert!(!Global {
            sync: [SYNC_ALL, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS],
        }
        .global_takes());
        // Non-COMMON before -> ACCESS_COMMON after: allowed (e.g. Wait::CopyAfter).
        assert!(Global {
            sync: [SYNC_COPY, SYNC_ALL],
            access: [ACCESS_COPY_DEST, ACCESS_COMMON],
        }
        .global_takes());
        // NO_ACCESS is never accepted in a global barrier.
        assert!(!Global {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_NO_ACCESS, ACCESS_COMMON],
        }
        .global_takes());
        assert!(!Global {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
        }
        .global_takes());

        // Read buffer group: drop SyncBefore==NONE and SyncAfter==NONE, widen
        // EXECUTE_INDIRECT/INDIRECT_ARGUMENT, and sanitize ID 1331 pair while
        // preserving sync masks.
        let records = [
            BufferRecord {
                sync: [SYNC_NONE, SYNC_ALL_SHADING],
                access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 1,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_NONE],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
                resource: 2,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
                resource: 3,
                offset: 0,
                size: u64::MAX,
            },
            BufferRecord {
                sync: [SYNC_DEPTH_STENCIL, SYNC_ALL_SHADING],
                access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
                resource: 4,
                offset: 0,
                size: u64::MAX,
            },
        ];
        let group = Group {
            kind: GROUP_BUFFER,
            count: records.len() as u32,
            records: records.as_ptr().cast(),
        };
        let mut r = Read::default();
        read(1, std::ptr::from_ref(&group).cast(), &mut r);
        assert_eq!(r.dropped, [1, 1]);
        assert!(r.orders_indirect);
        r.widen();
        r.host_access();
        assert_eq!(r.kept.len(), 2);
        // Entry 0 widened for indirect clamp compute shader.
        assert_eq!(
            r.kept[0],
            Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
            }
        );
        // Entry 1 failed global_takes -> [ACCESS_COMMON, ACCESS_COMMON] with original sync preserved.
        assert_eq!(
            r.kept[1],
            Global {
                sync: [SYNC_DEPTH_STENCIL, SYNC_ALL_SHADING],
                access: [ACCESS_COMMON, ACCESS_COMMON],
            }
        );

        // v1.2.0 Wait::CopyBefore and Wait::CopyAfter tightened sync/access values.
        assert_eq!(
            Wait::CopyBefore.global(),
            Global {
                sync: [SYNC_ALL, SYNC_COPY],
                access: [ACCESS_COMMON, ACCESS_COMMON],
            }
        );
        assert_eq!(
            Wait::CopyAfter.global(),
            Global {
                sync: [SYNC_COPY, SYNC_ALL],
                access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON],
            }
        );
        assert!(Wait::CopyBefore.global().global_takes());
        assert!(Wait::CopyAfter.global().global_takes());
        assert!(Wait::ClampAfter.global().global_takes());

        // Null pointer, oversized group count, or unknown group kind -> FULL barrier.
        read(1, std::ptr::null(), &mut r);
        assert_eq!(r.kept, vec![FULL]);
        read(MOST_GROUPS + 1, std::ptr::from_ref(&group).cast(), &mut r);
        assert_eq!(r.kept, vec![FULL]);
        let bad_kind = Group { kind: 99, count: 1, records: records.as_ptr().cast() };
        read(1, std::ptr::from_ref(&bad_kind).cast(), &mut r);
        assert_eq!(r.kept, vec![FULL]);
    }

    /// 3. Per-subresource `Layouts` tracking, `LAYOUT_UNDEFINED` / `made_in`
    /// for S6 `poolheap`, `state_layout`, and collapse back to `WHOLE`.
    #[test]
    fn barriers_per_subresource_layouts_and_s6_undefined() {
        // S6 poolheap: UNDEFINED creation layout maps to LAYOUT_COMMON on host.
        assert_eq!(made_in(LAYOUT_UNDEFINED, false), LAYOUT_COMMON);
        assert_eq!(made_in(LAYOUT_DISPLAYED, false), LAYOUT_COMMON);
        assert_eq!(made_in(LAYOUT_SHADER_RESOURCE, false), LAYOUT_GENERIC_READ);
        assert_eq!(made_in(LAYOUT_UNORDERED_ACCESS, true), LAYOUT_COMMON);

        // Legacy state -> D3D12 enhanced layout spec mapping.
        assert_eq!(state_layout(0), LAYOUT_COMMON);
        assert_eq!(state_layout(0x4), LAYOUT_RENDER_TARGET);
        assert_eq!(state_layout(0x8), LAYOUT_UNORDERED_ACCESS);
        assert_eq!(state_layout(0x10), LAYOUT_DEPTH_STENCIL_WRITE);
        assert_eq!(state_layout(0x20), LAYOUT_DEPTH_STENCIL_READ);
        assert_eq!(state_layout(0x40 | 0x80), LAYOUT_SHADER_RESOURCE);
        assert_eq!(state_layout(0x400), LAYOUT_COPY_DEST);
        assert_eq!(state_layout(0x800), LAYOUT_COPY_SOURCE);
        assert_eq!(state_layout(0x20 | 0x40), LAYOUT_DIRECT_GENERIC_READ);

        // 2 mips x 2 slices x 1 plane = 4 subresources.
        let shape = [2, 2, 1];
        let mut layouts = Layouts::new(LAYOUT_UNDEFINED);
        assert_eq!(layouts.snapshot(), vec![(WHOLE, LAYOUT_UNDEFINED)]);

        // Transition single subresource 1 (mip 1, slice 0) -> expands `each`.
        layouts.apply(shape, [1, 0, 0, 0, 0, 0], LAYOUT_COPY_DEST);
        assert_eq!(
            layouts.snapshot(),
            vec![
                ([0, 0, 0, 0, 0, 0], LAYOUT_UNDEFINED),
                ([1, 0, 0, 0, 0, 0], LAYOUT_COPY_DEST),
                ([2, 0, 0, 0, 0, 0], LAYOUT_UNDEFINED),
                ([3, 0, 0, 0, 0, 0], LAYOUT_UNDEFINED),
            ]
        );

        // Transition range [mips 0..2, slice 1..2, plane 0..1] -> indices 2 and 3.
        layouts.apply(shape, [0, 2, 1, 1, 0, 1], LAYOUT_COPY_DEST);
        assert_eq!(layouts.each, vec![LAYOUT_UNDEFINED, LAYOUT_COPY_DEST, LAYOUT_COPY_DEST, LAYOUT_COPY_DEST]);

        // Transition remaining subresource 0 -> all equal, collapses back to WHOLE!
        layouts.apply(shape, [0, 0, 0, 0, 0, 0], LAYOUT_COPY_DEST);
        assert!(layouts.each.is_empty());
        assert_eq!(layouts.snapshot(), vec![(WHOLE, LAYOUT_COPY_DEST)]);

        // S6 alias discard: whole-resource transition to LAYOUT_UNDEFINED.
        layouts.apply(shape, WHOLE, LAYOUT_UNDEFINED);
        assert_eq!(layouts.snapshot(), vec![(WHOLE, LAYOUT_UNDEFINED)]);
    }

    /// 4. `bracket_raw` / `around_raw` enter/exit roundtrip including
    /// `LAYOUT_UNDEFINED` (`SYNC_NONE`/`ACCESS_NO_ACCESS`) and `holds()` skipping.
    #[test]
    fn barriers_bracket_enter_exit_roundtrip() {
        assert!(holds(LAYOUT_COMMON, ACCESS_COPY_SOURCE));
        assert!(holds(LAYOUT_COMMON, ACCESS_COPY_DEST));
        assert!(holds(LAYOUT_GENERIC_READ, ACCESS_COPY_SOURCE));
        assert!(!holds(LAYOUT_GENERIC_READ, ACCESS_COPY_DEST));
        assert!(!holds(LAYOUT_RENDER_TARGET, ACCESS_COPY_SOURCE));
        assert!(!holds(LAYOUT_UNDEFINED, ACCESS_COPY_SOURCE));

        let fake_ptr = 0x1000usize as *mut core::ffi::c_void;
        let sub_layouts = [
            ([0, 0, 0, 0, 0, 0], LAYOUT_GENERIC_READ),   // already holds COPY_SOURCE -> skipped
            ([1, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),  // needs RT -> COPY_SOURCE -> RT
            ([2, 0, 0, 0, 0, 0], LAYOUT_UNDEFINED),      // needs UNDEFINED (NONE/NO_ACCESS) -> COPY_SOURCE -> UNDEFINED
        ];
        let (there, back) = bracket_raw(fake_ptr, &sub_layouts, ACCESS_COPY_SOURCE);
        assert_eq!(there.len(), 2);
        assert_eq!(back.len(), 2);

        // Subresource 1: RT -> COPY_SOURCE -> RT.
        assert_eq!(there[0].sub, [1, 0, 0, 0, 0, 0]);
        assert_eq!(there[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE]);
        assert_eq!(there[0].sync, [SYNC_ALL, SYNC_COPY]);
        assert_eq!(there[0].access, [ACCESS_COMMON, ACCESS_COPY_SOURCE]);
        assert_eq!(back[0].layout, [LAYOUT_COPY_SOURCE, LAYOUT_RENDER_TARGET]);
        assert_eq!(back[0].sync, [SYNC_COPY, SYNC_ALL]);
        assert_eq!(back[0].access, [ACCESS_COPY_SOURCE, ACCESS_COMMON]);

        // Subresource 2: UNDEFINED leaves with SYNC_NONE/ACCESS_NO_ACCESS and
        // returns to COMMON (SYNC_ALL/ACCESS_COMMON) to avoid D3D12 id=1417.
        assert_eq!(there[1].sub, [2, 0, 0, 0, 0, 0]);
        assert_eq!(there[1].layout, [LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE]);
        assert_eq!(there[1].sync, [SYNC_NONE, SYNC_COPY]);
        assert_eq!(there[1].access, [ACCESS_NO_ACCESS, ACCESS_COPY_SOURCE]);
        assert_eq!(back[1].layout, [LAYOUT_COPY_SOURCE, LAYOUT_COMMON]);
        assert_eq!(back[1].sync, [SYNC_COPY, SYNC_ALL]);
        assert_eq!(back[1].access, [ACCESS_COPY_SOURCE, ACCESS_COMMON]);

        // Streamline COMMON bridge roundtrip.
        let [to_common, from_common] =
            around_layout_raw(fake_ptr, WHOLE, LAYOUT_RENDER_TARGET, LAYOUT_COMMON, SYNC_ALL, ACCESS_COMMON);
        assert_eq!(to_common.layout, [LAYOUT_RENDER_TARGET, LAYOUT_COMMON]);
        assert_eq!(from_common.layout, [LAYOUT_COMMON, LAYOUT_RENDER_TARGET]);
    }

    /// 5. Default-OFF behavior and mutual-exclusion conflict guards against
    /// `VICTORY_NARROW_BARRIERS` and `VICTORY_ALIAS_TARGETS`.
    #[test]
    fn barriers_default_off_and_conflict_guard() {
        assert!(!parse_env_flag(None));
        assert!(!parse_env_flag(Some("")));
        assert!(!parse_env_flag(Some("0")));
        assert!(!parse_env_flag(Some("off")));
        assert!(parse_env_flag(Some("1")));
        assert!(parse_env_flag(Some("on")));
        assert!(parse_env_flag(Some("TRUE")));

        if std::env::var_os(ENV_VAR).is_none() {
            assert!(!requested());
            assert!(!on());
            assert!(!active_or_pending());
        }

        // Conflict matrix.
        assert_eq!(conflicts_legacy(false, true, true), (false, false));
        assert_eq!(conflicts_legacy(true, false, false), (false, false));
        assert_eq!(conflicts_legacy(true, true, false), (true, false));
        assert_eq!(conflicts_legacy(true, false, true), (false, true));
        assert_eq!(conflicts_legacy(true, true, true), (true, true));
    }
}
