//! NVIDIA NVAPI Direct3D 12 CPU-visible video memory (`BAR1` / `ReBAR`) dynamic loader and probe.
//!
//! Used by [`crate::heap_twin`] Tier 2 (`VICTORY_HEAP_TWIN_NVAPI=1` or
//! `VICTORY_HEAP_TWIN_TIER=auto|nvapi`) to allocate CPU-mappable VRAM heaps on any Windows
//! build (including Windows 10 and Windows 11 22H2/23H2 / WDDM 3.1 where native
//! `D3D12_HEAP_TYPE_GPU_UPLOAD` is unavailable).
//!
//! # ABI & Header Provenance (`<ground_truth>`)
//! All interface IDs, calling conventions, version macros, enum flags, and C struct layouts in
//! this module are verified directly against the official open-source NVIDIA NVAPI SDK:
//! - Repository: `https://github.com/NVIDIA/nvapi` (`main` commit
//!   `51e5aae4bc40c3ccd3fb7d4dfd94256e7bfc496e`, R620-Developer SDK, `NVAPI_SDK_VERSION = 62115`).
//! - License: `SPDX-License-Identifier: MIT` (`License.txt`, `nvapi.h`, `nvapi_interface.h`,
//!   `nvapi_lite_common.h`, `nvapi_lite_salstart.h`; Copyright (c) 2019-2026 NVIDIA CORPORATION
//!   & AFFILIATES). Loaded dynamically from the user's `System32\nvapi64.dll` at runtime; no
//!   proprietary binary is shipped or linked statically.

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::{GUID, Interface};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

// ============================================================================
// Verified NVAPI Constants & ABI Definitions (`NVIDIA/nvapi`)
// ============================================================================

/// `NvAPI_Status` (`nvapi_lite_common.h:264`): 32-bit signed C enum returned by `NVAPI_INTERFACE`.
pub(crate) type NvApiStatus = i32;

/// `NVAPI_OK = 0` (`nvapi_lite_common.h:266`).
pub(crate) const NVAPI_OK: NvApiStatus = 0;

/// `NvAPI_ShortString` (`nvapi_lite_common.h:180, 237`): `char[64]`.
const NVAPI_SHORT_STRING_MAX: usize = 64;
type NvApiShortString = [c_char; NVAPI_SHORT_STRING_MAX];

/// `MAKE_NVAPI_VERSION(typeName, ver)` (`nvapi_lite_common.h:248`):
/// `(NvU32)(sizeof(typeName) | ((ver) << 16))`.
pub(crate) const fn make_nvapi_version<T>(ver: u32) -> u32 {
    (std::mem::size_of::<T>() as u32) | (ver << 16)
}

/// Verified `nvapi_QueryInterface` 32-bit function IDs (`NVIDIA/nvapi/nvapi_interface.h`):
/// - `NvAPI_Initialize`: line 32 (`0x0150e828`)
/// - `NvAPI_Unload`: line 33 (`0xd22bdd7e`)
/// - `NvAPI_GetErrorMessage`: line 34 (`0x6c2d048c`)
/// - `NvAPI_SYS_GetDriverAndBranchVersion`: line 40 (`0x2926aaad`)
/// - `NvAPI_D3D12_CreateHeap`: line 300 (`0x5cb397cf`)
/// - `NvAPI_D3D12_CreateHeap2`: line 301 (`0x924be9d6`)
/// - `NvAPI_D3D12_QueryCpuVisibleVidmem`: line 302 (`0x26322bc3`)
/// - `NvAPI_D3D12_CreateCommittedResource`: line 317 (`0x027e98ae`)
pub(crate) const NVAPI_ID_INITIALIZE: u32 = 0x0150_E828;
#[allow(dead_code)]
pub(crate) const NVAPI_ID_UNLOAD: u32 = 0xD22B_DD7E;
pub(crate) const NVAPI_ID_GET_ERROR_MESSAGE: u32 = 0x6C2D_048C;
pub(crate) const NVAPI_ID_SYS_GET_DRIVER_AND_BRANCH_VERSION: u32 = 0x2926_AAAD;
#[allow(dead_code)]
pub(crate) const NVAPI_ID_D3D12_CREATE_HEAP: u32 = 0x5CB3_97CF;
pub(crate) const NVAPI_ID_D3D12_CREATE_HEAP2: u32 = 0x924B_E9D6;
pub(crate) const NVAPI_ID_D3D12_QUERY_CPU_VISIBLE_VIDMEM: u32 = 0x2632_2BC3;
pub(crate) const NVAPI_ID_D3D12_CREATE_COMMITTED_RESOURCE: u32 = 0x027E_98AE;

/// `NV_D3D12_HEAP_FLAGS` (`NVIDIA/nvapi/nvapi.h:14355-14358`):
/// - `NV_D3D12_HEAP_FLAG_NONE = 0`
/// - `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM = 1` ("Hint to create heap in cpuvisible vidmem")
#[allow(dead_code)]
pub(crate) const NV_D3D12_HEAP_FLAG_NONE: u32 = 0;
pub(crate) const NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM: u32 = 1;
/// Alias matching informal prose spelling (`NV_D3D12_HEAP_FLAG_CPU_VISIBLE_VIDEO_MEMORY`);
/// the official `nvapi.h:14357` identifier is [`NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM`] (`= 1`).
#[allow(dead_code)]
pub(crate) const NV_D3D12_HEAP_FLAG_CPU_VISIBLE_VIDEO_MEMORY: u32 =
    NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM;

