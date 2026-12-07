//! Host textures for the textures the title places, cut from heaps that
//! stay.
//!
//! A committed texture is an allocation of the graphics kernel's on
//! Microsoft's runtime, and the title places textures by the thousand a
//! second while it streams: a capture of a drive had 171,774 of them in
//! 150 s at 0.31 ms each on the title's render thread, 72% of the time of
//! its long frames. A texture placed in a heap that
//! is there already asks the kernel for nothing.
//!
//! The heaps and their pieces are D3D12 Memory Allocator's (`d3d12ma/`,
//! built by `build.rs`), behind the functions here: heaps of [`BLOCK`]
//! bytes in three pools of the layer's, by what they may hold
//! (`d3d12ma/shim.cpp` has why the pools are the layer's and their heaps of
//! one size), and a piece taken back when the host destroys the texture
//! placed in it (the piece is the texture's private data).
//!
//! Whether a heap may be made for a texture is the budget's word
//! (`crate::cardmem::may_grow`): while the card's use with one more heap is
//! at or under the target, it may; from there a texture takes free space of
//! the heaps there are, which `crate::mips` holds free by dropping kept
//! textures. A texture that finds no room there has a heap made all the
//! same, counted: it is one the title shows. A texture larger than a heap
//! has a heap of its own, counted.
//!
//! A texture that takes 128 KiB or less at the default 64 KiB is placed
//! on 4 KiB instead where the host allows it and it then takes less
//! (`d3d12ma/shim.cpp` `on_4k`): the title streams tens of thousands of
//! textures smaller than 64 KiB, and at the default each takes that. They
//! have heaps of their own, so that their coming and going leaves the
//! larger textures' heaps whole spaces.
//! Counted with the budget's line (`crate::cardmem`).
//!
//! The layer lets a texture go only once the submissions that name
//! it have finished, so a piece is not taken again while the card may use
//! it. A piece holds what the texture before it held: the levels a
//! placement shows are uploaded before they are read
//! (`crate::ls_texevents`). Because D3D12MA allocates non-zeroed heaps,
//! `VICTORY_LS_TEXHEAP` requires `VICTORY_LS_SLOTFREE=1` (enforced by
//! `victory_core::larp_bus::ls_texheap_on`).

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DESC, D3D12_RESOURCE_STATES, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter, IDXGIFactory4};
use windows::core::{HRESULT, Interface};

unsafe extern "C" {
    fn victory_d3d12ma_create(device: *mut c_void, adapter: *mut c_void, block: u64, heaps: *mut *mut c_void) -> HRESULT;
    fn victory_d3d12ma_texture(
        heaps: *mut c_void,
        device: *mut c_void,
        desc: *const D3D12_RESOURCE_DESC,
        state: i32,
        grow: i32,
        texture: *mut *mut c_void,
        bytes: *mut u64,
        how: *mut u32,
        saved: *mut u64,
    ) -> HRESULT;
    fn victory_d3d12ma_bytes(heaps: *mut c_void, all: *mut u64, taken: *mut u64);
    fn victory_d3d12ma_blocks(heaps: *mut c_void, count: *mut u64, bytes: *mut u64);
}

/// The size of a heap of the pools': textures of up to this are cut from
/// such heaps (the allocator's own default size for its heaps).
pub(crate) const BLOCK: u64 = 64 << 20;

/// The allocator and its pools (the shim's `Heaps`), kept for the run.
struct Allocator(*mut c_void);
// SAFETY: D3D12 Memory Allocator's allocator is made for use from any
// thread (its own locks).
unsafe impl Send for Allocator {}
// SAFETY: as above.
unsafe impl Sync for Allocator {}

static ALLOCATOR: OnceLock<Option<Allocator>> = OnceLock::new();

