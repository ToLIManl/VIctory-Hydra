//! The DXGI side of the device: one adapter with one output, reached from
//! the device by interface query. Tables follow the PC interfaces' order
//! (IUnknown, the object methods, then each interface's methods).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{
    self, ADAPTER, DXGI_DEVICE, E_INVALIDARG, FACTORY, HRESULT, Iid, MORE_DATA, NOT_FOUND, OUTPUT,
    Object, S_OK, Table, This, guid,
};

/// The DXGI device interfaces, base first (as on PC).
pub(crate) const DEVICE_IIDS: [Iid; 3] = [
    guid(
        0x54ec77fa,
        0x1377,
        0x44e6,
        [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
    ),
    guid(
        0x77db970f,
        0x6276,
        0x48ba,
        [0xba, 0x28, 0x07, 0x01, 0x43, 0xb4, 0x39, 0x2c],
    ),
    guid(
        0x05008617,
        0xfbfd,
        0x4051,
        [0xa7, 0x90, 0x14, 0x48, 0x84, 0xb4, 0xf6, 0xa9],
    ),
];
const ADAPTER_IIDS: [Iid; 3] = [
    guid(
        0x2411e7e1,
        0x12ac,
        0x4ccf,
        [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
    ),
    guid(
        0x29038f61,
        0x3839,
        0x4626,
        [0x91, 0xfd, 0x08, 0x68, 0x79, 0x01, 0x1a, 0x05],
    ),
    guid(
        0x0aa1ae0a,
        0xfa0e,
        0x4b84,
        [0x86, 0x44, 0xe0, 0x5f, 0xf8, 0xe5, 0xac, 0xb5],
    ),
];
const FACTORY_IIDS: [Iid; 3] = [
    guid(
        0x7b7166ec,
        0x21c7,
        0x44ae,
        [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
    ),
    guid(
        0x770aae78,
        0xf26f,
        0x4dba,
        [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    ),
    guid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    ),
];
const OUTPUT_IIDS: [Iid; 1] = [guid(
    0xae02eedb,
    0xc735,
    0x4690,
    [0x8d, 0x52, 0x5a, 0x8d, 0xc2, 0x02, 0x13, 0xaa],
)];

static DEVICE: Object = Object::new(&DEVICE_FUNCTIONS);
static ADAPTER_OBJECT: Object = Object::new(&ADAPTER_FUNCTIONS);
static FACTORY_OBJECT: Object = Object::new(&FACTORY_FUNCTIONS);
static OUTPUT_OBJECT: Object = Object::new(&OUTPUT_FUNCTIONS);

pub(crate) fn device() -> This {
    &DEVICE
}

/// `found` if `iid` is one of `known`.
fn query(kind: usize, iid: *const Iid, known: &[Iid], found: This, out: *mut This) -> HRESULT {
    object::answer(kind, iid, object::is(iid, known).then_some(found), out)
}

fn enumeration_not_found(out: *mut This) -> HRESULT {
    if !out.is_null() {
        // SAFETY: the caller supplies a writable output slot when non-null.
        unsafe { out.write(std::ptr::null()) };
    }
    NOT_FOUND
}

/// The DXGI device also answers for the D3D12 device.
extern "system" fn device_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    if crate::device::is_device(iid) {
        return object::answer(DXGI_DEVICE, iid, Some(crate::device::device()), out);
    }
    query(DXGI_DEVICE, iid, &DEVICE_IIDS, this, out)
}
extern "system" fn device_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(DXGI_DEVICE, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}
extern "system" fn device_adapter(_: This, out: *mut This) -> HRESULT {
    object::answer(DXGI_DEVICE, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn adapter_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &ADAPTER_IIDS, this, out)
}
extern "system" fn adapter_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &FACTORY_IIDS, &FACTORY_OBJECT, out)
}
extern "system" fn adapter_outputs(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return enumeration_not_found(out);
    }
    object::answer(ADAPTER, &OUTPUT_IIDS[0], Some(&OUTPUT_OBJECT), out)
}

#[repr(C)]
struct AdapterDescription {
    name: [u16; 128],
    vendor: u32,
    device: u32,
    subsystem: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid: [u32; 2],
}
const _: () = assert!(size_of::<AdapterDescription>() == 0x130);

