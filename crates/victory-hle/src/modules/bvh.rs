//! Opt-in HLE import stub for `XboxBvhBuilder.dll` (`VICTORY_BVH_STUB=1`).
//!
//! When GPU ray-tracing BVH building is off (`VICTORY_BVH_BUILDER != 1`),
//! `victory-gpu` already drops every compute/indirect dispatch recorded by
//! `XboxBvhBuilder.dll`, yet RAGE 9 and `XboxBvhBuilder.dll` still spend CPU
//! time every frame encoding batched build/rehydrate/copy command-list state
//! and barriers.
//!
//! Enabling `VICTORY_BVH_STUB=1` (while `VICTORY_BVH_BUILDER != 1`) intercepts
//! ONLY the command-list-recording methods (`Build*`, `Rehydrate*`, `Copy*`)
//! and returns immediately (`void` / `S_OK`), while forwarding constructor,
//! destructor, `GetRaytracingAccelerationStructurePrebuildInfo`,
//! `Set64BitMortonCodes`, and `ValidateRehydrateAccelerationStructureBuildDesc`
//! straight to the real `XboxBvhBuilder.dll` so RAGE 9 sizes its pools
//! identically.

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;

const BUILD_SINGLE: &str = "?BuildRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@IPEBUD3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC@@@Z";
const BUILD_BATCHED_2X: &str = "?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList6@@IPEBUD3D12XBOX_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_BATCHED_DESC2@@@Z";
const COPY_AS: &str = "?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@QEAAXPEAUID3D12GraphicsCommandList4@@_K1W4D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE@@@Z";
const REHYDRATE_BATCHED_2X: &str = "?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@PEB_K@Z";
const REHYDRATE_BATCHED_X: &str = "?RehydrateRaytracingAccelerationStructureBatchedX@XboxBvhBuilder@@QEAAJPEAUID3D12GraphicsCommandList8@@IPEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z";
const REHYDRATE_X: &str = "?RehydrateRaytracingAccelerationStructureX@XboxBvhBuilder@@QEAAJPEAUID3D12Device11@@PEBUD3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC@@@Z";

/// Counters: `[0]` builds skipped, `[1]` copies skipped, `[2]` rehydrates skipped.
static SKIPPED: [AtomicU64; 3] = [
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
];

fn parse_enabled(
    stub_val: Option<&OsStr>,
    builder_val: Option<&OsStr>,
    hw_rt_val: Option<&OsStr>,
) -> bool {
    let builder_on = builder_val
        .and_then(OsStr::to_str)
        .is_some_and(|v| v.trim() == "1");
    let hw_rt_on = hw_rt_val
        .and_then(OsStr::to_str)
        .is_some_and(|v| v.trim() == "1");
    if builder_on || hw_rt_on {
        return false;
    }
    stub_val
        .and_then(OsStr::to_str)
        .is_some_and(|v| v.trim() == "1")
}

/// Whether `VICTORY_BVH_STUB=1` is active (always false if `VICTORY_BVH_BUILDER=1` or `VICTORY_HW_RT=1`).
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_enabled(
            std::env::var_os("VICTORY_BVH_STUB").as_deref(),
            std::env::var_os("VICTORY_BVH_BUILDER").as_deref(),
            std::env::var_os("VICTORY_HW_RT").as_deref(),
        );
        if on {
            tracing::info!(
                "XboxBvhBuilder stub active (VICTORY_BVH_STUB=1): Build/Rehydrate/Copy return S_OK; PrebuildInfo forwards to the title DLL"
            );
        }
        on
    })
}

fn note(slot: usize, what: &'static str) {
    let n = SKIPPED[slot].fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || (n.is_power_of_two() && n >= 1024) {
        tracing::info!(calls = n, "XboxBvhBuilder stub skipped {what}");
    }
}

extern "system" fn stub_build_single(
    _this: usize,
    _list: usize,
    _desc: usize,
    _postbuild_count: u32,
    _postbuild_descs: usize,
) {
    note(0, "BuildRaytracingAccelerationStructure");
}

extern "system" fn stub_build_batched_2x(
    _this: usize,
    _list: usize,
    _count: u32,
    _descs: usize,
) {
    note(0, "BuildRaytracingAccelerationStructureBatched2X");
}

