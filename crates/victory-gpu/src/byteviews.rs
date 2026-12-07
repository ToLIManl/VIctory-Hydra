//! Buffer shader resource views by byte offset.
//!
//! `ID3D12Device::CreateShaderResourceView` places a buffer view by element
//! and, on Microsoft's runtime, takes none that ends past the buffer's
//! first 4 GiB: it removes the device (DXGI_ERROR_INVALID_CALL), with or
//! without the debug layer, for raw, typed and structured views alike
//! (measured on D3D12Core 10.0.26100.9278 and on the Agility SDK's
//! 1.620.2; a raw view ending at byte
//! 0xFFFFFFC0 is taken, one ending at 0xFFFFFFF0 is not; unordered access
//! views are not held to it; vkd3d-proton takes any). A view inside a
//! host copy longer than 4 GiB needs a byte offset.
//!
//! `ID3D12Device15::TryCreateShaderResourceView` with
//! `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET` places the view by a 64-bit
//! byte offset and size (Microsoft's `D3D12RevisedCreateViews.md`), is
//! taken anywhere in the buffer, and answers a view it refuses with an
//! error in place of the removal. It needs the Agility SDK's runtime
//! (`D3D12Core.dll` 1.620+) and a driver that reports
//! `D3D12_OPTIONS22.CreateByteOffsetViewsSupported`. Where the device has
//! it and `VICTORY_LS_BYTEVIEWS=1` is enabled, every buffer view is made
//! that way; where it has not, views ending past 4 GiB (`0xFFFF_FFC0`) are
//! guarded with a null SRV rather than crashing the device.
//!
//! `VICTORY_BYTE_VIEWS=0` or `LARP_BYTE_VIEWS=0` overrides byte-offset
//! creation off for A/B comparison while keeping `VICTORY_LS_BYTEVIEWS=1`'s
//! 4 GiB null guard active.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R32_TYPELESS};
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// `ID3D12Device15`.
const DEVICE15: GUID = GUID::from_u128(0x76cff76f_1e9b_4450_8cdc_34f1af788e5b);
/// `D3D12_FEATURE_D3D12_OPTIONS22`.
const OPTIONS22: D3D12_FEATURE = D3D12_FEATURE(65);
/// `D3D12_SRV_DIMENSION_BUFFER_BYTE_OFFSET`.
const BYTE_OFFSET: D3D12_SRV_DIMENSION = D3D12_SRV_DIMENSION(12);
/// Highest end byte Microsoft's element-based `CreateShaderResourceView` accepts
/// before removing the device (`DXGI_ERROR_INVALID_CALL`).
pub(crate) const MAX_ELEMENT_SRV_END: u64 = 0xFFFF_FFC0;

/// `D3D12_SHADER_RESOURCE_VIEW_DESC` with its `D3D12_BUFFER_SRV_BYTE_OFFSET`.
#[repr(C)]
struct Desc {
    format: DXGI_FORMAT,
    dimension: D3D12_SRV_DIMENSION,
    mapping: u32,
    offset: u64,
    size: u64,
    stride: u32,
    flags: D3D12_BUFFER_SRV_FLAGS,
}
const _: () = assert!(size_of::<Desc>() == size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());

type TryCreate = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *const Desc,
    D3D12_CPU_DESCRIPTOR_HANDLE,
) -> HRESULT;

/// The device as `ID3D12Device15`, with its `TryCreateShaderResourceView`.
struct ByOffset {
    device: IUnknown,
    create: TryCreate,
}
// SAFETY: a D3D12 device is free-threaded.
unsafe impl Send for ByOffset {}
// SAFETY: as above.
unsafe impl Sync for ByOffset {}

static CNT_BY_OFFSET: AtomicU64 = AtomicU64::new(0);
static CNT_BY_ELEMENT: AtomicU64 = AtomicU64::new(0);
static CNT_NULL_OVER_4GIB: AtomicU64 = AtomicU64::new(0);
static CNT_REFUSED: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StatsDelta {
    pub(crate) by_offset: u64,
    pub(crate) by_element: u64,
    pub(crate) null_over_4gib: u64,
    pub(crate) refused: u64,
}