const AMD: u32 = 0x1002;

extern "system" fn adapter_description(_: This, out: *mut AdapterDescription) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut name = [0; 128];
    for (slot, unit) in name.iter_mut().zip("Portheon console GPU".encode_utf16()) {
        *slot = unit;
    }
    // shortcut: memory sizes are the title's split (GPU-optimal, standard),
    // not measured; revisit once memory is emulated.
    let (gpu_optimal, standard) = crate::console::current().title_memory();
    let description = AdapterDescription {
        name,
        vendor: AMD,
        device: 0,
        subsystem: 0,
        revision: 0,
        dedicated_video_memory: gpu_optimal,
        dedicated_system_memory: 0,
        shared_system_memory: standard,
        luid: [1, 0],
    };
    // SAFETY: checked non-null; the title passes room for the description.
    unsafe { out.write(description) };
    S_OK
}

extern "system" fn factory_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(FACTORY, iid, &FACTORY_IIDS, this, out)
}
extern "system" fn factory_adapters(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return enumeration_not_found(out);
    }
    object::answer(FACTORY, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn output_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &OUTPUT_IIDS, this, out)
}
extern "system" fn output_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}

/// IUnknown 3, object 4, device 5 + 2 + 3.
static DEVICE_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<DXGI_DEVICE, 32>();
    f[0] = device_query as *const ();
    f[6] = device_parent as *const (); // 0x30
    f[7] = device_adapter as *const (); // 0x38
    Table(f)
};
const _: () = assert!(object::slots(&DEVICE_FUNCTIONS) >= object::console_slots::DXGI_DEVICE);

/// IUnknown 3, object 4, adapter 3 + 1 + 1.
static ADAPTER_FUNCTIONS: Table<24> = {
    let mut f = object::missing_table::<ADAPTER, 24>();
    f[0] = adapter_query as *const ();
    f[6] = adapter_parent as *const (); // 0x30
    f[7] = adapter_outputs as *const (); // 0x38
    f[8] = adapter_description as *const (); // 0x40
    Table(f)
};
const _: () = assert!(object::slots(&ADAPTER_FUNCTIONS) >= object::console_slots::ADAPTER);

/// IUnknown 3, object 4, factory 5 + 2 + 11.
static FACTORY_FUNCTIONS: Table<40> = {
    let mut f = object::missing_table::<FACTORY, 40>();
    f[0] = factory_query as *const ();
    f[7] = factory_adapters as *const (); // 0x38
    f[12] = factory_adapters as *const (); // 0x60, the same for version 1
    Table(f)
};
const _: () = assert!(object::slots(&FACTORY_FUNCTIONS) >= object::console_slots::FACTORY);

/// A display mode as the console lists it: size, refresh rate (numerator,
/// denominator), format, scanline order, scaling, flags.
#[repr(C)]
struct Mode {
    width: u32,
    height: u32,
    refresh: [u32; 2],
    format: u32,
    scanlines: u32,
    scaling: u32,
    flags: u32,
}
const _: () = assert!(size_of::<Mode>() == 32);

/// The size of the display the console reports: `VICTORY_DISPLAY_MODE=WxH`
/// if set (as a console reports the television it is plugged into: a
/// Series X on a 1080p set lists a 1080p mode), else 3840x2160.
/// shortcut: not yet the host display's own size by default; make it so
/// once a title is seen to render for the mode it is given.
fn display_size() -> (u32, u32) {
    static SIZE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
    *SIZE.get_or_init(|| {
        let asked = std::env::var("VICTORY_DISPLAY_MODE").ok().and_then(|v| {
            let (w, h) = v.trim().split_once(['x', 'X'])?;
            Some((w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?))
        });
        let size = match asked {
            Some((w, h)) if (640..=7680).contains(&w) && (360..=4320).contains(&h) => (w, h),
            _ => (3840, 2160),
        };
        tracing::info!(width = size.0, height = size.1, "display mode reported to the title");
        size
    })
}

