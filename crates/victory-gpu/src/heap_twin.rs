//! The title's graphics heap as private memory with a write-only twin in the
//! card's memory (`VICTORY_HEAP_TWIN=1`; experimental, off by default).
//!
//! Off, nothing here runs: the heap is reserved and mapped as before, and
//! every function below returns at its first line ([`active`] is false).
//!
//! On, for a build whose heap is known (`victory-game`'s `GraphicsHeap`,
//! given by [`set_layout`]), `xmem` makes the title's graphics heap one block
//! of plain private memory below 4 GiB that the kernel watches for writes,
//! committed at once, instead of views of a section that are tracked by page
//! traps. The title's later splits and page mappings in it are answered
//! without doing anything. Its parts after the first two (the transient
//! pool, the per-frame arenas and the constant heaps, which shaders read and
//! write through one view of all of it) get a twin of the same size in the
//! card's memory the CPU maps (a GPU upload heap, when ReBAR is supported),
//! at the same offsets.
//! Title buffers and windows there are placed in the twin
//! (`crate::port::place_in`): the card reads and writes the twin, the CPU's
//! side stays the title's own memory, and draws ask for no refresh of it.
//! Before each host submission the 4 KiB parts the CPU wrote since the last
//! one are copied up ([`sync`]): one write-only stream, the CPU never reads
//! the card's memory. A thread of ours ([`ahead`]) does the same as the
//! title submits, so that most of our submissions find their part done.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

/// `VICTORY_HEAP_TWIN=1`, read once (not switched while the title runs: the
/// heap is made once). Forced OFF when S3 `VICTORY_LS_HEAPFEED=1` is active.
pub(crate) fn asked() -> bool {
    if victory_core::larp_bus::ls_heapfeed_on() {
        return false;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_HEAP_TWIN").is_some_and(|v| v == "1"))
}

/// Whether `VICTORY_HEAP_TWIN=1` is enabled and supported on this GPU/OS,
/// usable during early import/site setup before [`set_layout`] runs.
pub(crate) fn will_use() -> bool {
    asked() && twin_heap_kind().is_some()
}

/// The known build's graphics heap: how the title asks for it, and the bytes
/// of its first parts, which get no twin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) total: usize,
    pub(crate) prefix: usize,
    pub(crate) kind: u32,
}

static LAYOUT: OnceLock<Layout> = OnceLock::new();

/// The heap of the build that runs (before the title does).
pub(crate) fn set_layout(layout: Layout) {
    let _ = LAYOUT.set(layout);
}

/// Default twin byte budget assumed only if [`will_use`] is queried before [`set_layout`] runs
/// (`0x0B90_0000` = 185 MiB, matching RAGE 9 `GraphicsHeap.total`; once [`set_layout`] runs at
/// startup, the exact `total - prefix` = 174 MiB is used).
const DEFAULT_REQUIRED_TWIN_BYTES: u64 = 185 << 20;

/// Explicit tier name parsed from `VICTORY_HEAP_TWIN_TIER=auto|nvapi|l0|gpu_upload`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestedTier {
    /// Tier 1 only: native WDDM 3.2 / Win11 24H2+ `D3D12_HEAP_TYPE_GPU_UPLOAD`.
    GpuUpload,
    /// Tier 2 only: NVIDIA NVAPI CPU-visible video memory (`NvAPI_D3D12_CreateHeap2`).
    Nvapi,
    /// Tier 3 only: `D3D12_HEAP_TYPE_CUSTOM` + `WRITE_COMBINE` + `MEMORY_POOL_L0`.
    L0,
}

/// Effective tier-selection policy configured by environment variables.
///
/// Default when neither `VICTORY_HEAP_TWIN_NVAPI=1` nor `VICTORY_HEAP_TWIN_TIER` is set is
/// [`TierPolicy::Legacy`], leaving existing `VICTORY_HEAP_TWIN` behavior 100% unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TierPolicy {
    /// Legacy 2-step behavior (`VICTORY_HEAP_TWIN_NVAPI` and `VICTORY_HEAP_TWIN_TIER` both unset):
    /// Tier 1 (`GPU_UPLOAD`) -> optional Tier 3 (`L0 WC` iff `VICTORY_HEAP_TWIN_L0=1`) -> Tier 4 (`None`).
    Legacy { allow_l0: bool },
    /// 4-tier cascade (`VICTORY_HEAP_TWIN_NVAPI=1` or `VICTORY_HEAP_TWIN_TIER=auto`):
    /// Tier 1 (`GPU_UPLOAD`) -> Tier 2 (`NVAPI CPU-visible VRAM`) -> Tier 3 (`L0 WC`, unless
    /// `VICTORY_HEAP_TWIN_L0=0`) -> Tier 4 (`None`: disable `HEAP_TWIN` + `CBV_ALIGN`).
    Auto4Tier { allow_l0: bool },
    /// Strictly pinned to one tier (`VICTORY_HEAP_TWIN_TIER=gpu_upload|nvapi|l0`) for A/B isolation;
    /// falls straight to Tier 4 (`None`) if that tier is unavailable.
    Pinned(RequestedTier),
    /// Explicitly forced to Tier 4 (`VICTORY_HEAP_TWIN_TIER=none|off|0`).
    Disabled,
}

impl TierPolicy {
    fn label(self) -> &'static str {
        match self {
            Self::Legacy { allow_l0: false } => "legacy(gpu_upload_only)",
            Self::Legacy { allow_l0: true } => "legacy(gpu_upload->l0)",
            Self::Auto4Tier { allow_l0: true } => "auto(gpu_upload->nvapi->l0->off)",
            Self::Auto4Tier { allow_l0: false } => "auto(gpu_upload->nvapi->off)",
            Self::Pinned(RequestedTier::GpuUpload) => "pinned(gpu_upload)",
            Self::Pinned(RequestedTier::Nvapi) => "pinned(nvapi)",
            Self::Pinned(RequestedTier::L0) => "pinned(l0)",
            Self::Disabled => "disabled(tier4)",
        }
    }

    fn allows_l0_fallback(self) -> bool {
        matches!(
            self,
            Self::Legacy { allow_l0: true }
                | Self::Auto4Tier { allow_l0: true }
                | Self::Pinned(RequestedTier::L0)
        )
    }
}

fn parse_tier_policy(
    nvapi_env: Option<&str>,
    tier_env: Option<&str>,
    l0_env: Option<&str>,
) -> (TierPolicy, Option<String>) {
    let nvapi_on = nvapi_env.map(str::trim) == Some("1");
    let l0_trim = l0_env.map(str::trim);

    if let Some(raw_tier) = tier_env.map(str::trim).filter(|s| !s.is_empty()) {
        let lower = raw_tier.to_ascii_lowercase();
        return match lower.as_str() {
            "auto" => (
                TierPolicy::Auto4Tier {
                    allow_l0: l0_trim != Some("0"),
                },
                None,
            ),
            "gpu_upload" | "gpu-upload" | "tier1" => {
                (TierPolicy::Pinned(RequestedTier::GpuUpload), None)
            }
            "nvapi" | "tier2" => (TierPolicy::Pinned(RequestedTier::Nvapi), None),
            "l0" | "l0_wc" | "l0-wc" | "custom_l0" | "tier3" => {
                (TierPolicy::Pinned(RequestedTier::L0), None)
            }
            "none" | "off" | "0" | "tier4" => (TierPolicy::Disabled, None),
            _ => {
                let fallback = if nvapi_on {
                    TierPolicy::Auto4Tier {
                        allow_l0: l0_trim != Some("0"),
                    }
                } else {
                    TierPolicy::Legacy {
                        allow_l0: l0_trim == Some("1"),
                    }
                };
                (
                    fallback,
                    Some(format!(
                        "unrecognized VICTORY_HEAP_TWIN_TIER={raw_tier:?} (expected auto|nvapi|l0|gpu_upload); falling back to {}",
                        fallback.label()
                    )),
                )
            }
        };
    }

    if nvapi_on {
        (
            TierPolicy::Auto4Tier {
                allow_l0: l0_trim != Some("0"),
            },
            None,
        )
    } else {
        (
            TierPolicy::Legacy {
                allow_l0: l0_trim == Some("1"),
            },
            None,
        )
    }
}

fn tier_policy() -> TierPolicy {
    static POLICY: OnceLock<TierPolicy> = OnceLock::new();
    *POLICY.get_or_init(|| {
        let nvapi = std::env::var("VICTORY_HEAP_TWIN_NVAPI").ok();
        let tier = std::env::var("VICTORY_HEAP_TWIN_TIER").ok();
        let l0 = std::env::var("VICTORY_HEAP_TWIN_L0").ok();
        let (policy, warning) = parse_tier_policy(nvapi.as_deref(), tier.as_deref(), l0.as_deref());
        if let Some(msg) = warning {
            tracing::warn!("{msg}");
        }
        policy
    })
}