/// `NV_HEAP_PARAMS_V1` / `NV_HEAP_PARAMS` (`NVIDIA/nvapi/nvapi.h:14360-14369`, `#pragma pack(8)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NvHeapParamsV1 {
    /// Structure version (`NV_HEAP_PARAMS_VER_1 = 0x0001_0008`). Must always be first member.
    pub(crate) version: u32,
    /// Bitmask of `NV_D3D12_HEAP_FLAGS` (`NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM = 1`).
    pub(crate) nv_heap_flags: u32,
}

/// `NV_HEAP_PARAMS_VER_1 = MAKE_NVAPI_VERSION(NV_HEAP_PARAMS_V1, 1)` (`nvapi.h:14366`).
pub(crate) const NV_HEAP_PARAMS_VER_1: u32 = make_nvapi_version::<NvHeapParamsV1>(1);

/// `NV_D3D12_RESOURCE_FLAGS` (`NVIDIA/nvapi/nvapi.h:15666-15670`):
/// - `NV_D3D12_RESOURCE_FLAG_NONE = 0`
/// - `NV_D3D12_RESOURCE_FLAG_HTEX = 1`
/// - `NV_D3D12_RESOURCE_FLAG_CPUVISIBLE_VIDMEM = 2` ("Hint to create resource in cpuvisible vidmem")
#[allow(dead_code)]
pub(crate) const NV_D3D12_RESOURCE_FLAG_NONE: u32 = 0;
#[allow(dead_code)]
pub(crate) const NV_D3D12_RESOURCE_FLAG_HTEX: u32 = 1;
#[allow(dead_code)]
pub(crate) const NV_D3D12_RESOURCE_FLAG_CPUVISIBLE_VIDMEM: u32 = 2;
#[allow(dead_code)]
pub(crate) const NV_D3D12_RESOURCE_FLAG_CPU_VISIBLE_VIDEO_MEMORY: u32 =
    NV_D3D12_RESOURCE_FLAG_CPUVISIBLE_VIDMEM;

/// `NV_RESOURCE_PARAMS_V1` / `NV_RESOURCE_PARAMS` (`NVIDIA/nvapi/nvapi.h:15672-15681`, `#pragma pack(8)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NvResourceParamsV1 {
    /// Structure version (`NV_RESOURCE_PARAMS_VER_1 = 0x0001_0008`). Must always be first member.
    pub(crate) version: u32,
    /// Bitmask of `NV_D3D12_RESOURCE_FLAGS` (`NV_D3D12_RESOURCE_FLAG_CPUVISIBLE_VIDMEM = 2`).
    pub(crate) nv_resource_flags: u32,
}

/// `NV_RESOURCE_PARAMS_VER_1 = MAKE_NVAPI_VERSION(NV_RESOURCE_PARAMS_V1, 1)` (`nvapi.h:15678`).
#[allow(dead_code)]
pub(crate) const NV_RESOURCE_PARAMS_VER_1: u32 = make_nvapi_version::<NvResourceParamsV1>(1);

const _: () = {
    assert!(std::mem::size_of::<NvHeapParamsV1>() == 8);
    assert!(std::mem::align_of::<NvHeapParamsV1>() == 4);
    assert!(NV_HEAP_PARAMS_VER_1 == 0x0001_0008);
    assert!(std::mem::size_of::<NvResourceParamsV1>() == 8);
    assert!(std::mem::align_of::<NvResourceParamsV1>() == 4);
    assert!(NV_RESOURCE_PARAMS_VER_1 == 0x0001_0008);
};

// ============================================================================
// Raw Function Pointer Signatures (`NVAPI_INTERFACE` = `extern NvAPI_Status __cdecl`,
// `nvapi_lite_salstart.h:813`)
// ============================================================================

type QueryInterfaceFn = unsafe extern "C" fn(id: u32) -> *mut c_void;
type InitializeFn = unsafe extern "C" fn() -> NvApiStatus;
type GetErrorMessageFn = unsafe extern "C" fn(nr: NvApiStatus, sz_desc: *mut c_char) -> NvApiStatus;
type GetDriverAndBranchVersionFn =
    unsafe extern "C" fn(p_driver_version: *mut u32, sz_build_branch: *mut c_char) -> NvApiStatus;

/// `NvAPI_D3D12_QueryCpuVisibleVidmem` (`nvapi.h:14404-14406`).
type QueryCpuVisibleVidmemFn = unsafe extern "C" fn(
    p_device: *mut c_void,
    p_total_bytes: *mut u64,
    p_free_bytes: *mut u64,
) -> NvApiStatus;

/// `NvAPI_D3D12_CreateHeap2` (`nvapi.h:14371-14375`).
type CreateHeap2Fn = unsafe extern "C" fn(
    p_device: *mut c_void,
    p_desc: *const D3D12_HEAP_DESC,
    p_nv_heap_params: *const NvHeapParamsV1,
    riid: *const GUID,
    ppv_heap: *mut *mut c_void,
) -> NvApiStatus;

/// `NvAPI_D3D12_CreateCommittedResource` (`nvapi.h:15683-15692`).
type CreateCommittedResourceFn = unsafe extern "C" fn(
    p_device: *mut c_void,
    p_heap_properties: *const D3D12_HEAP_PROPERTIES,
    heap_flags: i32,
    p_desc: *const D3D12_RESOURCE_DESC,
    initial_state: i32,
    p_optimized_clear_value: *const D3D12_CLEAR_VALUE,
    p_nv_resource_params: *const NvResourceParamsV1,
    riid: *const GUID,
    ppv_resource: *mut *mut c_void,
    p_supported: *mut u8,
) -> NvApiStatus;