/// The refresh rates the mode list offers: 60 Hz, and with
/// `VICTORY_DISPLAY_REFRESH=<hz>` (61..=240, e.g. 120) that rate too, as a
/// console on a television with a faster mode lists it. The title looks for
/// a 120 Hz mode to allow 120 Hz frame intervals.
fn refresh_rates() -> &'static [u32] {
    static RATES: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    RATES.get_or_init(|| {
        let mut rates = vec![60];
        if let Some(hz) = std::env::var("VICTORY_DISPLAY_REFRESH").ok().and_then(|v| v.trim().parse::<u32>().ok()) {
            if (61..=240).contains(&hz) {
                rates.push(hz);
            } else {
                tracing::warn!(hz, "VICTORY_DISPLAY_REFRESH outside 61..=240: ignored");
            }
        }
        tracing::info!(?rates, "display refresh rates reported to the title");
        rates
    })
}

/// The console's mode list: the display size at each rate of
/// [`refresh_rates`] (by default one mode at 60 Hz).
/// shortcut: fixed modes, not the host display's; report the host's rates if
/// a title paces by them.
extern "system" fn modes(
    _: This,
    _format: u32,
    _flags: u32,
    count: *mut u32,
    out: *mut Mode,
) -> HRESULT {
    // SAFETY: the title passes its count (null is tolerated).
    let Some(count) = (unsafe { count.as_mut() }) else {
        return E_INVALIDARG;
    };
    let rates = refresh_rates();
    let n = rates.len() as u32;
    if out.is_null() {
        *count = n;
        return S_OK;
    }
    // As DXGI: what fits is written; a short buffer says so and keeps its count.
    let fits = (*count).min(n) as usize;
    let (width, height) = display_size();
    for (i, &hz) in rates.iter().take(fits).enumerate() {
        let mode = Mode {
            width,
            height,
            refresh: [hz, 1],
            format: 0,
            scanlines: 1, // progressive
            scaling: 0,
            flags: 0,
        };
        // SAFETY: checked non-null; `i` < the title's `count`.
        unsafe { out.add(i).write(mode) };
    }
    if *count < n {
        return MORE_DATA;
    }
    *count = n;
    S_OK
}

/// IUnknown 3, object 4, output 15 (12 as on PC, then 3 console ones).
static OUTPUT_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<OUTPUT, 32>();
    f[0] = output_query as *const ();
    f[6] = output_parent as *const (); // 0x30
    f[21] = modes as *const (); // 0xa8
    Table(f)
};
const _: () = assert!(object::slots(&OUTPUT_FUNCTIONS) >= object::console_slots::OUTPUT);

// ============================================================================
// Host DXGI Adapter Selection & AMD / NVIDIA Vendor Guardrails
// ============================================================================

/// PCI-SIG vendor ID for AMD (`0x1002`).
pub const VENDOR_AMD: u32 = AMD;
/// PCI-SIG vendor ID for NVIDIA (`0x10DE`).
pub const VENDOR_NVIDIA: u32 = 0x10DE;
/// PCI-SIG vendor ID for Intel (`0x8086`).
pub const VENDOR_INTEL: u32 = 0x8086;
/// PCI-SIG vendor ID for Microsoft software adapters / WARP (`0x1414`).
pub const VENDOR_MICROSOFT: u32 = 0x1414;

/// Dedicated VRAM floor (`2 GiB`) used when distinguishing standalone cards from baseline iGPUs.
const HOST_CARD_MEMORY_MIN: u64 = 2 << 30;

/// Host DXGI hardware adapter candidate inspected during device / upscaler / heap-twin setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostAdapterCandidate<A> {
    pub adapter: A,
    pub name: String,
    pub vendor_id: u32,
    pub dedicated_vram: u64,
    pub has_output: bool,
}

/// Parses `VICTORY_AMD_SAFE` (`1`, `true`, `on` -> `true`; unset / `0` / anything else -> `false`).
pub fn parse_amd_safe(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim),
        Some("1")
            | Some("true")
            | Some("TRUE")
            | Some("True")
            | Some("on")
            | Some("ON")
            | Some("On")
    )
}

/// Whether `VICTORY_AMD_SAFE=1` was requested in the environment (off by default).
///
/// Note: callers MUST combine this with [`amd_safe_active_for_vendor`] so `VICTORY_AMD_SAFE=1`
/// has zero effect when running on an NVIDIA GPU (`VendorId == 0x10DE`).
pub fn amd_safe_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_amd_safe(std::env::var("VICTORY_AMD_SAFE").ok().as_deref()))
}