/// Delta of byteviews counters since the previous call (1 Hz `LS:STAGE` report).
pub(crate) fn stats_delta() -> StatsDelta {
    StatsDelta {
        by_offset: CNT_BY_OFFSET.swap(0, Relaxed),
        by_element: CNT_BY_ELEMENT.swap(0, Relaxed),
        null_over_4gib: CNT_NULL_OVER_4GIB.swap(0, Relaxed),
        refused: CNT_REFUSED.swap(0, Relaxed),
    }
}

/// Whether the buffer view `[offset, offset + size)` ends past Microsoft's 4 GiB
/// element-based `CreateShaderResourceView` limit (`0xFFFF_FFC0`).
#[inline]
pub(crate) const fn exceeds_element_limit(offset: u64, size: u64) -> bool {
    offset.saturating_add(size) > MAX_ELEMENT_SRV_END
}

/// Pure helper computing `(offset, size)` in bytes from an element-based buffer SRV.
#[inline]
pub(crate) const fn byte_range(first_element: u64, num_elements: u32, element: u64) -> (u64, u64) {
    (
        first_element.saturating_mul(element),
        (num_elements as u64).saturating_mul(element),
    )
}

/// Asked of the host device once, and said.
fn by_offset(device: &ID3D12Device) -> Option<&'static ByOffset> {
    if !victory_core::larp_bus::ls_byteviews_on() {
        return None;
    }
    static BY_OFFSET: OnceLock<Option<ByOffset>> = OnceLock::new();
    BY_OFFSET
        .get_or_init(|| {
            if std::env::var("VICTORY_BYTE_VIEWS")
                .or_else(|_| std::env::var("LARP_BYTE_VIEWS"))
                .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "OFF"))
            {
                tracing::info!(
                    "buffer views by byte offset: off (VICTORY_BYTE_VIEWS=0), every buffer view is made by element"
                );
                return None;
            }
            // `D3D12_FEATURE_DATA_D3D12_OPTIONS22`: BOOL ShaderExecutionReorderingActuallyReorders,
            // BOOL CreateByteOffsetViewsSupported, UINT Max1DDispatchSize, UINT Max1DDispatchMeshSize.
            let mut options = [0i32; 4];
            // SAFETY: writes `options` of the given size.
            let asked = unsafe {
                device.CheckFeatureSupport(
                    OPTIONS22,
                    options.as_mut_ptr().cast(),
                    size_of_val(&options) as u32,
                )
            };
            let supported = asked.is_ok() && options[1] != 0;
            let mut raw: *mut c_void = std::ptr::null_mut();
            // SAFETY: a live device; `raw` takes a reference of its own.
            let device15 = unsafe { device.query(&DEVICE15, &mut raw) }
                .ok()
                .ok()
                .filter(|()| !raw.is_null())
                // SAFETY: the reference `query` gave.
                .map(|()| unsafe { IUnknown::from_raw(raw) });
            tracing::info!(
                device15 = device15.is_some(),
                asked = ?asked.as_ref().err(),
                supported,
                "buffer views by byte offset (ID3D12Device15, D3D12_OPTIONS22): without them a view ending past a \
                 buffer's first 4 GiB is refused by Microsoft's runtime, which removes the device"
            );
            let device = device15.filter(|_| supported)?;
            // `ID3D12Device15` adds RegisterTrimNotificationCallback,
            // UnregisterTrimNotificationCallback and then
            // TryCreateShaderResourceView to `ID3D12Device14`'s methods.
            let index = size_of::<ID3D12Device14_Vtbl>() / size_of::<usize>() + 2;
            // SAFETY: a COM object's first word is its table of methods,
            // which for this interface has more than `index` entries.
            let create = unsafe { *(*device.as_raw().cast::<*const TryCreate>()).add(index) };
            Some(ByOffset { device, create })
        })
        .as_ref()
}