/// Backing heap tier chosen for the graphics heap twin (Tiers 1–3; `None` represents Tier 4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TwinHeapKind {
    /// Tier 1: Native WDDM 3.2 / Windows 11 24H2+ `D3D12_HEAP_TYPE_GPU_UPLOAD` (L1 VRAM via ReBAR).
    GpuUploadL1,
    /// Tier 2: NVIDIA NVAPI CPU-visible video memory (`NvAPI_D3D12_CreateHeap2` +
    /// `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM`, any Windows including Win10 / Win11 23H2).
    NvapiCpuVisibleVram(crate::nvapi_vram::NvapiHeapPropsMode),
    /// Tier 3: Windows 11 23H2 / WDDM 3.1 fallback (`D3D12_HEAP_TYPE_CUSTOM` + `WRITE_COMBINE` +
    /// `MEMORY_POOL_L0`, supporting CPU `Map` + UAV placed buffers in system RAM).
    CustomL0Wc,
}

impl TwinHeapKind {
    fn tier_number(self) -> u8 {
        match self {
            Self::GpuUploadL1 => 1,
            Self::NvapiCpuVisibleVram(_) => 2,
            Self::CustomL0Wc => 3,
        }
    }

    fn short_label(self) -> &'static str {
        match self {
            Self::GpuUploadL1 => "Tier 1 (GPU_UPLOAD L1 ReBAR)",
            Self::NvapiCpuVisibleVram(_) => "Tier 2 (NVAPI CPU-visible VRAM)",
            Self::CustomL0Wc => "Tier 3 (CUSTOM L0 WRITE_COMBINE)",
        }
    }
}

#[derive(Clone, Debug)]
struct ProbeReport {
    chosen: Option<TwinHeapKind>,
    policy: TierPolicy,
    nvapi_vidmem: Option<crate::nvapi_vram::CpuVisibleVidmem>,
    l0_supported: Option<bool>,
    reason: String,
}

/// Pure tier-decision logic given observed probe outcomes (separated from D3D12/NVAPI FFI for
/// deterministic unit testing of every fallback edge).
fn choose_tier_from_facts(
    policy: TierPolicy,
    gpu_upload_ok: bool,
    nvapi_res: Option<Result<crate::nvapi_vram::NvapiHeapPropsMode, &str>>,
    l0_res: Option<Result<(), &str>>,
) -> (Option<TwinHeapKind>, String) {
    match policy {
        TierPolicy::Disabled => (
            None,
            "VICTORY_HEAP_TWIN_TIER explicitly disabled twin allocation".into(),
        ),
        TierPolicy::Legacy { allow_l0 } => {
            if gpu_upload_ok {
                return (
                    Some(TwinHeapKind::GpuUploadL1),
                    "GPUUploadHeapSupported=true (native WDDM 3.2+ ReBAR L1)".into(),
                );
            }
            if !allow_l0 {
                return (
                    None,
                    "GPUUploadHeapSupported=false (WDDM 3.1/23H2 or ReBAR off), VICTORY_HEAP_TWIN_NVAPI!=1, and VICTORY_HEAP_TWIN_L0!=1".into(),
                );
            }
            match l0_res {
                Some(Ok(())) => (
                    Some(TwinHeapKind::CustomL0Wc),
                    "GPUUploadHeapSupported=false; VICTORY_HEAP_TWIN_L0=1 64 KiB UAV+Map+R/W probe passed".into(),
                ),
                Some(Err(e)) => (
                    None,
                    format!("GPUUploadHeapSupported=false and Tier 3 L0 WC probe failed: {e}"),
                ),
                None => (None, "Tier 3 L0 WC was not probed".into()),
            }
        }
        TierPolicy::Auto4Tier { allow_l0 } => {
            if gpu_upload_ok {
                return (
                    Some(TwinHeapKind::GpuUploadL1),
                    "Tier 1 GPUUploadHeapSupported=true (native WDDM 3.2+ ReBAR L1)".into(),
                );
            }
            let nvapi_why = match nvapi_res {
                Some(Ok(mode)) => {
                    return (
                        Some(TwinHeapKind::NvapiCpuVisibleVram(mode)),
                        format!(
                            "Tier 1 GPUUploadHeapSupported=false; Tier 2 NVAPI {} 64 KiB UAV+Map+R/W probe passed",
                            mode.label()
                        ),
                    );
                }
                Some(Err(e)) => e,
                None => "not probed",
            };
            if !allow_l0 {
                return (
                    None,
                    format!(
                        "Tier 1 GPUUploadHeapSupported=false; Tier 2 NVAPI unavailable ({nvapi_why}); Tier 3 disabled by VICTORY_HEAP_TWIN_L0=0"
                    ),
                );
            }
            match l0_res {
                Some(Ok(())) => (
                    Some(TwinHeapKind::CustomL0Wc),
                    format!(
                        "Tier 1 GPUUploadHeapSupported=false; Tier 2 NVAPI fell through ({nvapi_why}); Tier 3 L0 WC 64 KiB UAV+Map+R/W probe passed"
                    ),
                ),
                Some(Err(l0_err)) => (
                    None,
                    format!(
                        "Tier 1 GPUUploadHeapSupported=false; Tier 2 NVAPI failed ({nvapi_why}); Tier 3 L0 WC failed ({l0_err})"
                    ),
                ),
                None => (
                    None,
                    format!("Tier 1 GPUUploadHeapSupported=false; Tier 2 NVAPI failed ({nvapi_why})"),
                ),
            }
        }
        TierPolicy::Pinned(RequestedTier::GpuUpload) => {
            if gpu_upload_ok {
                (
                    Some(TwinHeapKind::GpuUploadL1),
                    "pinned to Tier 1 (gpu_upload) and GPUUploadHeapSupported=true".into(),
                )
            } else {
                (
                    None,
                    "pinned to Tier 1 (VICTORY_HEAP_TWIN_TIER=gpu_upload) but GPUUploadHeapSupported=false".into(),
                )
            }
        }
        TierPolicy::Pinned(RequestedTier::Nvapi) => match nvapi_res {
            Some(Ok(mode)) => (
                Some(TwinHeapKind::NvapiCpuVisibleVram(mode)),
                format!(
                    "pinned to Tier 2 (nvapi): {} 64 KiB UAV+Map+R/W probe passed",
                    mode.label()
                ),
            ),
            Some(Err(e)) => (
                None,
                format!("pinned to Tier 2 (VICTORY_HEAP_TWIN_TIER=nvapi) failed: {e}"),
            ),
            None => (None, "pinned to Tier 2 (nvapi) was not probed".into()),
        },
        TierPolicy::Pinned(RequestedTier::L0) => match l0_res {
            Some(Ok(())) => (
                Some(TwinHeapKind::CustomL0Wc),
                "pinned to Tier 3 (l0): 64 KiB UAV+Map+R/W probe passed".into(),
            ),
            Some(Err(e)) => (
                None,
                format!("pinned to Tier 3 (VICTORY_HEAP_TWIN_TIER=l0) failed: {e}"),
            ),
            None => (None, "pinned to Tier 3 (l0) was not probed".into()),
        },
    }
}

fn required_twin_bytes() -> u64 {
    LAYOUT
        .get()
        .map_or(DEFAULT_REQUIRED_TWIN_BYTES, |l| {
            (l.total.saturating_sub(l.prefix) as u64).max(64 << 10)
        })
}

/// Resolves the effective tier policy once the adapter's PCI `VendorId` is known.
///
/// On NVIDIA (`0x10DE`), `policy` is ALWAYS returned unchanged (even if `VICTORY_AMD_SAFE=1`).
/// On non-NVIDIA adapters with `VICTORY_AMD_SAFE=1`, a mistakenly pinned `nvapi` tier is relaxed
/// to `Auto4Tier { allow_l0: true }` so AMD cleanly uses `GPU_UPLOAD` (Win11 24H2 + SAM) or `L0`.
fn effective_policy_for_vendor(
    policy: TierPolicy,
    vendor_id: Option<u32>,
    amd_safe: bool,
) -> TierPolicy {
    if crate::dxgi::amd_safe_active_for_vendor(vendor_id, amd_safe)
        && matches!(policy, TierPolicy::Pinned(RequestedTier::Nvapi))
    {
        return TierPolicy::Auto4Tier { allow_l0: true };
    }
    policy
}