struct NvapiDispatch {
    /// Retained handle to `nvapi64.dll` for the lifetime of the process (never `FreeLibrary`'d
    /// because Streamline/DLSS and NVIDIA UMD callbacks share NVAPI process state).
    _module: usize,
    driver_version: Option<u32>,
    get_error_message: Option<GetErrorMessageFn>,
    query_cpu_visible_vidmem: QueryCpuVisibleVidmemFn,
    create_heap2: CreateHeap2Fn,
    #[allow(dead_code)]
    create_committed_resource: Option<CreateCommittedResourceFn>,
}

/// Size of the startup capability probe heap (`64 KiB`, standard D3D12 buffer heap alignment).
pub(crate) const PROBE_HEAP_BYTES: u64 = 64 << 10;

/// Minimum decrease in `NvAPI_D3D12_QueryCpuVisibleVidmem::freeBytes` (`32 KiB`, half of the
/// `64 KiB` probe heap) required during [`probe_device`] to prove the NVIDIA UMD physically placed
/// the heap in `BAR1` / `ReBAR` CPU-visible VRAM rather than silently falling back to system `L0`.
pub(crate) const MIN_PROBE_VIDMEM_DELTA_BYTES: u64 = 32 << 10;

#[inline]
pub(crate) const fn probe_delta_confirms_vram(delta_bytes: u64) -> bool {
    delta_bytes >= MIN_PROBE_VIDMEM_DELTA_BYTES
}

/// Queried CPU-visible video memory (`BAR1` / `ReBAR`) capacity and free bytes on an `ID3D12Device`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CpuVisibleVidmem {
    pub(crate) total_bytes: u64,
    pub(crate) free_bytes: u64,
}

impl CpuVisibleVidmem {
    #[inline]
    pub(crate) fn total_mb(self) -> u64 {
        self.total_bytes >> 20
    }

    #[inline]
    pub(crate) fn free_mb(self) -> u64 {
        self.free_bytes >> 20
    }

    /// Above 512 MiB total CPU-visible VRAM implies PCIe Resizable BAR is active (without ReBAR,
    /// discrete GPUs expose a 256 MiB BAR1 aperture).
    #[inline]
    pub(crate) fn rebar_active(self) -> bool {
        self.total_bytes > (512 << 20)
    }
}

/// `D3D12_HEAP_PROPERTIES` layout accepted by `NvAPI_D3D12_CreateHeap2` + placed UAV buffer + `Map`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NvapiHeapPropsMode {
    /// `D3D12_HEAP_TYPE_CUSTOM` + `WRITE_COMBINE` + `MEMORY_POOL_L1` (direct L1 WC when allowed).
    CustomWcL1,
    /// `D3D12_HEAP_TYPE_DEFAULT` promoted to CPU-mappable BAR1 VRAM via `CPUVISIBLE_VIDMEM`.
    Default,
    /// `D3D12_HEAP_TYPE_UPLOAD` (promoted to BAR1 by NVAPI; only usable if runtime allows UAV).
    Upload,
    /// `D3D12_HEAP_TYPE_CUSTOM` + `WRITE_COMBINE` + `MEMORY_POOL_L0` (accepted only if
    /// `QueryCpuVisibleVidmem` proves >= 32 KiB BAR1 charge on probe and >= 25% on full twin).
    CustomWcL0,
}

impl NvapiHeapPropsMode {
    pub(crate) const CANDIDATES: [Self; 4] = [
        Self::CustomWcL1,
        Self::Default,
        Self::Upload,
        Self::CustomWcL0,
    ];

    pub(crate) fn heap_properties(self) -> D3D12_HEAP_PROPERTIES {
        match self {
            Self::CustomWcL1 => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L1,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            },
            Self::Default => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            },
            Self::Upload => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_UPLOAD,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            },
            Self::CustomWcL0 => D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                CreationNodeMask: 1,
                VisibleNodeMask: 1,
            },
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::CustomWcL1 => "CUSTOM(WRITE_COMBINE+L1)+CPUVISIBLE_VIDMEM",
            Self::Default => "DEFAULT+CPUVISIBLE_VIDMEM",
            Self::Upload => "UPLOAD+CPUVISIBLE_VIDMEM",
            Self::CustomWcL0 => "CUSTOM(WRITE_COMBINE+L0)+CPUVISIBLE_VIDMEM",
        }
    }
}

/// Outcome of a successful NVAPI Tier 2 capability & 64 KiB probe on an `ID3D12Device`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NvapiProbeSuccess {
    pub(crate) vidmem: CpuVisibleVidmem,
    pub(crate) driver_version: Option<u32>,
    pub(crate) props_mode: NvapiHeapPropsMode,
    /// Decrease in `free_bytes` observed while the 64 KiB probe heap + mapped UAV buffer were live.
    pub(crate) probe_vidmem_delta_bytes: u64,
}

/// Failure details from an NVAPI Tier 2 probe, carrying any queried `CpuVisibleVidmem` figures so
/// startup logs always report total/free MB even when falling through to Tier 3 / Tier 4.
#[derive(Clone, Debug)]
pub(crate) struct NvapiProbeFailure {
    pub(crate) vidmem: Option<CpuVisibleVidmem>,
    pub(crate) reason: String,
}

pub(crate) fn format_driver_version(version: Option<u32>) -> String {
    match version {
        Some(v) if v > 0 => format!("r{}.{:02}", v / 100, v % 100),
        _ => "unknown".into(),
    }
}