/// The buffer view `desc` (dimension BUFFER) of `buffer` into the slot `at`:
/// by byte offset where `VICTORY_LS_BYTEVIEWS=1` and the device has it, else by
/// element (with a >4 GiB null-SRV guard when `VICTORY_LS_BYTEVIEWS=1`).
/// `element` is the bytes of one of its elements (4 for a raw view, the stride
/// of a structured one, the format's size of a typed one). A view the runtime
/// refuses by byte offset leaves the slot as it was, said once.
pub(crate) fn srv(
    device: &ID3D12Device,
    buffer: &ID3D12Resource,
    desc: &D3D12_SHADER_RESOURCE_VIEW_DESC,
    element: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if !victory_core::larp_bus::ls_byteviews_on() {
        // SAFETY: a live buffer and a slot of a heap of ours.
        unsafe { device.CreateShaderResourceView(buffer, Some(desc), at) };
        return;
    }
    // SAFETY: the caller's view is a buffer's.
    let view = unsafe { desc.Anonymous.Buffer };
    let (offset, size) = byte_range(view.FirstElement, view.NumElements, element);
    let Some(by_offset) = by_offset(device).filter(|_| element > 0) else {
        if element > 0 && exceeds_element_limit(offset, size) {
            let prev = CNT_NULL_OVER_4GIB.fetch_add(1, Relaxed);
            if prev == 0 {
                tracing::warn!(
                    format = desc.Format.0,
                    offset = format_args!("{offset:#x}"),
                    size = format_args!("{size:#x}"),
                    "byteviews: ID3D12Device15 unavailable and buffer SRV ends past 4 GiB (0xFFFF_FFC0); \
                     substituting null SRV to prevent DXGI_ERROR_INVALID_CALL device removal (said once; counted)"
                );
            }
            let null_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 1,
                        StructureByteStride: 0,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                    },
                },
            };
            // SAFETY: null resource + valid raw buffer SRV desc into a slot of a heap of ours.
            unsafe { device.CreateShaderResourceView(None, Some(&null_desc), at) };
            return;
        }
        CNT_BY_ELEMENT.fetch_add(1, Relaxed);
        // SAFETY: a live buffer and a slot of a heap of ours.
        unsafe { device.CreateShaderResourceView(buffer, Some(desc), at) };
        return;
    };
    let by_bytes = Desc {
        format: desc.Format,
        dimension: BYTE_OFFSET,
        mapping: desc.Shader4ComponentMapping,
        offset,
        size,
        stride: view.StructureByteStride,
        flags: view.Flags,
    };
    // SAFETY: the device's own method, a live buffer, a slot of a heap of ours.
    let made =
        unsafe { (by_offset.create)(by_offset.device.as_raw(), buffer.as_raw(), &by_bytes, at) };
    if made.is_ok() {
        CNT_BY_OFFSET.fetch_add(1, Relaxed);
    } else {
        let prev = CNT_REFUSED.fetch_add(1, Relaxed);
        if prev == 0 {
            tracing::warn!(
                error = %windows::core::Error::from(made),
                format = desc.Format.0,
                offset = format_args!("{:#x}", by_bytes.offset),
                size = format_args!("{:#x}", by_bytes.size),
                stride = by_bytes.stride,
                flags = by_bytes.flags.0,
                "buffer view by byte offset: refused, its slot is left as it was (said once; counted)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desc_layout_and_constants_match_d3d12_device15() {
        assert_eq!(size_of::<Desc>(), size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>());
        assert_eq!(OPTIONS22.0, 65);
        assert_eq!(BYTE_OFFSET.0, 12);
        assert_eq!(MAX_ELEMENT_SRV_END, 0xFFFF_FFC0);
    }

    #[test]
    fn exceeds_element_limit_catches_past_4gib_boundary() {
        assert!(!exceeds_element_limit(0, 0xFFFF_FFC0));
        assert!(exceeds_element_limit(0, 0xFFFF_FFF0));
        assert!(exceeds_element_limit(0xFFFF_FFC0, 4));
        assert!(exceeds_element_limit(1u64 << 32, 64));
        assert_eq!(byte_range(16, 64, 4), (64, 256));
        assert_eq!(byte_range(1u64 << 30, 16, 4), (1u64 << 32, 64));
    }

    #[test]
    fn ls_byteviews_defaults_off() {
        if std::env::var_os("VICTORY_LS_BYTEVIEWS").is_none() {
            assert!(!victory_core::larp_bus::ls_byteviews_on());
        }
    }
}