/// Per-second counters for `LS:TEXHEAP` (Section 10 logging).
static SEC_PLACED: AtomicU64 = AtomicU64::new(0);
static SEC_SMALL: AtomicU64 = AtomicU64::new(0);
static SEC_SMALL_SAVED: AtomicU64 = AtomicU64::new(0);
static SEC_PAST_TARGET: AtomicU64 = AtomicU64::new(0);
static SEC_OWN_HEAP: AtomicU64 = AtomicU64::new(0);
static REFUSED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Whether D3D12MA placed texture heaps are active (requires `VICTORY_LS_TEXHEAP=1`
/// or inherited from `VICTORY_LS_TEXEVENTS=1`, AND `VICTORY_LS_SLOTFREE=1`).
#[inline]
pub(crate) fn on() -> bool {
    victory_core::larp_bus::ls_texheap_on()
}

/// Emits the one-time startup line when `VICTORY_LS_TEXHEAP` is active.
pub(crate) fn init() {
    if !on() {
        return;
    }
    if victory_core::larp_bus::take_ls_texheap_startup_log() {
        tracing::info!(
            block_mb = BLOCK >> 20,
            pools = 3,
            small_alignment_kib = 4,
            "VICTORY_LS_TEXHEAP on: placed host textures cut from {} MiB D3D12MA heaps (3 pools incl. 4 KiB small-texture pool, slotfree verified)",
            BLOCK >> 20
        );
    }
}

fn allocator(host: &crate::host::Host) -> Option<&'static Allocator> {
    if !on() {
        return None;
    }
    init();
    ALLOCATOR
        .get_or_init(|| {
            // SAFETY: plain queries and object creation; the allocator
            // holds the device and the adapter it is given.
            let made = unsafe {
                (|| -> windows::core::Result<Allocator> {
                    let adapter: IDXGIAdapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
                        .EnumAdapterByLuid(host.device.GetAdapterLuid())?;
                    let mut allocator = std::ptr::null_mut();
                    victory_d3d12ma_create(host.device.as_raw(), adapter.as_raw(), BLOCK, &mut allocator).ok()?;
                    Ok(Allocator(allocator))
                })()
            };
            match made {
                Ok(allocator) => {
                    tracing::info!(
                        "placed textures: host textures cut from D3D12 Memory Allocator's heaps of {} MB in the \
                         layer's pools, a heap made while the card's budget allows",
                        BLOCK >> 20
                    );
                    Some(allocator)
                }
                Err(e) => {
                    tracing::error!(error = %e, "placed textures: no allocator for their host textures: none is made");
                    None
                }
            }
        })
        .as_ref()
}

/// A host texture of `desc` (the host's layout) in `state`, placed in a
/// piece of a heap of the allocator's (module comment: whether one may be
/// made for it). `None`, said once, if the allocator or the host refuses
/// it.
#[track_caller]
pub(crate) fn texture(
    host: &crate::host::Host,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    let allocator = allocator(host)?;
    let mut texture = std::ptr::null_mut();
    let (mut bytes, mut how, mut saved) = (0u64, 0u32, 0u64);
    let grow = crate::cardmem::may_grow(BLOCK);
    // SAFETY: the allocator and the device are live; `desc` is a whole
    // description the caller holds; the out pointers are ours.
    let made = unsafe {
        victory_d3d12ma_texture(
            allocator.0,
            host.device.as_raw(),
            desc,
            state.0,
            grow.into(),
            &mut texture,
            &mut bytes,
            &mut how,
            &mut saved,
        )
    };
    if made.is_err() || texture.is_null() {
        let count = REFUSED_TOTAL.fetch_add(1, Relaxed) + 1;
        if count == 1 {
            tracing::warn!(
                error = %windows::core::Error::from(made),
                bytes,
                "placed textures: a host texture could not be placed in a heap: none is made (said once; repeats counted in LS:TEXHEAP)"
            );
        }
        return None;
    }
    match how & 3 {
        1 => {
            crate::cardmem::add(crate::cardmem::PAST_TARGET, 1);
            SEC_PAST_TARGET.fetch_add(1, Relaxed);
        }
        2 => {
            crate::cardmem::add(crate::cardmem::OWN_HEAP, 1);
            SEC_OWN_HEAP.fetch_add(1, Relaxed);
        }
        _ => {}
    }
    crate::cardmem::add(crate::cardmem::PLACED, 1);
    SEC_PLACED.fetch_add(1, Relaxed);
    if how & 4 != 0 {
        crate::cardmem::add(crate::cardmem::PLACED_SMALL, 1);
        crate::cardmem::add(crate::cardmem::PLACED_SMALL_SAVED, saved);
        SEC_SMALL.fetch_add(1, Relaxed);
        SEC_SMALL_SAVED.fetch_add(saved, Relaxed);
    }
    crate::made::at("texture placed in a heap", bytes);
    // SAFETY: a reference the call gave us.
    Some(unsafe { ID3D12Resource::from_raw(texture) })
}