/// Acquires the same discrete adapter `host::create` targets so laptops and dual-GPU desktops
/// (Ryzen iGPU + NVIDIA RTX or discrete Radeon RX dGPU) never probe the wrong adapter.
fn probe_d3d12_device() -> Result<(ID3D12Device, String), String> {
    if let Some(host) = crate::host::host_made() {
        return Ok((host.device.clone(), "host.device".into()));
    }
    let mut device: Option<ID3D12Device> = None;
    if !(cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_WARP")) {
        if crate::dxgi::amd_safe_enabled()
            && let Some(cand) = crate::dxgi::preferred_host_adapter()
            && unsafe {
                // SAFETY: temporary capability probe on the selected hardware adapter, dropped when `probe_report` returns.
                D3D12CreateDevice(
                    &cand.adapter,
                    windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0,
                    &mut device,
                )
            }
            .is_ok()
            && let Some(dev) = device
        {
            return Ok((dev, cand.name));
        }
        if let Some((adapter, name, _own)) = victory_shader::emit::host::hardware_adapter()
            && unsafe {
                // SAFETY: fallback temporary capability probe via `victory_shader` selector.
                D3D12CreateDevice(
                    &adapter,
                    windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0,
                    &mut device,
                )
            }
            .is_ok()
            && let Some(dev) = device
        {
            return Ok((dev, name));
        }
    }
    // SAFETY: fallback temporary probe on default DXGI adapter.
    unsafe {
        D3D12CreateDevice(
            None,
            windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0,
            &mut device,
        )
    }
    .map_err(|e| format!("D3D12CreateDevice(FL 12_0) failed: {e}"))?;
    device
        .map(|d| (d, "default adapter".into()))
        .ok_or_else(|| "D3D12CreateDevice returned empty device".into())
}

fn check_gpu_upload_l1(device: &ID3D12Device) -> bool {
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
    // SAFETY: writes `options` of its exact size.
    let ok = unsafe {
        device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS16,
                (&raw mut options).cast(),
                std::mem::size_of_val(&options) as u32,
            )
            .is_ok()
    };
    ok && options.GPUUploadHeapSupported.as_bool()
}

fn probe_custom_l0_wc(device: &ID3D12Device) -> Result<(), String> {
    const PROBE_BYTES: u64 = crate::nvapi_vram::PROBE_HEAP_BYTES;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: PROBE_BYTES,
        Properties: custom_l0_wc_properties(),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: temporary 64 KiB CUSTOM+WC+L0 heap + placed UAV buffer + Map R/W verification, dropped immediately.
    unsafe { device.CreateHeap(&desc, &mut heap) }
        .map_err(|e| format!("CreateHeap(CUSTOM+WC+L0, 64 KiB) failed: {e}"))?;
    let heap = heap.ok_or_else(|| "CreateHeap(CUSTOM+WC+L0) returned empty heap".to_owned())?;
    let buffer = place_plain(device, &heap, 0, PROBE_BYTES)
        .map_err(|e| format!("CreatePlacedResource(UAV, 64 KiB) failed: {e}"))?;
    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let no_read = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: `buffer` is a live 64 KiB buffer in a WRITE_COMBINE L0 heap.
    unsafe { buffer.Map(0, Some(&no_read), Some(&mut ptr)) }
        .map_err(|e| format!("Map(CUSTOM+WC+L0, 64 KiB) failed: {e}"))?;
    // SAFETY: `Map` succeeded on a 64 KiB buffer; `Unmap` runs unconditionally below.
    let rw = unsafe { crate::nvapi_vram::verify_mapped_64k(ptr.cast::<u8>()) };
    let no_written = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: paired with `Map` above before dropping `buffer` and `heap`.
    unsafe {
        buffer.Unmap(0, Some(&no_written));
    }
    rw
}

fn custom_l0_wc_properties() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_CUSTOM,
        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
        CreationNodeMask: 1,
        VisibleNodeMask: 1,
    }
}

/// Probes the best CPU-mappable UAV-capable heap tier on this GPU/OS once and logs the outcome.
fn probe_report() -> &'static ProbeReport {
    static REPORT: OnceLock<ProbeReport> = OnceLock::new();
    REPORT.get_or_init(|| {
        let policy = tier_policy();
        let required_bytes = required_twin_bytes();

        if matches!(policy, TierPolicy::Disabled) {
            let (chosen, reason) = choose_tier_from_facts(policy, false, None, None);
            tracing::warn!(
                tier = "Tier 4 (disabled)",
                policy = policy.label(),
                required_mb = required_bytes.div_ceil(1 << 20),
                "heap twin Tier 4: {reason}; automatically disabling VICTORY_HEAP_TWIN and VICTORY_CBV_ALIGN"
            );
            return ProbeReport {
                chosen,
                policy,
                nvapi_vidmem: None,
                l0_supported: None,
                reason,
            };
        }

        let (device, adapter_name) = match probe_d3d12_device() {
            Ok(pair) => pair,
            Err(why) => {
                tracing::warn!(
                    tier = "Tier 4 (disabled)",
                    policy = policy.label(),
                    reason = %why,
                    "heap twin Tier 4: no D3D12 probe device ({why}); automatically disabling VICTORY_HEAP_TWIN and VICTORY_CBV_ALIGN"
                );
                return ProbeReport {
                    chosen: None,
                    policy,
                    nvapi_vidmem: None,
                    l0_supported: Some(false),
                    reason: why,
                };
            }
        };

        let vendor_id = crate::dxgi::device_vendor_id(&device);
        let amd_safe = crate::dxgi::amd_safe_enabled();
        let policy = effective_policy_for_vendor(policy, vendor_id, amd_safe);
        let skip_nvapi = crate::dxgi::should_skip_nvapi_for_vendor(vendor_id, amd_safe);

        let need_t1 = matches!(
            policy,
            TierPolicy::Legacy { .. }
                | TierPolicy::Auto4Tier { .. }
                | TierPolicy::Pinned(RequestedTier::GpuUpload)
        );
        let gpu_upload_ok = need_t1 && check_gpu_upload_l1(&device);

        // Touch `nvapi64.dll` ONLY on NVIDIA (`skip_nvapi.is_none()`) and ONLY when the NVAPI / tier
        // controls are active, keeping default `Legacy` and NVIDIA behavior 100% untouched while
        // silently skipping `nvapi64.dll` on AMD (`0x1002`) and other non-NVIDIA adapters.
        let mut nvapi_vidmem: Option<crate::nvapi_vram::CpuVisibleVidmem> = None;
        let mut nvapi_driver: Option<u32> = None;
        let mut nvapi_probe_delta_kb: Option<u64> = None;
        let nvapi_owned: Option<Result<crate::nvapi_vram::NvapiHeapPropsMode, String>> =
            match (policy, skip_nvapi) {
                (TierPolicy::Auto4Tier { .. }, Some(skip_reason)) => {
                    (!gpu_upload_ok).then(|| Err(skip_reason.to_owned()))
                }
                (TierPolicy::Pinned(RequestedTier::Nvapi), Some(skip_reason)) => {
                    Some(Err(skip_reason.to_owned()))
                }
                (_, Some(_)) => None,
                (TierPolicy::Auto4Tier { .. }, None) if gpu_upload_ok => {
                    nvapi_vidmem = crate::nvapi_vram::query_cpu_visible_vidmem(&device).ok();
                    None
                }
                (TierPolicy::Auto4Tier { .. } | TierPolicy::Pinned(RequestedTier::Nvapi), None) => {
                    match crate::nvapi_vram::probe_device(&device, required_bytes) {
                        Ok(ok) => {
                            nvapi_vidmem = Some(ok.vidmem);
                            nvapi_driver = ok.driver_version;
                            nvapi_probe_delta_kb = Some(ok.probe_vidmem_delta_bytes >> 10);
                            Some(Ok(ok.props_mode))
                        }
                        Err(fail) => {
                            nvapi_vidmem = fail.vidmem;
                            Some(Err(fail.reason))
                        }
                    }
                }
                _ => None,
            };

        let need_l0 = match policy {
            TierPolicy::Legacy { allow_l0 } => !gpu_upload_ok && allow_l0,
            TierPolicy::Auto4Tier { allow_l0 } => {
                !gpu_upload_ok && !matches!(nvapi_owned, Some(Ok(_))) && allow_l0
            }
            TierPolicy::Pinned(RequestedTier::L0) => true,
            _ => false,
        };
        let l0_owned: Option<Result<(), String>> = need_l0.then(|| probe_custom_l0_wc(&device));
        let l0_supported = l0_owned.as_ref().map(Result::is_ok);

        let (chosen, reason) = choose_tier_from_facts(
            policy,
            gpu_upload_ok,
            nvapi_owned.as_ref().map(|r| r.as_ref().copied().map_err(String::as_str)),
            l0_owned.as_ref().map(|r| r.as_ref().copied().map_err(String::as_str)),
        );

        let vidmem_summary = match (nvapi_vidmem, skip_nvapi) {
            (Some(v), _) => format!(
                "total={} MiB ({} B), free={} MiB ({} B), ReBAR={}",
                v.total_mb(),
                v.total_bytes,
                v.free_mb(),
                v.free_bytes,
                v.rebar_active()
            ),
            (None, Some(_)) => "n/a (non-NVIDIA adapter)".into(),
            (None, None) => "not queried".into(),
        };

        match chosen {
            Some(kind) => {
                tracing::info!(
                    tier_num = kind.tier_number(),
                    tier = kind.short_label(),
                    policy = policy.label(),
                    adapter = %adapter_name,
                    nvapi_driver = %crate::nvapi_vram::format_driver_version(nvapi_driver),
                    cpu_visible_vram = %vidmem_summary,
                    probe_vidmem_delta_kb = nvapi_probe_delta_kb,
                    required_mb = required_bytes.div_ceil(1 << 20),
                    reason = %reason,
                    "heap twin startup tier selected: {} — {reason} (CPU-visible VRAM: {vidmem_summary})",
                    kind.short_label()
                );
            }
            None => {
                // In Legacy mode without NVAPI/TIER switches, preserve the familiar info-level skip
                // log; when 4-tier/tier mode hits Tier 4, emit an explicit Tier 4 startup warning.
                if matches!(policy, TierPolicy::Legacy { allow_l0: false }) {
                    tracing::info!(
                        tier = "Tier 4 (disabled)",
                        adapter = %adapter_name,
                        "VICTORY_HEAP_TWIN=1 skipped (Tier 4): {reason}; VICTORY_HEAP_TWIN and VICTORY_CBV_ALIGN disabled"
                    );
                } else {
                    tracing::warn!(
                        tier = "Tier 4 (disabled)",
                        policy = policy.label(),
                        adapter = %adapter_name,
                        cpu_visible_vram = %vidmem_summary,
                        required_mb = required_bytes.div_ceil(1 << 20),
                        reason = %reason,
                        "heap twin Tier 4: no supported CPU-mappable UAV twin heap ({reason}; CPU-visible VRAM: {vidmem_summary}); automatically disabling VICTORY_HEAP_TWIN and VICTORY_CBV_ALIGN"
                    );
                }
            }
        }

        ProbeReport {
            chosen,
            policy,
            nvapi_vidmem,
            l0_supported,
            reason,
        }
    })
}