extern "system" fn stub_copy_as(
    _this: usize,
    _list: usize,
    _dst: u64,
    _src: u64,
    _mode: u32,
) {
    note(1, "CopyRaytracingAccelerationStructure");
}

extern "system" fn stub_rehydrate_batched_2x(
    _this: usize,
    _list: usize,
    _count: u32,
    _descs: usize,
    _streams: usize,
) -> i32 {
    note(2, "RehydrateRaytracingAccelerationStructureBatched2X");
    0 // S_OK
}

extern "system" fn stub_rehydrate_batched_x(
    _this: usize,
    _list: usize,
    _count: u32,
    _descs: usize,
) -> i32 {
    note(2, "RehydrateRaytracingAccelerationStructureBatchedX");
    0 // S_OK
}

extern "system" fn stub_rehydrate_x(
    _this: usize,
    _device: usize,
    _desc: usize,
) -> i32 {
    note(2, "RehydrateRaytracingAccelerationStructureX");
    0 // S_OK
}

fn is_bvh_dll(dll: &str) -> bool {
    let base = dll.rsplit(['\\', '/']).next().unwrap_or(dll);
    base.eq_ignore_ascii_case("xboxbvhbuilder.dll") || base.eq_ignore_ascii_case("xboxbvhbuilder")
}

/// Returns the stub function address when `VICTORY_BVH_STUB=1` and `dll!name`
/// is a command-list-recording `XboxBvhBuilder.dll` export.
pub fn wrap(dll: &str, name: &str, address: usize) -> usize {
    if !enabled() || !is_bvh_dll(dll) {
        return address;
    }
    match name {
        BUILD_SINGLE => stub_build_single as *const () as usize,
        BUILD_BATCHED_2X => stub_build_batched_2x as *const () as usize,
        COPY_AS => stub_copy_as as *const () as usize,
        REHYDRATE_BATCHED_2X => stub_rehydrate_batched_2x as *const () as usize,
        REHYDRATE_BATCHED_X => stub_rehydrate_batched_x as *const () as usize,
        REHYDRATE_X => stub_rehydrate_x as *const () as usize,
        _ => address,
    }
}

/// [`ImportResolver`] wrapping `XboxBvhBuilder.dll` recording imports when
/// `VICTORY_BVH_STUB=1` (and `VICTORY_BVH_BUILDER != 1`).
pub struct StubBvh<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for StubBvh<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        match self.inner.resolve(dll, symbol) {
            Resolution::Found { address, provenance }
                if provenance == Provenance::Title =>
            {
                let address = match symbol {
                    ImportSymbol::Name { name, .. } => wrap(dll, name, address),
                    ImportSymbol::Ordinal(_) => address,
                };
                Resolution::Found { address, provenance }
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_and_hw_rt_flags_override_stub() {
        assert!(!parse_enabled(None, None, None));
        assert!(!parse_enabled(Some(OsStr::new("0")), None, None));
        assert!(parse_enabled(Some(OsStr::new("1")), None, None));
        assert!(parse_enabled(Some(OsStr::new("1")), Some(OsStr::new("0")), Some(OsStr::new("0"))));
        assert!(!parse_enabled(Some(OsStr::new("1")), Some(OsStr::new("1")), None));
        assert!(!parse_enabled(Some(OsStr::new("1")), None, Some(OsStr::new("1"))));
    }

    #[test]
    fn dll_name_matching() {
        assert!(is_bvh_dll("XboxBvhBuilder.dll"));
        assert!(is_bvh_dll("xboxbvhbuilder.dll"));
        assert!(is_bvh_dll("G:\\Game\\XboxBvhBuilder.dll"));
        assert!(!is_bvh_dll("Bink2Scarlett.dll"));
    }

    #[test]
    fn rehydrate_stub_returns_s_ok() {
        assert_eq!(stub_rehydrate_batched_2x(0, 0, 0, 0, 0), 0);
        assert_eq!(stub_rehydrate_batched_x(0, 0, 0, 0), 0);
        assert_eq!(stub_rehydrate_x(0, 0, 0), 0);
    }
}