/// Human-readable symbol for common `NvAPI_Status` values (`nvapi_lite_common.h:264-320`).
pub(crate) fn status_name(status: NvApiStatus) -> &'static str {
    match status {
        0 => "NVAPI_OK",
        -1 => "NVAPI_ERROR",
        -2 => "NVAPI_LIBRARY_NOT_FOUND",
        -3 => "NVAPI_NO_IMPLEMENTATION",
        -4 => "NVAPI_API_NOT_INITIALIZED",
        -5 => "NVAPI_INVALID_ARGUMENT",
        -6 => "NVAPI_NVIDIA_DEVICE_NOT_FOUND",
        -8 => "NVAPI_INVALID_HANDLE",
        -9 => "NVAPI_INCOMPATIBLE_STRUCT_VERSION",
        -14 => "NVAPI_INVALID_POINTER",
        -103 => "NVAPI_INVALID_COMBINATION",
        -104 => "NVAPI_NOT_SUPPORTED",
        -130 => "NVAPI_OUT_OF_MEMORY",
        -134 => "NVAPI_INVALID_CALL",
        -136 => "NVAPI_FUNCTION_NOT_FOUND",
        _ => "NVAPI_STATUS_OTHER",
    }
}

fn format_status(get_err: Option<GetErrorMessageFn>, status: NvApiStatus) -> String {
    let sym = status_name(status);
    if let Some(f) = get_err {
        let mut buf: NvApiShortString = [0; NVAPI_SHORT_STRING_MAX];
        // SAFETY: `buf` is a valid 64-byte `NvAPI_ShortString` out-buffer.
        if unsafe { f(status, buf.as_mut_ptr()) } == NVAPI_OK {
            buf[NVAPI_SHORT_STRING_MAX - 1] = 0;
            // SAFETY: explicitly NUL-terminated within `buf`.
            let msg = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy();
            let trimmed = msg.trim();
            if !trimmed.is_empty() {
                return format!("{sym} ({status}: {trimmed})");
            }
        }
    }
    format!("{sym} ({status})")
}

fn dispatch() -> Result<&'static NvapiDispatch, &'static str> {
    static API: OnceLock<Result<NvapiDispatch, String>> = OnceLock::new();
    API.get_or_init(load_nvapi)
        .as_ref()
        .map_err(String::as_str)
}

fn load_nvapi() -> Result<NvapiDispatch, String> {
    #[cfg(target_pointer_width = "64")]
    const DLL_NAME: &str = "nvapi64.dll";
    #[cfg(not(target_pointer_width = "64"))]
    const DLL_NAME: &str = "nvapi.dll";

    let wide_name: Vec<u16> = DLL_NAME.encode_utf16().chain([0]).collect();
    // SAFETY: NUL-terminated UTF-16 DLL name restricted to `%SystemRoot%\System32`.
    let module = unsafe {
        LoadLibraryExW(
            wide_name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        let os_err = std::io::Error::last_os_error();
        return Err(format!("{DLL_NAME} not found in System32 ({os_err})"));
    }

    // SAFETY: `module` is a valid loaded DLL handle; `c"nvapi_QueryInterface"` is NUL-terminated.
    let raw_qi = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
        .ok_or_else(|| format!("{DLL_NAME} does not export nvapi_QueryInterface"))?;
    // SAFETY: `nvapi_QueryInterface` has documented signature `void* (__cdecl*)(unsigned int)`.
    let qi: QueryInterfaceFn = unsafe { std::mem::transmute(raw_qi) };

    let raw_init = unsafe { qi(NVAPI_ID_INITIALIZE) };
    if raw_init.is_null() {
        return Err(format!(
            "nvapi_QueryInterface({NVAPI_ID_INITIALIZE:#010x}) returned NULL for NvAPI_Initialize"
        ));
    }
    // SAFETY: verified ID `0x0150E828` resolves to `NvAPI_Initialize` (`nvapi_interface.h:32`).
    let initialize: InitializeFn = unsafe { std::mem::transmute::<*mut c_void, InitializeFn>(raw_init) };

    let get_error_message = {
        let p = unsafe { qi(NVAPI_ID_GET_ERROR_MESSAGE) };
        (!p.is_null()).then(|| {
            // SAFETY: verified ID `0x6C2D048C` resolves to `NvAPI_GetErrorMessage` (`nvapi_interface.h:34`).
            unsafe { std::mem::transmute::<*mut c_void, GetErrorMessageFn>(p) }
        })
    };

    // SAFETY: `NvAPI_Initialize` takes no arguments and is internally refcounted by `nvapi64.dll`.
    let init_status = unsafe { initialize() };
    if init_status != NVAPI_OK {
        return Err(format!(
            "NvAPI_Initialize failed: {}",
            format_status(get_error_message, init_status)
        ));
    }

    let driver_version = {
        let p = unsafe { qi(NVAPI_ID_SYS_GET_DRIVER_AND_BRANCH_VERSION) };
        if p.is_null() {
            None
        } else {
            // SAFETY: verified ID `0x2926AAAD` resolves to `NvAPI_SYS_GetDriverAndBranchVersion`.
            let get_ver =
                unsafe { std::mem::transmute::<*mut c_void, GetDriverAndBranchVersionFn>(p) };
            let mut ver: u32 = 0;
            let mut branch: NvApiShortString = [0; NVAPI_SHORT_STRING_MAX];
            // SAFETY: valid out-pointers for `u32` and 64-byte `NvAPI_ShortString`.
            (unsafe { get_ver(&raw mut ver, branch.as_mut_ptr()) } == NVAPI_OK).then_some(ver)
        }
    };

    let raw_query_vidmem = unsafe { qi(NVAPI_ID_D3D12_QUERY_CPU_VISIBLE_VIDMEM) };
    if raw_query_vidmem.is_null() {
        return Err(format!(
            "NvAPI_D3D12_QueryCpuVisibleVidmem ({NVAPI_ID_D3D12_QUERY_CPU_VISIBLE_VIDMEM:#010x}) unavailable (requires R465+ driver)"
        ));
    }
    // SAFETY: verified ID `0x26322BC3` resolves to `NvAPI_D3D12_QueryCpuVisibleVidmem` (`nvapi_interface.h:302`).
    let query_cpu_visible_vidmem =
        unsafe { std::mem::transmute::<*mut c_void, QueryCpuVisibleVidmemFn>(raw_query_vidmem) };

    let raw_create_heap2 = unsafe { qi(NVAPI_ID_D3D12_CREATE_HEAP2) };
    if raw_create_heap2.is_null() {
        return Err(format!(
            "NvAPI_D3D12_CreateHeap2 ({NVAPI_ID_D3D12_CREATE_HEAP2:#010x}) unavailable (requires R465+ driver)"
        ));
    }
    // SAFETY: verified ID `0x924BE9D6` resolves to `NvAPI_D3D12_CreateHeap2` (`nvapi_interface.h:301`).
    let create_heap2 = unsafe { std::mem::transmute::<*mut c_void, CreateHeap2Fn>(raw_create_heap2) };

    let create_committed_resource = {
        let p = unsafe { qi(NVAPI_ID_D3D12_CREATE_COMMITTED_RESOURCE) };
        (!p.is_null()).then(|| {
            // SAFETY: verified ID `0x027E98AE` resolves to `NvAPI_D3D12_CreateCommittedResource` (`nvapi_interface.h:317`).
            unsafe { std::mem::transmute::<*mut c_void, CreateCommittedResourceFn>(p) }
        })
    };

    Ok(NvapiDispatch {
        _module: module as usize,
        driver_version,
        get_error_message,
        query_cpu_visible_vidmem,
        create_heap2,
        create_committed_resource,
    })
}

/// Verifies that `device` belongs to an NVIDIA adapter (`VendorId == 0x10DE`) before loading
/// `nvapi64.dll` or passing `ID3D12Device*` into NVAPI D3D12 entry points.
///
/// On AMD (`0x1002`) or Intel (`0x8086`) adapters — including systems with stale `nvapi64.dll`
/// in `System32` or dual-vendor GPUs — this fails fast before [`dispatch`] touches `nvapi64.dll`.
/// On NVIDIA (`0x10DE`), this always succeeds even when `VICTORY_AMD_SAFE=1` is set.
fn ensure_nvidia_device(device: &ID3D12Device) -> Result<(), &'static str> {
    let vendor_id = crate::dxgi::device_vendor_id(device);
    if let Some(reason) =
        crate::dxgi::should_skip_nvapi_for_vendor(vendor_id, crate::dxgi::amd_safe_enabled())
    {
        return Err(reason);
    }
    Ok(())
}