fn twin_heap_kind() -> Option<TwinHeapKind> {
    probe_report().chosen
}

fn gpu_upload_supported() -> bool {
    twin_heap_kind().is_some()
}

/// Effective tier once `layout` is known (`total - prefix` bytes). If [`will_use`] probed early
/// before [`set_layout`] and a custom layout turns out larger than queried NVAPI free VRAM, falls
/// through cleanly to Tier 3 (`CustomL0Wc`) or Tier 4 (`None`).
fn effective_kind_for_bytes(needed_bytes: u64) -> Option<TwinHeapKind> {
    let report = probe_report();
    let kind = report.chosen?;
    if let TwinHeapKind::NvapiCpuVisibleVram(_) = kind
        && let Some(vidmem) = report.nvapi_vidmem
        && vidmem.free_bytes < needed_bytes
    {
        if report.policy.allows_l0_fallback() {
            let l0_ok = report.l0_supported.unwrap_or_else(|| {
                probe_d3d12_device()
                    .and_then(|(dev, _)| probe_custom_l0_wc(&dev))
                    .is_ok()
            });
            if l0_ok {
                tracing::warn!(
                    free_mb = vidmem.free_mb(),
                    needed_mb = needed_bytes.div_ceil(1 << 20),
                    "NVAPI CPU-visible VRAM free bytes below layout twin size; falling through to Tier 3 (CUSTOM L0 WRITE_COMBINE)"
                );
                return Some(TwinHeapKind::CustomL0Wc);
            }
        }
        tracing::warn!(
            free_mb = vidmem.free_mb(),
            needed_mb = needed_bytes.div_ceil(1 << 20),
            "NVAPI CPU-visible VRAM free bytes below layout twin size and Tier 3 unavailable; disabling VICTORY_HEAP_TWIN (Tier 4)"
        );
        return None;
    }
    Some(kind)
}

/// The heap to make private: when asked for, the build's heap is known, and
/// a CPU-mappable UAV-capable twin heap is supported (Tier 1 GPU_UPLOAD, Tier 2 NVAPI VRAM, or Tier 3 L0 WC).
pub(crate) fn wanted() -> Option<Layout> {
    if !asked() {
        return None;
    }
    let layout = LAYOUT.get().copied()?;
    let twin_bytes = layout.total.saturating_sub(layout.prefix) as u64;
    effective_kind_for_bytes(twin_bytes)?;
    Some(layout)
}

struct Twin {
    /// Title memory `[start, end)`.
    start: usize,
    end: usize,
    /// The twin mapped for the CPU (written, never read).
    mapped: usize,
    buffer: ID3D12Resource,
    gpu: u64,
    heap: ID3D12Heap,
    /// Of each [`CHUNK`]: whether the card reads it (a title buffer or a
    /// constant buffer is placed there, [`note_used`]). Only those are asked
    /// about and kept up to date; the kernel keeps the others' written pages
    /// until they are.
    used: Vec<AtomicBool>,
    /// Of each chunk: the asking (`crate::watch`) up to which the twin holds
    /// the CPU's writes.
    after: Mutex<Vec<u64>>,
}

// SAFETY: D3D12 objects are free-threaded; `mapped` is an address.
unsafe impl Send for Twin {}
// SAFETY: as above.
unsafe impl Sync for Twin {}

/// The unit the twin keeps up to date (2 MiB).
const CHUNK: usize = 2 << 20;
/// Chunks one piece of a sync holds at most (32 MiB).
const PIECE: usize = 16;

static TWIN: OnceLock<Twin> = OnceLock::new();
/// The twin's `[start, end)` for the quick look on hot paths (end 0: none).
static RANGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the last line: syncs, 4 KiB parts copied, microseconds, askings the
/// kernel could not answer, microseconds of them asking; syncs left out
/// (covered); 0; syncs that found theirs covered once they had the lock;
/// syncs ahead, their microseconds.
static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];

/// Whether the twin is made.
#[inline]
pub(crate) fn active() -> bool {
    RANGE[1].load(Relaxed) != 0
}

/// Size of the single GPU_UPLOAD heap shared by all the twin's buffers.
#[allow(dead_code)]
pub(crate) fn allocation_bytes() -> u64 {
    TWIN.get().map_or(0, |t| (t.end - t.start) as u64)
}

/// Whether `[at, at + len)` lies in `[start, end)`.
#[inline]
fn inside(start: u64, end: u64, at: u64, len: u64) -> bool {
    end != 0 && at >= start && at.checked_add(len).is_some_and(|e| e <= end)
}

/// The twin holding `[at, at + len)`.
#[inline]
fn of(at: u64, len: u64) -> Option<&'static Twin> {
    if !inside(RANGE[0].load(Relaxed), RANGE[1].load(Relaxed), at, len) {
        return None;
    }
    TWIN.get()
}

/// Whether `[at, at + len)` lies in the twinned memory.
#[inline]
pub(crate) fn contains(at: u64, len: u64) -> bool {
    active() && inside(RANGE[0].load(Relaxed), RANGE[1].load(Relaxed), at, len)
}

/// The first byte of the twinned memory, if it holds `at`.
pub(crate) fn start_of(at: u64) -> Option<u64> {
    contains(at, 1).then(|| RANGE[0].load(Relaxed))
}

/// The title's heap is private memory at `[at, at + len)` (`xmem`): the twin
/// of its parts after the layout's prefix is made.
pub(crate) fn heap_private(at: usize, len: usize) {
    let Some(layout) = wanted() else { return };
    if len <= layout.prefix {
        return;
    }
    if let Err(why) = make(at + layout.prefix, at + len) {
        tracing::warn!(why, "no twin of the title's graphics heap: its copies are made as for other memory (VICTORY_HEAP_TWIN)");
    }
}

struct AllocatedTwin {
    heap: ID3D12Heap,
    buffer: ID3D12Resource,
    mapped: usize,
    kind_label: String,
    vidmem_note: Option<String>,
}

fn allocate_standard_twin(
    device: &ID3D12Device,
    props: D3D12_HEAP_PROPERTIES,
    kind_label: &str,
    len: usize,
) -> Result<AllocatedTwin, String> {
    // (A heap's memory starts zeroed, as the title's fresh memory is.)
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: len as u64,
        Properties: props,
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    unsafe { device.CreateHeap(&desc, &mut heap) }
        .map_err(|e| format!("no {kind_label} twin heap of {} MB: {e}", len >> 20))?;
    let heap = heap.ok_or("no heap")?;
    let buffer =
        place_plain(device, &heap, 0, len as u64).map_err(|e| format!("no buffer: {e}"))?;
    let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
    let none = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: a live buffer in a CPU-visible heap.
    unsafe { buffer.Map(0, Some(&none), Some(&mut data)) }
        .map_err(|e| format!("not mapped: {e}"))?;
    if data.is_null() {
        // SAFETY: paired with `Map` above before returning.
        unsafe {
            buffer.Unmap(0, Some(&none));
        }
        return Err("Map returned NULL pointer".into());
    }
    Ok(AllocatedTwin {
        heap,
        buffer,
        mapped: data as usize,
        kind_label: kind_label.into(),
        vidmem_note: None,
    })
}