/// True iff `vendor_id` is NVIDIA (`0x10DE`).
#[inline]
pub const fn is_nvidia_vendor(vendor_id: Option<u32>) -> bool {
    matches!(vendor_id, Some(VENDOR_NVIDIA))
}

/// True iff `vendor_id` is AMD (`0x1002`).
#[inline]
pub const fn is_amd_vendor(vendor_id: Option<u32>) -> bool {
    matches!(vendor_id, Some(VENDOR_AMD))
}

/// Whether `VICTORY_AMD_SAFE=1` guardrails apply to `vendor_id`.
///
/// Always `false` on NVIDIA (`0x10DE`), guaranteeing 100% unchanged NVIDIA behavior even if
/// `VICTORY_AMD_SAFE=1` is present in the environment.
#[inline]
pub const fn amd_safe_active_for_vendor(vendor_id: Option<u32>, amd_safe: bool) -> bool {
    amd_safe && !is_nvidia_vendor(vendor_id)
}

/// Returns `Some(reason)` when `nvapi64.dll` MUST NOT be loaded or queried for `vendor_id`.
///
/// Always returns `None` on NVIDIA (`0x10DE`) and when `vendor_id` is `None` (so a mock/headless
/// LUID lookup glitch can never falsely block NVAPI on NVIDIA). On confirmed non-NVIDIA adapters
/// (`0x1002` AMD, `0x8086` Intel, `0x1414` WARP), skips `nvapi64.dll` unconditionally.
#[inline]
pub const fn should_skip_nvapi_for_vendor(
    vendor_id: Option<u32>,
    _amd_safe: bool,
) -> Option<&'static str> {
    match vendor_id {
        Some(VENDOR_NVIDIA) | None => None,
        Some(VENDOR_AMD) => Some("AMD adapter (VendorId=0x1002); skipping nvapi64.dll"),
        Some(_) => Some("non-NVIDIA adapter (VendorId!=0x10DE); skipping nvapi64.dll"),
    }
}

/// Returns `Some(reason)` when NVIDIA Streamline / DLSS / NGX initialization MUST be bypassed.
///
/// Always returns `None` on NVIDIA (`0x10DE`), preserving 100% unchanged NVIDIA behavior.
#[inline]
pub const fn should_bypass_dlss_for_vendor(
    vendor_id: Option<u32>,
    amd_safe: bool,
) -> Option<&'static str> {
    match vendor_id {
        Some(VENDOR_NVIDIA) => None,
        Some(VENDOR_AMD) => {
            Some("AMD adapter (VendorId=0x1002); bypassing NVIDIA Streamline/DLSS")
        }
        Some(_) => {
            Some("non-NVIDIA adapter (VendorId!=0x10DE); bypassing NVIDIA Streamline/DLSS")
        }
        None if amd_safe => {
            Some("VICTORY_AMD_SAFE=1 on unverified adapter; bypassing NVIDIA Streamline/DLSS")
        }
        None => None,
    }
}

fn uppercase_alnum_tokens(name: &str) -> Vec<String> {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                ' '
            }
        })
        .collect();
    cleaned.split_whitespace().map(str::to_owned).collect()
}

/// Distinguishes discrete GPUs (NVIDIA GeForce/RTX/GTX/Quadro, AMD Radeon RX / Radeon PRO /
/// Radeon VII / Instinct, Intel Arc A/B-series) from integrated graphics — crucially including
/// AMD Ryzen 6000/7000/8000/9000 APUs (`"AMD Radeon(TM) Graphics"`, `"AMD Radeon 780M"`,
/// `"AMD Radeon 890M"`) configured with a `>= 2 GiB` UMA frame buffer in BIOS.
pub fn is_likely_discrete_adapter(vendor_id: u32, name: &str, dedicated_vram: u64) -> bool {
    if vendor_id == VENDOR_MICROSOFT || dedicated_vram < HOST_CARD_MEMORY_MIN {
        return false;
    }
    match vendor_id {
        VENDOR_NVIDIA => true,
        VENDOR_AMD => {
            let tokens = uppercase_alnum_tokens(name);
            let has = |w: &str| tokens.iter().any(|t| t == w);
            if has("RX") || has("PRO") || has("VII") || has("INSTINCT") || has("FIREPRO") || has("FRONTIER") {
                return true;
            }
            // Discrete Vega 56 / Vega 64 vs integrated Ryzen Vega 3/6/7/8/10/11.
            if let Some(pos) = tokens.iter().position(|t| t == "VEGA")
                && let Some(num) = tokens.get(pos + 1).and_then(|t| t.parse::<u32>().ok())
            {
                return num >= 56;
            }
            false
        }
        VENDOR_INTEL => {
            let tokens = uppercase_alnum_tokens(name);
            let has = |w: &str| tokens.iter().any(|t| t == w);
            if has("UHD") || has("IRIS") || (has("HD") && has("GRAPHICS")) {
                return false;
            }
            has("ARC")
        }
        _ => true,
    }
}