/// Queries total and free CPU-visible video memory (`BAR1` / `ReBAR`) for `device`.
pub(crate) fn query_cpu_visible_vidmem(device: &ID3D12Device) -> Result<CpuVisibleVidmem, String> {
    ensure_nvidia_device(device).map_err(str::to_owned)?;
    let api = dispatch().map_err(str::to_owned)?;
    let mut total_bytes: u64 = 0;
    let mut free_bytes: u64 = 0;
    // SAFETY: `device.as_raw()` is a live `ID3D12Device*`; `total_bytes` and `free_bytes` are valid `u64` out-pointers.
    let status = unsafe {
        (api.query_cpu_visible_vidmem)(
            device.as_raw(),
            &raw mut total_bytes,
            &raw mut free_bytes,
        )
    };
    if status != NVAPI_OK {
        return Err(format!(
            "NvAPI_D3D12_QueryCpuVisibleVidmem failed: {}",
            format_status(api.get_error_message, status)
        ));
    }
    Ok(CpuVisibleVidmem {
        total_bytes,
        free_bytes,
    })
}

/// Creates a buffer-only `ID3D12Heap` of `size_bytes` with `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM`.
pub(crate) fn create_cpu_visible_heap(
    device: &ID3D12Device,
    size_bytes: u64,
    mode: NvapiHeapPropsMode,
) -> Result<ID3D12Heap, String> {
    ensure_nvidia_device(device).map_err(str::to_owned)?;
    let api = dispatch().map_err(str::to_owned)?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: size_bytes,
        Properties: mode.heap_properties(),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let nv_params = NvHeapParamsV1 {
        version: NV_HEAP_PARAMS_VER_1,
        nv_heap_flags: NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM,
    };
    let mut raw_heap: *mut c_void = std::ptr::null_mut();
    let heap_iid = ID3D12Heap::IID;
    // SAFETY: `device` is live, `desc` and `nv_params` are initialized `#[repr(C)]` structs matching
    // `nvapi.h:14360-14375`, `heap_iid` is valid `REFIID`, and `raw_heap` receives an owned COM pointer on `NVAPI_OK`.
    let status = unsafe {
        (api.create_heap2)(
            device.as_raw(),
            &raw const desc,
            &raw const nv_params,
            &raw const heap_iid,
            &raw mut raw_heap,
        )
    };
    if status != NVAPI_OK {
        return Err(format!(
            "NvAPI_D3D12_CreateHeap2({}, {} KiB) failed: {}",
            mode.label(),
            size_bytes >> 10,
            format_status(api.get_error_message, status)
        ));
    }
    if raw_heap.is_null() {
        return Err(format!(
            "NvAPI_D3D12_CreateHeap2({}, {} KiB) returned NVAPI_OK with NULL heap",
            mode.label(),
            size_bytes >> 10
        ));
    }
    // SAFETY: `CreateHeap2` succeeded and wrote a non-null `ID3D12Heap*` with +1 refcount.
    Ok(unsafe { ID3D12Heap::from_raw(raw_heap) })
}