/// Validates that a full-size NVAPI twin allocation of `len` bytes genuinely charged `>= 25%` of
/// `len` (and at least `32 KiB`) from `NvAPI_D3D12_QueryCpuVisibleVidmem::freeBytes`.
///
/// Rejects silent driver placement in system RAM `L0` so `Auto4Tier` honestly falls back to Tier 3
/// (`CUSTOM L0 WRITE_COMBINE`) and `Pinned(Nvapi)` honestly reports failure instead of mislabeling
/// system RAM as Tier 2 VRAM.
fn confirm_nvapi_twin_vidmem_charge(
    len: usize,
    before_free_bytes: Option<u64>,
    after_free_bytes: Option<u64>,
) -> Result<u64, String> {
    let min_required = ((len as u64) >> 2).max(crate::nvapi_vram::MIN_PROBE_VIDMEM_DELTA_BYTES);
    match (before_free_bytes, after_free_bytes) {
        (Some(before), Some(after)) => {
            let used_bytes = before.saturating_sub(after);
            if used_bytes < min_required {
                Err(format!(
                    "CPU-visible VRAM free_bytes decreased by {} MiB ({} B) < 25% threshold {} MiB ({} B) for {} MiB twin (driver placed heap in system L0 rather than BAR1 VRAM)",
                    used_bytes >> 20,
                    used_bytes,
                    min_required >> 20,
                    min_required,
                    len >> 20
                ))
            } else {
                Ok(used_bytes)
            }
        }
        _ => Err(
            "NvAPI_D3D12_QueryCpuVisibleVidmem unavailable around twin allocation; cannot verify BAR1 VRAM charge".into(),
        ),
    }
}

fn allocate_nvapi_twin_for_mode(
    device: &ID3D12Device,
    mode: crate::nvapi_vram::NvapiHeapPropsMode,
    len: usize,
) -> Result<AllocatedTwin, String> {
    let before = crate::nvapi_vram::query_cpu_visible_vidmem(device).ok();
    let heap = crate::nvapi_vram::create_cpu_visible_heap(device, len as u64, mode)?;
    let buffer =
        place_plain(device, &heap, 0, len as u64).map_err(|e| format!("no buffer: {e}"))?;
    let mut data: *mut std::ffi::c_void = std::ptr::null_mut();
    let none = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: a live buffer in an NVAPI CPU-visible heap.
    unsafe { buffer.Map(0, Some(&none), Some(&mut data)) }
        .map_err(|e| format!("not mapped: {e}"))?;
    if data.is_null() {
        // SAFETY: paired with `Map` above before returning.
        unsafe {
            buffer.Unmap(0, Some(&none));
        }
        return Err("Map returned NULL pointer".into());
    }
    let after = crate::nvapi_vram::query_cpu_visible_vidmem(device).ok();
    let used_bytes = match confirm_nvapi_twin_vidmem_charge(
        len,
        before.map(|v| v.free_bytes),
        after.map(|v| v.free_bytes),
    ) {
        Ok(used) => used,
        Err(why) => {
            // SAFETY: unmap `buffer` before dropping `buffer` and `heap` so silent-L0 heaps are released cleanly.
            unsafe {
                buffer.Unmap(0, Some(&none));
            }
            return Err(why);
        }
    };
    let (b, a) = (
        before.expect("confirmed Some above"),
        after.expect("confirmed Some above"),
    );
    let vidmem_note = Some(format!(
        "vidmem_used={} MiB, free_before={} MiB, free_after={} MiB, total={} MiB",
        used_bytes >> 20,
        b.free_mb(),
        a.free_mb(),
        a.total_mb()
    ));
    Ok(AllocatedTwin {
        heap,
        buffer,
        mapped: data as usize,
        kind_label: format!("Tier 2 NVAPI CPU-visible VRAM ({})", mode.label()),
        vidmem_note,
    })
}

fn allocate_nvapi_twin(
    device: &ID3D12Device,
    preferred: crate::nvapi_vram::NvapiHeapPropsMode,
    len: usize,
) -> Result<AllocatedTwin, String> {
    let mut modes = Vec::with_capacity(crate::nvapi_vram::NvapiHeapPropsMode::CANDIDATES.len());
    modes.push(preferred);
    for candidate in crate::nvapi_vram::NvapiHeapPropsMode::CANDIDATES {
        if candidate != preferred {
            modes.push(candidate);
        }
    }
    let mut errors = Vec::new();
    for mode in modes {
        match allocate_nvapi_twin_for_mode(device, mode, len) {
            Ok(allocated) => return Ok(allocated),
            Err(why) => errors.push(format!("{}: {why}", mode.label())),
        }
    }
    Err(format!(
        "no NVAPI heap mode charged >=25% BAR1 CPU-visible VRAM for {} MiB twin: [{}]",
        len >> 20,
        errors.join("; ")
    ))
}

fn make(start: usize, end: usize) -> Result<(), String> {
    let host = crate::host::host().ok_or("no host device")?;
    let len = end - start;
    let kind = effective_kind_for_bytes(len as u64)
        .ok_or("no CPU-mappable UAV twin heap supported")?;
    if !crate::watch::can_track(start, end, false) {
        return Err("the kernel does not watch its writes".into());
    }
    let allocated = match kind {
        TwinHeapKind::GpuUploadL1 => allocate_standard_twin(
            &host.device,
            D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
                ..Default::default()
            },
            "Tier 1 GPU_UPLOAD L1 (ReBAR)",
            len,
        )?,
        TwinHeapKind::NvapiCpuVisibleVram(mode) => {
            match allocate_nvapi_twin(&host.device, mode, len) {
                Ok(ok) => ok,
                Err(nv_err) if tier_policy().allows_l0_fallback() => {
                    tracing::warn!(
                        mb = len >> 20,
                        error = %nv_err,
                        "Tier 2 NVAPI twin allocation of {} MiB failed at runtime ({nv_err}); falling through cleanly to Tier 3 (CUSTOM L0 WRITE_COMBINE)",
                        len >> 20
                    );
                    allocate_standard_twin(
                        &host.device,
                        custom_l0_wc_properties(),
                        "Tier 3 CUSTOM L0 WRITE_COMBINE (runtime fallback from Tier 2 NVAPI)",
                        len,
                    )?
                }
                Err(nv_err) => return Err(nv_err),
            }
        }
        TwinHeapKind::CustomL0Wc => allocate_standard_twin(
            &host.device,
            custom_l0_wc_properties(),
            "Tier 3 CUSTOM L0 WRITE_COMBINE (Win11 23H2 fallback)",
            len,
        )?,
    };

    let AllocatedTwin {
        heap,
        buffer,
        mapped,
        kind_label,
        vidmem_note,
    } = allocated;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    crate::host::name(&buffer, || {
        format!("twin of the title's graphics heap {start:#x}+{len:#x}")
    });
    let chunks = len.div_ceil(CHUNK);
    let twin = Twin {
        start,
        end,
        mapped,
        buffer,
        gpu,
        heap,
        used: (0..chunks).map(|_| AtomicBool::new(false)).collect(),
        after: Mutex::new(vec![0; chunks]),
    };
    if let Err(dup) = TWIN.set(twin) {
        let none = D3D12_RANGE { Begin: 0, End: 0 };
        // SAFETY: unmap duplicate buffer before releasing it.
        unsafe {
            dup.buffer.Unmap(0, Some(&none));
        }
        return Err("a twin is made already".into());
    }
    RANGE[0].store(start as u64, SeqCst);
    RANGE[1].store(end as u64, SeqCst);
    ahead();
    tracing::info!(
        start = format_args!("{start:#x}"),
        mb = len >> 20,
        gpu = format_args!("{gpu:#x}"),
        backing = %kind_label,
        nvapi_vidmem = vidmem_note.as_deref().unwrap_or("n/a"),
        "the title's graphics heap: a twin in {kind_label}, written by the CPU before submissions (VICTORY_HEAP_TWIN)"
    );
    Ok(())
}

/// The title's submissions, counted ([`title_submits`]), and the count when
/// the last complete sync began: what the title wrote before a submission
/// counted up to it is in the twin.
static SEQ: AtomicU64 = AtomicU64::new(0);
static SYNCED: AtomicU64 = AtomicU64::new(0);