fn select_best_from_pool<A>(
    pool: Vec<HostAdapterCandidate<A>>,
) -> Option<HostAdapterCandidate<A>> {
    let any_discrete = pool
        .iter()
        .any(|c| is_likely_discrete_adapter(c.vendor_id, &c.name, c.dedicated_vram));
    let mut shown: Option<HostAdapterCandidate<A>> = None;
    let mut best: Option<HostAdapterCandidate<A>> = None;
    for cand in pool {
        if any_discrete && !is_likely_discrete_adapter(cand.vendor_id, &cand.name, cand.dedicated_vram) {
            continue;
        }
        if cand.has_output && cand.dedicated_vram >= HOST_CARD_MEMORY_MIN && shown.is_none() {
            shown = Some(cand);
        } else if best
            .as_ref()
            .is_none_or(|b| cand.dedicated_vram > b.dedicated_vram)
        {
            best = Some(cand);
        }
    }
    shown.or(best)
}

/// Selects the host hardware adapter from `all`, honoring `VICTORY_ADAPTER` (`named`) while
/// ensuring discrete AMD Radeon (`0x1002` RX/PRO) and discrete NVIDIA (`0x10DE`) cards always
/// beat Ryzen / Intel integrated GPUs (even when BIOS UMA allocates `>= 2 GiB` to the Ryzen iGPU
/// or when `VICTORY_ADAPTER=radeon` matches both `"AMD Radeon(TM) Graphics"` and `"Radeon RX"`).
pub fn pick_host_adapter<A>(
    all: Vec<HostAdapterCandidate<A>>,
    named: Option<&str>,
) -> Option<HostAdapterCandidate<A>> {
    let pat = named
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_lowercase);
    if let Some(pat) = pat
        && all
            .iter()
            .any(|c| c.name.to_lowercase().contains(pat.as_str()))
    {
        let matched: Vec<HostAdapterCandidate<A>> = all
            .into_iter()
            .filter(|c| c.name.to_lowercase().contains(pat.as_str()))
            .collect();
        let has_discrete = matched
            .iter()
            .any(|c| is_likely_discrete_adapter(c.vendor_id, &c.name, c.dedicated_vram));
        let has_non_discrete = matched
            .iter()
            .any(|c| !is_likely_discrete_adapter(c.vendor_id, &c.name, c.dedicated_vram));
        let filtered: Vec<HostAdapterCandidate<A>> = if has_discrete && has_non_discrete {
            matched
                .into_iter()
                .filter(|c| is_likely_discrete_adapter(c.vendor_id, &c.name, c.dedicated_vram))
                .collect()
        } else {
            matched
        };
        if filtered.iter().all(|c| {
            c.vendor_id == VENDOR_NVIDIA
                && is_likely_discrete_adapter(c.vendor_id, &c.name, c.dedicated_vram)
        }) {
            return filtered.into_iter().next();
        }
        return select_best_from_pool(filtered);
    }
    select_best_from_pool(all)
}