/// The bytes of the heaps on the card and, of them, those in pieces taken
/// (the allocator's own counts); `None` before the first texture. A piece
/// given back is free space of its heap, for the next texture: the heap
/// itself goes back to the system only when it is empty, so letting
/// textures go lowers the second figure and, as a rule, not the card's
/// memory in use.
pub(crate) fn bytes() -> Option<[u64; 2]> {
    if !on() {
        return None;
    }
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut heaps, mut taken) = (0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe { victory_d3d12ma_bytes(allocator.0, &mut heaps, &mut taken) };
    Some([heaps, taken])
}

/// The pools' heaps, their count and bytes, and the bytes of all the
/// allocator's heaps (the rest are heaps of one texture); `None` before
/// the first texture. A pass over the heaps: for a line, not a frame.
pub(crate) fn blocks() -> Option<[u64; 3]> {
    if !on() {
        return None;
    }
    let allocator = ALLOCATOR.get()?.as_ref()?;
    let (mut count, mut pooled, mut all, mut taken) = (0u64, 0u64, 0u64, 0u64);
    // SAFETY: the allocator is live for the run; the out pointers are ours.
    unsafe {
        victory_d3d12ma_blocks(allocator.0, &mut count, &mut pooled);
        victory_d3d12ma_bytes(allocator.0, &mut all, &mut taken);
    }
    Some([count, pooled, all])
}

/// 1 Hz telemetry line for `diag_log::raw_line("LS:TEXHEAP", ...)` when active.
pub(crate) fn log_1s() -> Option<String> {
    if !on() {
        return None;
    }
    let [heaps, taken] = bytes().unwrap_or([0, 0]);
    let [blocks_n, pooled, _all] = blocks().unwrap_or([0, 0, 0]);
    let placed = SEC_PLACED.swap(0, Relaxed);
    let small = SEC_SMALL.swap(0, Relaxed);
    let small_saved = SEC_SMALL_SAVED.swap(0, Relaxed);
    let past_target = SEC_PAST_TARGET.swap(0, Relaxed);
    let own_heap = SEC_OWN_HEAP.swap(0, Relaxed);
    let refused = REFUSED_TOTAL.load(Relaxed);
    let free = heaps.saturating_sub(taken);
    Some(format!(
        "heaps={}mb taken={}mb free={}mb blocks={} pooled={}mb placed_1s={} small_4k={} saved_kib={} past_target={} own_heap={} refused={}",
        heaps >> 20,
        taken >> 20,
        free >> 20,
        blocks_n,
        pooled >> 20,
        placed,
        small,
        small_saved >> 10,
        past_target,
        own_heap,
        refused,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texheap_defaults_off_and_constants_match_upstream() {
        assert_eq!(BLOCK, 64 << 20);
        if std::env::var_os("VICTORY_LS_TEXHEAP").is_none()
            && std::env::var_os("VICTORY_LS_TEXEVENTS").is_none()
        {
            assert!(!on());
            assert_eq!(bytes(), None);
            assert_eq!(blocks(), None);
            assert!(log_1s().is_none());
        }
    }
}