/// The title submits `lists`: each host list is stamped with the count, so
/// that its host submission knows whether a sync since covered what the
/// title wrote before it.
pub(crate) fn title_submits(lists: &[crate::object::This]) {
    if !active() {
        return;
    }
    let seq = SEQ.fetch_add(1, SeqCst) + 1;
    WAKE.1.notify_one();
    // (Lists translated by threads of ours, `VICTORY_THIN`, have no host list
    // yet: their recordings take the count, [`stamp`].)
    for &l in lists {
        if let Some(host) = crate::list::host_list_held(l) {
            host.twin_seq.store(seq, SeqCst);
        }
    }
}

/// The count of the title's submissions now (0: no twin), for a recording
/// submitted just now ([`title_submits`] counted it).
pub(crate) fn stamp() -> u64 {
    if active() { SEQ.load(SeqCst) } else { 0 }
}

/// Steps of ours wrote title memory since the last sync, maybe in the twin.
static OURS: AtomicBool = AtomicBool::new(false);

/// A step of ours wrote `len` bytes of title memory at `at` (`len` of
/// `usize::MAX`: somewhere): the next sync is not left out.
pub(crate) fn ours(at: usize, len: usize) {
    if active() && (len == usize::MAX || contains(at as u64, len as u64)) {
        OURS.store(true, SeqCst);
    }
}

/// The count a host submission of `runs` needs covered: the latest of their
/// stamps (0: unknown, a sync is made).
pub(crate) fn needed(runs: &[&crate::host::HostList]) -> u64 {
    if !active() {
        return 0;
    }
    runs.iter().map(|r| r.twin_seq.load(SeqCst)).max().unwrap_or(0)
}

/// Whether a sync can be left out: none of our steps wrote since, the
/// submission's stamp is known and a sync begun after it was complete.
fn covered(ours: bool, needed: u64, synced: u64) -> bool {
    !ours && needed != 0 && synced >= needed
}

/// Before a host submission that needs `needed` ([`needed`]): the 4 KiB
/// parts of twinned memory the CPU wrote since the last sync are copied up,
/// unless a sync begun after the title submitted them covered it.
pub(crate) fn sync(needed: u64) {
    if !active() {
        return;
    }
    let ours = OURS.swap(false, SeqCst);
    if covered(ours, needed, SYNCED.load(SeqCst)) {
        STATS[5].fetch_add(1, Relaxed);
        return;
    }
    let started = std::time::Instant::now();
    // One sync at a time: the one ahead ([`ahead`]) may be covering these.
    let _one = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if covered(ours, needed, SYNCED.load(SeqCst)) {
        STATS[7].fetch_add(1, Relaxed);
    } else {
        let most = if !ours && needed == 0 { None } else { Some(PIECE) };
        sync_all(true, most);
        STATS[0].fetch_add(1, Relaxed);
    }
    STATS[2].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
}

/// One sync at a time.
static SYNC_LOCK: Mutex<()> = Mutex::new(());
/// Wakes [`ahead`] when the title submits.
static WAKE: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

/// The twin brought up to date; `parallel`: by threads of ours. False if
/// the kernel could not answer for some of it.
fn sync_all(parallel: bool, most: Option<usize>) -> bool {
    let seq = SEQ.load(SeqCst);
    let Some(t) = TWIN.get() else { return true };
    let all = sync_one(t, parallel, most);
    if all {
        SYNCED.fetch_max(seq, SeqCst);
    }
    all
}

/// A thread of ours syncing the twin as the title submits, ahead of our
/// submissions.
fn ahead() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-heap-twin".into()).spawn(|| {
            loop {
                {
                    let mut g = WAKE.0.lock().unwrap_or_else(|e| e.into_inner());
                    while SEQ.load(SeqCst) <= SYNCED.load(SeqCst) {
                        g = WAKE.1.wait_timeout(g, std::time::Duration::from_millis(50)).unwrap_or_else(|e| e.into_inner()).0;
                    }
                }
                let started = std::time::Instant::now();
                let all = {
                    let _one = SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    sync_all(false, serial_piece())
                };
                STATS[8].fetch_add(1, Relaxed);
                STATS[9].fetch_add(started.elapsed().as_micros() as u64, Relaxed);
                if !all {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        });
    });
}

fn chunk_span(start: usize, chunks: usize, at: usize, len: usize) -> (usize, usize) {
    let len = len.max(1);
    let first = (at - start) / CHUNK;
    let last = ((at + len - 1 - start) / CHUNK).min(chunks - 1);
    (first, last)
}

/// The card reads `[at, at + len)` from now on: its chunks are kept up to date.
pub(crate) fn note_used(at: u64, len: u64) {
    let Some(t) = of(at, len.max(1)) else { return };
    let (first, last) = chunk_span(t.start, t.used.len(), at as usize, len as usize);
    for used in &t.used[first..=last] {
        used.store(true, SeqCst);
    }
}

fn pieces(n: usize, used: impl Fn(usize) -> bool, most: Option<usize>) -> Vec<(usize, usize)> {
    let mut pieces = Vec::new();
    let mut c = 0;
    while c < n {
        if !used(c) {
            c += 1;
            continue;
        }
        let first = c;
        while c < n && most.is_none_or(|m| c - first < m) && used(c) {
            c += 1;
        }
        pieces.push((first, c));
    }
    pieces
}

fn advance(after: &mut [u64], pieces: &[(usize, usize)], done: &[u64]) -> bool {
    let mut all = true;
    for (&(first, end), &now) in pieces.iter().zip(done) {
        match now {
            0 => all = false,
            now => after[first..end].iter_mut().for_each(|a| *a = now),
        }
    }
    all
}

fn serial_piece() -> Option<usize> {
    static PIECE_CHUNKS: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *PIECE_CHUNKS.get_or_init(|| {
        let n = std::env::var("VICTORY_TWIN_AHEAD_PIECE").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n > 0);
        if let Some(n) = n {
            tracing::info!(chunks = n, "the heap twin's write-watch askings cut at {n} chunks of 2 MiB (VICTORY_TWIN_AHEAD_PIECE)");
        }
        n
    })
}

fn sync_one(t: &Twin, parallel: bool, most: Option<usize>) -> bool {
    let mut after = t.after.lock().unwrap_or_else(|e| e.into_inner());
    let joined = parallel && most.is_none() && can_join(&after);
    let most = if parallel && !joined { Some(PIECE) } else { most };
    let pieces = pieces(t.used.len(), |c| t.used[c].load(SeqCst), most);
    let done: Vec<AtomicU64> = pieces.iter().map(|_| AtomicU64::new(0)).collect();
    let seen: &[u64] = &after;
    let one = |k: usize| {
        let (first, end) = pieces[k];
        let since = seen[first..end].iter().copied().min().unwrap_or(0);
        let (from, to) = (t.start + first * CHUNK, (t.start + end * CHUNK).min(t.end));
        if let Some(now) = sync_run(t, from, to, since) {
            let now = if joined { now.max(since) } else { now };
            done[k].store(now, SeqCst);
        }
    };
    if parallel && pieces.len() > 1 {
        crate::land::each_view(false, pieces.len(), &one);
    } else {
        (0..pieces.len()).for_each(one);
    }
    let done: Vec<u64> = done.iter().map(|d| d.load(SeqCst)).collect();
    let all = advance(&mut after, &pieces, &done);
    if joined && !all {
        drop(after);
        return sync_one(t, parallel, Some(PIECE));
    }
    all
}

fn can_join(after: &[u64]) -> bool {
    after.len() > PIECE && after.windows(2).all(|pair| pair[0] == pair[1])
}

fn copy_runs(pages: &[usize], parts: &[u16], from: usize, to: usize) -> Vec<(usize, usize)> {
    let page = crate::watch::PAGE;
    let part = page / 16;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (&p, &mask) in pages.iter().zip(parts) {
        for k in (0..16).filter(|k| mask >> k & 1 != 0) {
            let at = p * page + k * part;
            match runs.last_mut() {
                Some((_, e)) if *e == at => *e = at + part,
                _ => runs.push((at, at + part)),
            }
        }
    }
    runs.into_iter()
        .map(|(a, b)| (a.max(from), b.min(to)))
        .filter(|(a, b)| b > a)
        .collect()
}