/// Creates a committed buffer resource with `NV_D3D12_RESOURCE_FLAG_CPUVISIBLE_VIDMEM`
/// (`NvAPI_D3D12_CreateCommittedResource`, `nvapi.h:15683-15692`).
///
/// Retained as a verified helper for single-buffer CPU-visible VRAM allocations; `heap_twin` uses
/// [`create_cpu_visible_heap`] (`NvAPI_D3D12_CreateHeap2`) so `port::place_in` can place sub-buffers
/// at arbitrary 64 KiB offsets inside the shared twin heap.
#[allow(dead_code)]
pub(crate) fn create_cpu_visible_committed_buffer(
    device: &ID3D12Device,
    mode: NvapiHeapPropsMode,
    size_bytes: u64,
    resource_flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    ensure_nvidia_device(device).map_err(str::to_owned)?;
    let api = dispatch().map_err(str::to_owned)?;
    let create = api
        .create_committed_resource
        .ok_or_else(|| "NvAPI_D3D12_CreateCommittedResource unavailable".to_owned())?;
    let props = mode.heap_properties();
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size_bytes.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: resource_flags,
    };
    let nv_params = NvResourceParamsV1 {
        version: NV_RESOURCE_PARAMS_VER_1,
        nv_resource_flags: NV_D3D12_RESOURCE_FLAG_CPUVISIBLE_VIDMEM,
    };
    let mut raw_res: *mut c_void = std::ptr::null_mut();
    let res_iid = ID3D12Resource::IID;
    // SAFETY: valid D3D12 descriptors, `NV_RESOURCE_PARAMS_VER_1`, and `res_iid`.
    let status = unsafe {
        create(
            device.as_raw(),
            &raw const props,
            D3D12_HEAP_FLAG_NONE.0,
            &raw const desc,
            initial_state.0,
            std::ptr::null(),
            &raw const nv_params,
            &raw const res_iid,
            &raw mut raw_res,
            std::ptr::null_mut(),
        )
    };
    if status != NVAPI_OK || raw_res.is_null() {
        return Err(format!(
            "NvAPI_D3D12_CreateCommittedResource({}, {} KiB) failed: {}",
            mode.label(),
            size_bytes >> 10,
            format_status(api.get_error_message, status)
        ));
    }
    // SAFETY: `CreateCommittedResource` wrote a non-null `ID3D12Resource*` with +1 refcount.
    Ok(unsafe { ID3D12Resource::from_raw(raw_res) })
}