/// Enumerates non-software host DXGI adapters and selects the preferred gaming GPU.
#[cfg(windows)]
pub(crate) fn preferred_host_adapter()
-> Option<HostAdapterCandidate<windows::Win32::Graphics::Dxgi::IDXGIAdapter1>> {
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1,
    };
    // SAFETY: plain DXGI enumeration and descriptor queries on system factory.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut all = Vec::new();
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
                || (desc.VendorId == VENDOR_MICROSOFT && desc.DeviceId == 0x8c)
            {
                continue;
            }
            let len = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let has_output = adapter.EnumOutputs(0).is_ok();
            all.push(HostAdapterCandidate {
                adapter,
                name: String::from_utf16_lossy(&desc.Description[..len]),
                vendor_id: desc.VendorId,
                dedicated_vram: desc.DedicatedVideoMemory as u64,
                has_output,
            });
        }
        pick_host_adapter(all, std::env::var("VICTORY_ADAPTER").ok().as_deref())
    }
}

/// Queries and caches the PCI `VendorId` (`0x10DE` NVIDIA, `0x1002` AMD, `0x8086` Intel, etc.)
/// of `device` keyed by its adapter LUID (`(LowPart, HighPart)`), reducing repeated startup
/// `nvapi_vram` / `heap_twin` / `streamline` vendor checks to a single `CreateDXGIFactory2` call.
#[cfg(windows)]
pub(crate) fn device_vendor_id(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
) -> Option<u32> {
    use std::sync::Mutex;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4,
    };
    static CACHE: Mutex<Vec<((u32, i32), Option<u32>)>> = Mutex::new(Vec::new());
    // SAFETY: `GetAdapterLuid` is a plain value query on a live `ID3D12Device`.
    let luid = unsafe { device.GetAdapterLuid() };
    let key = (luid.LowPart, luid.HighPart);
    if let Some(&(_, cached)) = CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|&&(k, _)| k == key)
    {
        return cached;
    }
    // SAFETY: plain LUID lookup and `GetDesc1` on the DXGI adapter backing `device`.
    let vendor = unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(luid))
            .and_then(|a| a.GetDesc1())
            .ok()
            .map(|d| d.VendorId)
    };
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if !cache.iter().any(|&(k, _)| k == key) {
        cache.push((key, vendor));
    }
    vendor
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_NOINTERFACE, slot};

    #[test]
    fn the_factory_table_has_room_after_its_last_method() {
        crate::object::assert_room::<{ crate::object::FACTORY }, 40>(&super::FACTORY_FUNCTIONS, 32);
    }

    type Query = extern "system" fn(This, *const Iid, *mut This) -> HRESULT;
    type Get = extern "system" fn(This, *mut This) -> HRESULT;
    type Indexed = extern "system" fn(This, u32, *mut This) -> HRESULT;
    type Describe = extern "system" fn(This, *mut AdapterDescription) -> HRESULT;

    /// Minecraft's startup: device → DXGI device (newest first) → adapter →
    /// description, factory, first output.
    #[test]
    fn startup_walks_from_device_to_output() {
        let d3d = crate::device::device();
        let newest_pc = guid(
            0x6007896c,
            0x3244,
            0x4afd,
            [0xbf, 0x18, 0xa6, 0xd3, 0xbe, 0xda, 0x50, 0x23],
        );
        let mut dxgi = std::ptr::null();
        let qi = slot::<Query>(d3d, 0);
        assert_eq!(qi(d3d, &newest_pc, &mut dxgi), E_NOINTERFACE);
        assert!(dxgi.is_null());
        assert_eq!(qi(d3d, &DEVICE_IIDS[2], &mut dxgi), S_OK);
        assert_eq!(dxgi, device());

        let mut adapter = std::ptr::null();
        assert_eq!(slot::<Get>(dxgi, 0x38)(dxgi, &mut adapter), S_OK);
        let mut description = std::mem::MaybeUninit::<AdapterDescription>::uninit();
        assert_eq!(
            slot::<Describe>(adapter, 0x40)(adapter, description.as_mut_ptr()),
            S_OK
        );
        // SAFETY: written above.
        assert_eq!(unsafe { description.assume_init() }.vendor, AMD);

        let mut factory = std::ptr::null();
        let parent = slot::<Query>(adapter, 0x30);
        assert_eq!(parent(adapter, &FACTORY_IIDS[2], &mut factory), S_OK);
        let mut again = std::ptr::null();
        assert_eq!(slot::<Indexed>(factory, 0x38)(factory, 0, &mut again), S_OK);
        assert_eq!(again, adapter);

        let mut output = std::ptr::null();
        let outputs = slot::<Indexed>(adapter, 0x38);
        assert_eq!(outputs(adapter, 0, &mut output), S_OK);
        assert!(!output.is_null());
        assert_eq!(outputs(adapter, 1, &mut output), NOT_FOUND);
    }

    #[test]
    fn out_of_range_enumeration_clears_output() {
        for (object, offset, method) in [
            (&FACTORY_OBJECT, 0x38, "EnumAdapters"),
            (&FACTORY_OBJECT, 0x60, "EnumAdapters1"),
            (&ADAPTER_OBJECT, 0x38, "EnumOutputs"),
        ] {
            let enumerate = slot::<Indexed>(object, offset);
            let mut out = object as This;
            assert_eq!(enumerate(object, 1, &mut out), NOT_FOUND, "{method}");
            assert!(out.is_null(), "{method} left a stale output pointer");
        }
    }

    fn cand(
        name: &str,
        vendor_id: u32,
        vram_bytes: u64,
        has_output: bool,
    ) -> HostAdapterCandidate<()> {
        HostAdapterCandidate {
            adapter: (),
            name: name.to_owned(),
            vendor_id,
            dedicated_vram: vram_bytes,
            has_output,
        }
    }

    #[test]
    fn discrete_radeon_beats_ryzen_igpu_even_with_large_bios_uma() {
        // Laptop / AM5 desktop where Ryzen iGPU has a 4 GiB BIOS UMA carveout and drives eDP/HDMI,
        // while discrete Radeon RX 7800 XT (16 GiB) has no direct monitor attached (muxless/hybrid).
        let hybrid_amd = vec![
            cand("AMD Radeon(TM) Graphics", VENDOR_AMD, 4 << 30, true),
            cand("AMD Radeon RX 7800 XT", VENDOR_AMD, 16 << 30, false),
        ];
        assert_eq!(
            pick_host_adapter(hybrid_amd.clone(), None).unwrap().name,
            "AMD Radeon RX 7800 XT"
        );
        // Generic `VICTORY_ADAPTER=radeon` or `amd` matches both; discrete RX still wins!
        assert_eq!(
            pick_host_adapter(hybrid_amd.clone(), Some("radeon"))
                .unwrap()
                .name,
            "AMD Radeon RX 7800 XT"
        );
        assert_eq!(
            pick_host_adapter(hybrid_amd, Some("amd")).unwrap().name,
            "AMD Radeon RX 7800 XT"
        );

        // Ryzen 780M laptop APU (2 GiB UMA, internal panel) + discrete Radeon RX 6600M (8 GiB).
        let laptop_780m = vec![
            cand("AMD Radeon 780M Graphics", VENDOR_AMD, 2 << 30, true),
            cand("AMD Radeon RX 6600M", VENDOR_AMD, 8 << 30, false),
        ];
        assert_eq!(
            pick_host_adapter(laptop_780m.clone(), None).unwrap().name,
            "AMD Radeon RX 6600M"
        );
        // Explicit `780m` override still lets diagnostics target the iGPU when specifically named.
        assert_eq!(
            pick_host_adapter(laptop_780m, Some("780m")).unwrap().name,
            "AMD Radeon 780M Graphics"
        );

        // Two headless discrete Radeon cards: largest dedicated VRAM wins; monitor-attached wins when shown.
        let dual_radeon = vec![
            cand("AMD Radeon RX 6600", VENDOR_AMD, 8 << 30, false),
            cand("AMD Radeon RX 9070 XT", VENDOR_AMD, 16 << 30, false),
        ];
        assert_eq!(
            pick_host_adapter(dual_radeon, None).unwrap().name,
            "AMD Radeon RX 9070 XT"
        );

        // APU-only system with no discrete GPU still selects the APU cleanly (both large UMA and 512 MiB Auto-UMA).
        let apu_only = vec![cand("AMD Radeon 890M Graphics", VENDOR_AMD, 4 << 30, true)];
        assert_eq!(
            pick_host_adapter(apu_only, None).unwrap().name,
            "AMD Radeon 890M Graphics"
        );
        let apu_auto_uma = vec![cand("AMD Radeon 780M Graphics", VENDOR_AMD, 512 << 20, true)];
        assert_eq!(
            pick_host_adapter(apu_auto_uma, None).unwrap().name,
            "AMD Radeon 780M Graphics"
        );
    }

    #[test]
    fn nvidia_adapter_selection_and_vendor_guardrails_remain_unchanged() {
        // Hybrid Intel + Ryzen + NVIDIA: 100% identical to `victory_shader::emit::host::adapter_tests`.
        let hybrid_nv = vec![
            cand("Intel(R) Graphics", VENDOR_INTEL, 128 << 20, true),
            cand("NVIDIA GeForce RTX 4070 Ti", VENDOR_NVIDIA, 12 << 30, false),
            cand("AMD Radeon(TM) Graphics", VENDOR_AMD, 512 << 20, false),
        ];
        assert_eq!(
            pick_host_adapter(hybrid_nv.clone(), None).unwrap().name,
            "NVIDIA GeForce RTX 4070 Ti"
        );
        assert_eq!(
            pick_host_adapter(hybrid_nv.clone(), Some("intel"))
                .unwrap()
                .name,
            "Intel(R) Graphics"
        );
        assert_eq!(
            pick_host_adapter(hybrid_nv, Some("arc b580")).unwrap().name,
            "NVIDIA GeForce RTX 4070 Ti"
        );

        // Dual NVIDIA: monitor-attached discrete card beats higher-VRAM secondary card;
        // broad `VICTORY_ADAPTER=rtx` preserves Windows first-match enumeration order.
        let dual_nv = vec![
            cand("NVIDIA GeForce RTX 5070", VENDOR_NVIDIA, 12 << 30, true),
            cand("NVIDIA GeForce RTX 5060 Ti", VENDOR_NVIDIA, 16 << 30, false),
        ];
        assert_eq!(
            pick_host_adapter(dual_nv.clone(), None).unwrap().name,
            "NVIDIA GeForce RTX 5070"
        );
        assert_eq!(
            pick_host_adapter(dual_nv, Some("5060")).unwrap().name,
            "NVIDIA GeForce RTX 5060 Ti"
        );
        let headless_dual_nv = vec![
            cand("NVIDIA GeForce RTX 3060", VENDOR_NVIDIA, 12 << 30, false),
            cand("NVIDIA GeForce RTX 4090", VENDOR_NVIDIA, 24 << 30, false),
        ];
        assert_eq!(
            pick_host_adapter(headless_dual_nv.clone(), Some("rtx"))
                .unwrap()
                .name,
            "NVIDIA GeForce RTX 3060"
        );
        assert_eq!(
            pick_host_adapter(headless_dual_nv, None).unwrap().name,
            "NVIDIA GeForce RTX 4090"
        );

        // HARD RULE: VendorId == 0x10DE (NVIDIA) and unverified `None` NEVER skip NVAPI!
        for amd_safe in [false, true] {
            assert!(!amd_safe_active_for_vendor(Some(VENDOR_NVIDIA), amd_safe));
            assert_eq!(
                should_skip_nvapi_for_vendor(Some(VENDOR_NVIDIA), amd_safe),
                None
            );
            assert_eq!(should_skip_nvapi_for_vendor(None, amd_safe), None);
            assert_eq!(
                should_bypass_dlss_for_vendor(Some(VENDOR_NVIDIA), amd_safe),
                None
            );
        }

        // AMD (0x1002) and Intel (0x8086) skip NVAPI and DLSS cleanly.
        assert!(should_skip_nvapi_for_vendor(Some(VENDOR_AMD), false).is_some());
        assert!(should_skip_nvapi_for_vendor(Some(VENDOR_INTEL), false).is_some());
        assert!(should_bypass_dlss_for_vendor(Some(VENDOR_AMD), false).is_some());
        assert!(amd_safe_active_for_vendor(Some(VENDOR_AMD), true));
        assert!(!amd_safe_active_for_vendor(Some(VENDOR_AMD), false));

        assert!(!parse_amd_safe(None));
        assert!(!parse_amd_safe(Some("0")));
        assert!(parse_amd_safe(Some("1")));
        assert!(parse_amd_safe(Some(" true ")));
    }
}