fn sync_run(t: &Twin, from: usize, to: usize, since: u64) -> Option<u64> {
    let asking = std::time::Instant::now();
    let Some((now, pages)) = crate::watch::writes_after(from, to, false, since) else {
        STATS[3].fetch_add(1, Relaxed);
        return None;
    };
    let parts = crate::watch::parts_written(&pages.iter().map(|&(p, _)| (p, since)).collect::<Vec<_>>());
    STATS[4].fetch_add(asking.elapsed().as_micros() as u64, Relaxed);
    let pages: Vec<usize> = pages.iter().map(|&(p, _)| p).collect();
    let mut copied = 0u64;
    for (a, b) in copy_runs(&pages, &parts, from, to) {
        // SAFETY: the title's committed private memory and the twin, mapped,
        // at the same offset; `[a, b)` lies in `[t.start, t.end)`.
        unsafe { std::ptr::copy_nonoverlapping(a as *const u8, (t.mapped + (a - t.start)) as *mut u8, b - a) };
        copied += ((b - a) / 4096) as u64;
    }
    STATS[1].fetch_add(copied, Relaxed);
    Some(now)
}

/// A step of ours copied `len` bytes into title memory at `at`: the same
/// bytes go into the twin now, if it has them.
pub(crate) fn wrote_through(at: usize, len: usize) {
    let Some(t) = of(at as u64, len as u64) else { return };
    // SAFETY: the title's memory just written and the twin at the same offset.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, (t.mapped + (at - t.start)) as *mut u8, len) };
}

/// `VICTORY_CBV_ALIGN`, 0 to 2, read once; 0 without `VICTORY_HEAP_TWIN=1`.
/// Level 2 is held to 1 unless `VICTORY_CBV_ALIGN_HEAP=1` also asks for it.
pub(crate) fn cbv_align_level() -> u32 {
    static LEVEL: OnceLock<u32> = OnceLock::new();
    *LEVEL.get_or_init(|| {
        let asked: u32 = std::env::var("VICTORY_CBV_ALIGN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        if asked > 0 && !self::asked() {
            tracing::warn!(asked, "VICTORY_CBV_ALIGN needs VICTORY_HEAP_TWIN=1: left off");
            return 0;
        }
        if asked > 0 && !gpu_upload_supported() {
            tracing::info!(
                asked,
                reason = %probe_report().reason,
                "VICTORY_CBV_ALIGN skipped (Tier 4): no supported GPU_UPLOAD / NVAPI / L0 WC twin heap ({})",
                probe_report().reason
            );
            return 0;
        }
        let heap_too = std::env::var("VICTORY_CBV_ALIGN_HEAP").is_ok_and(|v| v.trim() == "1");
        level_allowed(asked, heap_too)
    })
}

fn level_allowed(asked: u32, heap_too: bool) -> u32 {
    let level = asked.min(2);
    if level == 2 && !heap_too {
        tracing::warn!(
            "VICTORY_CBV_ALIGN=2 runs at 1: at 2 the title's material heap runs out in long play and the title writes outside it (VICTORY_CBV_ALIGN_HEAP=1 to test it anyway)"
        );
        return 1;
    }
    level
}

/// Whether constant buffer views in the twin are bound where the title wrote
/// them (`VICTORY_CBV_ALIGN` with the twin made, and renderer port 5 off).
#[inline]
pub(crate) fn cbv_direct() -> bool {
    active() && cbv_align_level() > 0 && !crate::port_cbv::on()
}

/// The buffer and host GPU address that read `bytes` at title `address` in
/// the twin, for a constant buffer view (`None`: not there).
pub(crate) fn constants_at(address: u64, bytes: u64) -> Option<(ID3D12Resource, u64)> {
    let t = of(address, bytes)?;
    note_used(address, bytes);
    Some((t.buffer.clone(), t.gpu + (address - t.start as u64)))
}

/// For the frame-rate line.
pub(crate) fn log(frames: f64) {
    if !active() {
        return;
    }
    let s = STATS.each_ref().map(|s| s.swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "the twin of the title's graphics heap (VICTORY_HEAP_TWIN=1), per frame: {:.1} syncs ({:.1} left out, covered), {:.0} parts of 4 KiB copied ({:.1} MB), {:.2} ms ({:.2} asking the write watch); {:.1} askings the kernel could not answer; {:.1} found covered once waited for; ahead: {:.1} syncs, {:.2} ms",
        s[0],
        s[5],
        s[1],
        s[1] * 4096.0 / (1 << 20) as f64,
        s[2] / 1000.0,
        s[4] / 1000.0,
        s[3],
        s[7],
        s[8],
        s[9] / 1000.0,
    );
}

fn place_plain(device: &ID3D12Device, heap: &ID3D12Heap, offset: u64, size: u64) -> windows::core::Result<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let mut placed: Option<ID3D12Resource> = None;
    // SAFETY: plain creation in a live heap.
    unsafe { device.CreatePlacedResource(heap, offset, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut placed)? };
    placed.ok_or_else(windows::core::Error::empty)
}