/// Writes and reads back 4 sentinel `u64` words across a mapped 64 KiB region, draining x86 WC
/// store buffers before reading back, then restores zeroes.
///
/// # Safety
/// `mapped` must point to at least [`PROBE_HEAP_BYTES`] (`65,536`) bytes of writable/readable mapped memory.
pub(crate) unsafe fn verify_mapped_64k(mapped: *mut u8) -> Result<(), String> {
    if mapped.is_null() {
        return Err("Map returned NULL pointer".into());
    }
    if !(mapped as usize).is_multiple_of(std::mem::align_of::<u64>()) {
        return Err(format!("Map pointer {mapped:p} is not 8-byte aligned"));
    }
    const OFFSETS: [usize; 4] = [0, 4096, 32768, (PROBE_HEAP_BYTES as usize) - 8];
    const SEED: u64 = 0x4E56_4150_495F_5432; // "NVAPI_T2"

    for &off in &OFFSETS {
        let expected = SEED ^ (off as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        // SAFETY: `off + 8 <= PROBE_HEAP_BYTES` and `mapped` is 8-byte aligned.
        unsafe {
            std::ptr::write_volatile(mapped.add(off).cast::<u64>(), expected);
        }
    }

    #[cfg(target_arch = "x86_64")]
    // SAFETY: `mfence` is baseline SSE2 on all x86_64 CPUs; drains WC buffers before BAR1 readback.
    unsafe {
        std::arch::x86_64::_mm_mfence();
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);

    let mut mismatch: Option<String> = None;
    for &off in &OFFSETS {
        let expected = SEED ^ (off as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        // SAFETY: `off + 8 <= PROBE_HEAP_BYTES` and `mapped` is 8-byte aligned.
        let actual = unsafe { std::ptr::read_volatile(mapped.add(off).cast::<u64>()) };
        if actual != expected && mismatch.is_none() {
            mismatch = Some(format!(
                "write/read mismatch at +{off:#x}: wrote {expected:#018x}, read {actual:#018x}"
            ));
        }
        // SAFETY: restore zeroed heap invariant across `[0, 64 KiB)`.
        unsafe {
            std::ptr::write_volatile(mapped.add(off).cast::<u64>(), 0);
        }
    }

    #[cfg(target_arch = "x86_64")]
    // SAFETY: flush zero stores out of WC buffers before unmapping.
    unsafe {
        std::arch::x86_64::_mm_sfence();
    }

    match mismatch {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

fn place_uav_probe_buffer(
    device: &ID3D12Device,
    heap: &ID3D12Heap,
    size_bytes: u64,
) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: size_bytes.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let mut placed: Option<ID3D12Resource> = None;
    // SAFETY: `heap` is a live 64 KiB buffer heap; `desc` requests a 64 KiB UAV buffer at offset 0.
    unsafe {
        device.CreatePlacedResource(
            heap,
            0,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut placed,
        )
    }
    .map_err(|e| format!("CreatePlacedResource(UAV, 64 KiB) failed: {e}"))?;
    placed.ok_or_else(|| "CreatePlacedResource returned empty resource".into())
}

/// Probes NVIDIA NVAPI CPU-visible video memory on `device` and validates that `free_bytes >= required_bytes`
/// plus a real 64 KiB `NvAPI_D3D12_CreateHeap2` + UAV `CreatePlacedResource` + `Map` + write/read roundtrip.
pub(crate) fn probe_device(
    device: &ID3D12Device,
    required_bytes: u64,
) -> Result<NvapiProbeSuccess, NvapiProbeFailure> {
    if std::env::var_os("VICTORY_NVAPI_FORCE_FAIL").is_some_and(|v| v == "1") {
        return Err(NvapiProbeFailure {
            vidmem: None,
            reason: "forced failure via VICTORY_NVAPI_FORCE_FAIL=1".into(),
        });
    }
    if let Err(reason) = ensure_nvidia_device(device) {
        return Err(NvapiProbeFailure {
            vidmem: None,
            reason: reason.to_owned(),
        });
    }
    let api = dispatch().map_err(|e| NvapiProbeFailure {
        vidmem: None,
        reason: e.to_owned(),
    })?;

    let vidmem = query_cpu_visible_vidmem(device).map_err(|reason| NvapiProbeFailure {
        vidmem: None,
        reason,
    })?;

    if vidmem.total_bytes == 0 {
        return Err(NvapiProbeFailure {
            vidmem: Some(vidmem),
            reason: "NvAPI_D3D12_QueryCpuVisibleVidmem reported total_bytes=0".into(),
        });
    }

    if vidmem.free_bytes < required_bytes {
        return Err(NvapiProbeFailure {
            vidmem: Some(vidmem),
            reason: format!(
                "insufficient CPU-visible VRAM: free={} MiB ({} B) < required={} MiB ({} B) out of total={} MiB (ReBAR={})",
                vidmem.free_mb(),
                vidmem.free_bytes,
                required_bytes.div_ceil(1 << 20),
                required_bytes,
                vidmem.total_mb(),
                vidmem.rebar_active()
            ),
        });
    }

    let mut errors: Vec<String> = Vec::new();
    for mode in NvapiHeapPropsMode::CANDIDATES {
        let before_mode = query_cpu_visible_vidmem(device).unwrap_or(vidmem);
        let heap = match create_cpu_visible_heap(device, PROBE_HEAP_BYTES, mode) {
            Ok(h) => h,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let buffer = match place_uav_probe_buffer(device, &heap, PROBE_HEAP_BYTES) {
            Ok(b) => b,
            Err(e) => {
                errors.push(format!("{}: {e}", mode.label()));
                drop(heap);
                continue;
            }
        };

        let mut mapped_ptr: *mut c_void = std::ptr::null_mut();
        let no_read = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: `buffer` is a live 64 KiB buffer in a CPU-mappable heap.
        if let Err(e) = unsafe { buffer.Map(0, Some(&no_read), Some(&mut mapped_ptr)) } {
            errors.push(format!("{}: Map(64 KiB) failed: {e}", mode.label()));
            drop(buffer);
            drop(heap);
            continue;
        }

        // SAFETY: `Map` succeeded for a `PROBE_HEAP_BYTES` (64 KiB) buffer; `Unmap` runs unconditionally below.
        let rw_res = unsafe { verify_mapped_64k(mapped_ptr.cast::<u8>()) };
        let during_vidmem = query_cpu_visible_vidmem(device);
        let written_none = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: paired with successful `Map(0, ...)` above before `buffer` and `heap` are dropped.
        unsafe {
            buffer.Unmap(0, Some(&written_none));
        }
        drop(buffer);
        drop(heap);

        match rw_res {
            Ok(()) => match during_vidmem {
                Ok(d) => {
                    let delta = before_mode.free_bytes.saturating_sub(d.free_bytes);
                    if probe_delta_confirms_vram(delta) {
                        return Ok(NvapiProbeSuccess {
                            vidmem,
                            driver_version: api.driver_version,
                            props_mode: mode,
                            probe_vidmem_delta_bytes: delta,
                        });
                    }
                    errors.push(format!(
                        "{}: 64 KiB R/W passed, but CpuVisibleVidmem delta={} B < {} B minimum (driver placed heap in system L0, not BAR1 VRAM)",
                        mode.label(),
                        delta,
                        MIN_PROBE_VIDMEM_DELTA_BYTES
                    ));
                }
                Err(q_err) => {
                    errors.push(format!(
                        "{}: post-Map QueryCpuVisibleVidmem failed ({q_err}); cannot confirm BAR1 VRAM placement",
                        mode.label()
                    ));
                }
            },
            Err(e) => {
                errors.push(format!("{}: {e}", mode.label()));
            }
        }
    }

    Err(NvapiProbeFailure {
        vidmem: Some(vidmem),
        reason: format!(
            "all 64 KiB BAR1-verified UAV+Map probes failed: [{}]",
            errors.join("; ")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_order_and_probe_vram_delta_gate() {
        assert_eq!(
            NvapiHeapPropsMode::CANDIDATES,
            [
                NvapiHeapPropsMode::CustomWcL1,
                NvapiHeapPropsMode::Default,
                NvapiHeapPropsMode::Upload,
                NvapiHeapPropsMode::CustomWcL0,
            ]
        );
        assert_eq!(
            NvapiHeapPropsMode::Default.label(),
            "DEFAULT+CPUVISIBLE_VIDMEM"
        );
        assert_eq!(
            NvapiHeapPropsMode::Default.heap_properties().Type,
            D3D12_HEAP_TYPE_DEFAULT
        );

        // Silent `L0` placement (`delta == 0` or `< 32 KiB`) must NEVER pass the BAR1 VRAM gate.
        assert!(!probe_delta_confirms_vram(0));
        assert!(!probe_delta_confirms_vram((32 << 10) - 1));
        assert!(probe_delta_confirms_vram(32 << 10));
        assert!(probe_delta_confirms_vram(64 << 10));
    }

    #[test]
    fn official_nvapi_struct_versions_and_ids_match_headers() {
        // Verified against `NVIDIA/nvapi` (`51e5aae4bc40c3ccd3fb7d4dfd94256e7bfc496e`):
        assert_eq!(std::mem::size_of::<NvHeapParamsV1>(), 8);
        assert_eq!(NV_HEAP_PARAMS_VER_1, 0x0001_0008);
        assert_eq!(NV_D3D12_HEAP_FLAG_NONE, 0);
        assert_eq!(NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM, 1);

        assert_eq!(std::mem::size_of::<NvResourceParamsV1>(), 8);
        assert_eq!(NV_RESOURCE_PARAMS_VER_1, 0x0001_0008);
        assert_eq!(NV_D3D12_RESOURCE_FLAG_NONE, 0);
        assert_eq!(NV_D3D12_RESOURCE_FLAG_HTEX, 1);
        assert_eq!(NV_D3D12_RESOURCE_FLAG_CPUVISIBLE_VIDMEM, 2);

        assert_eq!(NVAPI_ID_INITIALIZE, 0x0150_E828);
        assert_eq!(NVAPI_ID_UNLOAD, 0xD22B_DD7E);
        assert_eq!(NVAPI_ID_GET_ERROR_MESSAGE, 0x6C2D_048C);
        assert_eq!(NVAPI_ID_SYS_GET_DRIVER_AND_BRANCH_VERSION, 0x2926_AAAD);
        assert_eq!(NVAPI_ID_D3D12_CREATE_HEAP, 0x5CB3_97CF);
        assert_eq!(NVAPI_ID_D3D12_CREATE_HEAP2, 0x924B_E9D6);
        assert_eq!(NVAPI_ID_D3D12_QUERY_CPU_VISIBLE_VIDMEM, 0x2632_2BC3);
        assert_eq!(NVAPI_ID_D3D12_CREATE_COMMITTED_RESOURCE, 0x027E_98AE);
    }

    #[test]
    fn mapped_64k_probe_roundtrips_and_restores_zeroes() {
        let mut backing = vec![0u64; (PROBE_HEAP_BYTES as usize) / 8];
        // SAFETY: `backing` is 8-byte aligned and exactly `PROBE_HEAP_BYTES` (64 KiB) long.
        let res = unsafe { verify_mapped_64k(backing.as_mut_ptr().cast::<u8>()) };
        assert_eq!(res, Ok(()));
        assert!(backing.iter().all(|&w| w == 0));

        // Null pointer must be rejected cleanly without dereferencing.
        // SAFETY: null is checked before any dereference.
        assert!(unsafe { verify_mapped_64k(std::ptr::null_mut()) }.is_err());
    }

    #[test]
    fn rebar_detection_and_driver_formatting() {
        let bar_256m = CpuVisibleVidmem {
            total_bytes: 256 << 20,
            free_bytes: 212 << 20,
        };
        assert!(!bar_256m.rebar_active());
        assert_eq!(bar_256m.total_mb(), 256);
        assert_eq!(bar_256m.free_mb(), 212);

        let rebar_12g = CpuVisibleVidmem {
            total_bytes: 12_288 << 20,
            free_bytes: 11_900 << 20,
        };
        assert!(rebar_12g.rebar_active());
        assert_eq!(rebar_12g.total_mb(), 12_288);

        assert_eq!(format_driver_version(Some(56636)), "r566.36");
        assert_eq!(format_driver_version(None), "unknown");
        assert_eq!(status_name(NVAPI_OK), "NVAPI_OK");
        assert_eq!(status_name(-104), "NVAPI_NOT_SUPPORTED");
    }

    #[test]
    fn non_nvidia_vendor_skips_nvapi_while_nvidia_is_never_skipped() {
        use crate::dxgi::{VENDOR_AMD, VENDOR_INTEL, VENDOR_NVIDIA, should_skip_nvapi_for_vendor};

        // NVIDIA (`0x10DE`) is never skipped, regardless of `VICTORY_AMD_SAFE`.
        assert_eq!(should_skip_nvapi_for_vendor(Some(VENDOR_NVIDIA), false), None);
        assert_eq!(should_skip_nvapi_for_vendor(Some(VENDOR_NVIDIA), true), None);

        // AMD (`0x1002`) and Intel (`0x8086`) always skip before `LoadLibraryExW("nvapi64.dll")`;
        // unverified `None` never falsely blocks NVAPI on NVIDIA.
        let amd_reason = should_skip_nvapi_for_vendor(Some(VENDOR_AMD), false).unwrap();
        assert!(amd_reason.contains("0x1002"));
        assert!(should_skip_nvapi_for_vendor(Some(VENDOR_INTEL), false).is_some());
        assert_eq!(should_skip_nvapi_for_vendor(None, true), None);
        assert_eq!(should_skip_nvapi_for_vendor(None, false), None);
    }
}