/// A buffer over title memory `[at, end)` (64 KiB aligned) in the twin, for
/// the title memory from `start` (`crate::port::place_in`).
pub(crate) fn place(device: &ID3D12Device, at: u64, end: u64, start: u64) -> windows::core::Result<crate::inplace::Placed> {
    let t = of(at, end - at).ok_or_else(windows::core::Error::empty)?;
    note_used(at, end - at);
    let buffer = place_plain(device, &t.heap, at - t.start as u64, end - at)?;
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() } + (start - at);
    Ok(crate::inplace::Placed {
        buffer,
        heap: t.heap.clone(),
        backing: crate::inplace::PlacementBacking::HeapTwin,
        gpu,
        bias: start - at,
        _view: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_two_needs_the_heap_switch() {
        assert_eq!(level_allowed(0, false), 0);
        assert_eq!(level_allowed(1, false), 1);
        assert_eq!(level_allowed(2, false), 1);
        assert_eq!(level_allowed(2, true), 2);
        assert_eq!(level_allowed(9, true), 2);
    }

    #[test]
    fn joining_a_large_range_requires_one_prior_epoch() {
        assert!(!can_join(&[41; PIECE]));
        let mut epochs = [41; PIECE + 1];
        assert!(can_join(&epochs));
        epochs[PIECE] = 42;
        assert!(!can_join(&epochs));
        epochs[PIECE] = 0;
        assert!(!can_join(&epochs));
    }

    #[test]
    fn off_unless_asked_and_known() {
        assert!(!active());
        assert!(!contains(0x1000_0000, 0x100));
        assert_eq!(start_of(0x1000_0000), None);
        assert_eq!(stamp(), 0);
        assert_eq!(needed(&[]), 0);
        assert!(!cbv_direct());
        assert_eq!(constants_at(0x1000_0000, 256).map(|(_, gpu)| gpu), None);
    }

    #[test]
    fn ranges_inside() {
        assert!(inside(0x1000, 0x3000, 0x1000, 0x2000));
        assert!(inside(0x1000, 0x3000, 0x2fff, 1));
        assert!(!inside(0x1000, 0x3000, 0x2fff, 2));
        assert!(!inside(0x1000, 0x3000, 0xfff, 1));
        assert!(!inside(0, 0, 0, 0));
        assert!(!inside(0x1000, u64::MAX, u64::MAX - 1, 4));
    }

    #[test]
    fn chunks_of_a_range() {
        let start = 0x1000_0000;
        assert_eq!(chunk_span(start, 8, start, 0), (0, 0));
        assert_eq!(chunk_span(start, 8, start, CHUNK), (0, 0));
        assert_eq!(chunk_span(start, 8, start, CHUNK + 1), (0, 1));
        assert_eq!(chunk_span(start, 8, start + CHUNK - 1, 2), (0, 1));
        assert_eq!(chunk_span(start, 2, start + CHUNK, 4 * CHUNK), (1, 1));
    }

    #[test]
    fn runs_of_used_chunks() {
        let used = [false, true, true, true, false, true, false, false, true, true];
        let at = |c: usize| used[c];
        assert_eq!(pieces(used.len(), at, None), vec![(1, 4), (5, 6), (8, 10)]);
        assert_eq!(pieces(used.len(), at, Some(2)), vec![(1, 3), (3, 4), (5, 6), (8, 10)]);
        assert!(pieces(4, |_| false, None).is_empty());
        assert_eq!(pieces(3, |_| true, Some(1)), vec![(0, 1), (1, 2), (2, 3)]);
    }

    #[test]
    fn askings_advance_only_where_answered() {
        let mut after = vec![3; 6];
        assert!(!advance(&mut after, &[(0, 2), (3, 5)], &[9, 0]));
        assert_eq!(after, vec![9, 9, 3, 3, 3, 3]);
        assert!(advance(&mut after, &[(2, 6)], &[11]));
        assert_eq!(after, vec![9, 9, 11, 11, 11, 11]);
    }

    #[test]
    fn written_parts_become_joined_copies() {
        let page = crate::watch::PAGE;
        let part = page / 16;
        let runs = copy_runs(&[2, 3], &[0b1000_0000_0000_0011, 1], 0, usize::MAX);
        assert_eq!(runs, vec![(2 * page, 2 * page + 2 * part), (2 * page + 15 * part, 3 * page + part)]);
        let runs = copy_runs(&[2], &[u16::MAX], 2 * page + part / 2, 2 * page + part);
        assert_eq!(runs, vec![(2 * page + part / 2, 2 * page + part)]);
        assert!(copy_runs(&[2], &[1], 3 * page, 4 * page).is_empty());
        assert!(copy_runs(&[2], &[0], 0, usize::MAX).is_empty());
    }

    #[test]
    fn a_sync_is_left_out_only_when_covered() {
        assert!(covered(false, 5, 5));
        assert!(covered(false, 5, 7));
        assert!(!covered(false, 5, 4));
        assert!(!covered(true, 5, 9));
        assert!(!covered(false, 0, 9));
    }

    #[test]
    fn tier_policy_defaults_off_and_parses_all_modes() {
        // Default when `VICTORY_HEAP_TWIN_NVAPI` and `VICTORY_HEAP_TWIN_TIER` are unset: Legacy!
        assert_eq!(
            parse_tier_policy(None, None, None),
            (TierPolicy::Legacy { allow_l0: false }, None)
        );
        assert_eq!(
            parse_tier_policy(Some("0"), None, Some("1")),
            (TierPolicy::Legacy { allow_l0: true }, None)
        );

        // `VICTORY_HEAP_TWIN_NVAPI=1` or `VICTORY_HEAP_TWIN_TIER=auto` enables 4-tier cascade.
        assert_eq!(
            parse_tier_policy(Some("1"), None, None),
            (TierPolicy::Auto4Tier { allow_l0: true }, None)
        );
        assert_eq!(
            parse_tier_policy(Some("1"), None, Some("0")),
            (TierPolicy::Auto4Tier { allow_l0: false }, None)
        );
        assert_eq!(
            parse_tier_policy(None, Some("auto"), None),
            (TierPolicy::Auto4Tier { allow_l0: true }, None)
        );

        // Explicit single-tier pinning (`VICTORY_HEAP_TWIN_TIER=gpu_upload|nvapi|l0|off`).
        assert_eq!(
            parse_tier_policy(None, Some("gpu_upload"), None),
            (TierPolicy::Pinned(RequestedTier::GpuUpload), None)
        );
        assert_eq!(
            parse_tier_policy(None, Some("NVAPI"), None),
            (TierPolicy::Pinned(RequestedTier::Nvapi), None)
        );
        assert_eq!(
            parse_tier_policy(Some("1"), Some("l0"), None),
            (TierPolicy::Pinned(RequestedTier::L0), None)
        );
        assert_eq!(
            parse_tier_policy(Some("1"), Some("off"), None),
            (TierPolicy::Disabled, None)
        );

        // Unknown value warns and falls back cleanly.
        let (fallback, warn) = parse_tier_policy(None, Some("bogus"), Some("1"));
        assert_eq!(fallback, TierPolicy::Legacy { allow_l0: true });
        assert!(warn.is_some());
    }

    #[test]
    fn four_tier_cascade_falls_through_cleanly() {
        use crate::nvapi_vram::NvapiHeapPropsMode::CustomWcL0;

        let auto = TierPolicy::Auto4Tier { allow_l0: true };

        // Tier 1 wins on Win11 24H2 + ReBAR.
        assert_eq!(
            choose_tier_from_facts(auto, true, Some(Ok(CustomWcL0)), Some(Ok(()))).0,
            Some(TwinHeapKind::GpuUploadL1)
        );

        // Tier 2 wins on Win11 23H2 when NVAPI 64 KiB probe succeeds.
        assert_eq!(
            choose_tier_from_facts(auto, false, Some(Ok(CustomWcL0)), Some(Ok(()))).0,
            Some(TwinHeapKind::NvapiCpuVisibleVram(CustomWcL0))
        );

        // Tier 2 failure (e.g. 256 MB BAR1 free < 174 MB needed, or AMD GPU) falls through to Tier 3!
        let (tier3, why3) = choose_tier_from_facts(
            auto,
            false,
            Some(Err("insufficient CPU-visible VRAM: free=160 MiB < required=174 MiB")),
            Some(Ok(())),
        );
        assert_eq!(tier3, Some(TwinHeapKind::CustomL0Wc));
        assert!(why3.contains("insufficient CPU-visible VRAM"));

        // Tier 4 (`None`) when all tiers fail -> disables HEAP_TWIN and CBV_ALIGN.
        let (tier4, why4) = choose_tier_from_facts(
            auto,
            false,
            Some(Err("nvapi64.dll not found")),
            Some(Err("CreateHeap failed")),
        );
        assert_eq!(tier4, None);
        assert!(why4.contains("nvapi64.dll not found"));
        assert!(why4.contains("CreateHeap failed"));

        // Legacy mode never selects Tier 2 even if passed.
        assert_eq!(
            choose_tier_from_facts(
                TierPolicy::Legacy { allow_l0: false },
                false,
                Some(Ok(CustomWcL0)),
                Some(Ok(())),
            )
            .0,
            None
        );

        // Pinned `nvapi` does not silently measure `l0` if NVAPI fails.
        assert_eq!(
            choose_tier_from_facts(
                TierPolicy::Pinned(RequestedTier::Nvapi),
                true,
                Some(Err("BAR1 full")),
                Some(Ok(())),
            )
            .0,
            None
        );
    }

    #[test]
    fn nvapi_twin_rejects_silent_l0_placement() {
        let twin_len: usize = 174 << 20; // 174 MiB RAGE 9 graphics heap tail
        let free_before: u64 = 11_900 << 20;

        // 0-byte BAR1 charge (driver silently placed heap in system RAM `L0`) -> rejected!
        let err_zero =
            confirm_nvapi_twin_vidmem_charge(twin_len, Some(free_before), Some(free_before))
                .unwrap_err();
        assert!(err_zero.contains("system L0"));

        // < 25% BAR1 charge (e.g. 40 MiB < 43.5 MiB threshold) -> rejected!
        assert!(
            confirm_nvapi_twin_vidmem_charge(
                twin_len,
                Some(free_before),
                Some(free_before - (40 << 20)),
            )
            .is_err()
        );

        // Unverified (missing `QueryCpuVisibleVidmem`) -> rejected!
        assert!(confirm_nvapi_twin_vidmem_charge(twin_len, Some(free_before), None).is_err());
        assert!(confirm_nvapi_twin_vidmem_charge(twin_len, None, Some(free_before)).is_err());

        // >= 25% BAR1 charge (e.g. full 174 MiB charged in BAR1 VRAM) -> accepted!
        assert_eq!(
            confirm_nvapi_twin_vidmem_charge(
                twin_len,
                Some(free_before),
                Some(free_before - (twin_len as u64)),
            ),
            Ok(twin_len as u64)
        );
    }

    #[test]
    fn amd_vendor_skips_nvapi_and_selects_gpu_upload_or_l0_while_nvidia_unchanged() {
        use crate::dxgi::{VENDOR_AMD, VENDOR_NVIDIA, should_skip_nvapi_for_vendor};

        // NVIDIA (`0x10DE`) policy is 100% unchanged even if `VICTORY_AMD_SAFE=1` is set!
        for amd_safe in [false, true] {
            assert_eq!(
                effective_policy_for_vendor(
                    TierPolicy::Pinned(RequestedTier::Nvapi),
                    Some(VENDOR_NVIDIA),
                    amd_safe,
                ),
                TierPolicy::Pinned(RequestedTier::Nvapi)
            );
            assert_eq!(
                should_skip_nvapi_for_vendor(Some(VENDOR_NVIDIA), amd_safe),
                None
            );
        }

        // AMD (`0x1002`) with `VICTORY_AMD_SAFE=1` relaxes a pinned `nvapi` tier to `Auto4Tier`.
        assert_eq!(
            effective_policy_for_vendor(
                TierPolicy::Pinned(RequestedTier::Nvapi),
                Some(VENDOR_AMD),
                true,
            ),
            TierPolicy::Auto4Tier { allow_l0: true }
        );

        let skip_reason = should_skip_nvapi_for_vendor(Some(VENDOR_AMD), false).unwrap();
        let auto = TierPolicy::Auto4Tier { allow_l0: true };

        // AMD on Win11 24H2 + SAM/ReBAR (`gpu_upload_ok == true`): Tier 1 (`GPU_UPLOAD`) wins cleanly!
        assert_eq!(
            choose_tier_from_facts(auto, true, None, None).0,
            Some(TwinHeapKind::GpuUploadL1)
        );

        // AMD on Win11 23H2 (`gpu_upload_ok == false`): skips `nvapi64.dll` and selects Tier 3 (`L0 WC`)!
        assert_eq!(
            choose_tier_from_facts(auto, false, Some(Err(skip_reason)), Some(Ok(()))).0,
            Some(TwinHeapKind::CustomL0Wc)
        );
    }
}
