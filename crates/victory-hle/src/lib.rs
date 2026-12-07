//! Our implementation of the Xbox system API surface.
//!
//! A title imports from three kinds of DLLs, and each gets its own policy:
//!
//! | kind | examples | handled by |
//! |------|----------|------------|
//! | Windows API sets the console shares with PC | `api-ms-win-core-synch-*`, `ws2_32.dll` | host pass-through, overridden here where console behaviour differs (paths, memory) |
//! | console-only system APIs | `xgameruntime.dll`, `xmem.dll`, `d3d12_xs.dll` | implemented here, in [`modules`] |
//! | anything else | | an unimplemented-import stub from the loader |
//!
//! Resolution order for every import: an implementation in [`modules`],
//! then the host if [`HostPolicy`] allows that DLL, then `Missing`.

/// Asserts a struct's size and field offsets: the numbers a C++ probe
/// prints for the struct titles pass
/// (`sizeof`/`offsetof`).
#[cfg(test)]
macro_rules! assert_layout {
    ($t:ty, $size:expr, { $($field:ident: $offset:expr),* $(,)? }) => {{
        assert_eq!(::core::mem::size_of::<$t>(), $size, "size of {}", stringify!($t));
        $(
            assert_eq!(
                ::core::mem::offset_of!($t, $field),
                $offset,
                "{}.{}",
                stringify!($t),
                stringify!($field)
            );
        )*
    }};
}

mod host;
mod image_watch;
#[cfg(windows)]
pub use victory_gpu::frame::decline_coupled_interval;
#[cfg(all(windows, feature = "diagnostics"))]
pub use victory_gpu::frame_phase;
pub use victory_gpu::frames_begun;

pub mod awake;
pub mod modules;
#[cfg(windows)]
pub mod mousehook;
mod registry;
pub mod runtime;

pub use host::HostPolicy;
pub use registry::{HleExport, HleModule, registry};
pub use victory_gpu::console;
/// The title's acceleration-structure builder, watched for sizes answered
/// at its call (`VICTORY_BVH_SIZE_ANSWER`).
#[cfg(windows)]
pub use victory_gpu::dxr;
/// DLSS and frame generation (`VICTORY_DLSS`, `VICTORY_FRAMEGEN`).
#[cfg(windows)]
pub use victory_gpu::streamline;
pub use victory_gpu::save_share;
/// Lines the start adds to the notice at the top of the picture.
#[cfg(windows)]
pub use victory_gpu::start_notice;
#[cfg(windows)]
pub use victory_gpu::reserve_upload_space;
#[cfg(all(windows, feature = "diagnostics"))]
pub use victory_gpu::replay;

#[cfg(windows)]
pub use victory_gpu::pipeline::known as known_pipelines;
#[cfg(windows)]
pub use victory_gpu::heap_hooks;
#[cfg(windows)]
pub use victory_gpu::copyback;
#[cfg(windows)]
pub use victory_gpu::slotfree;
#[cfg(windows)]
pub use victory_gpu::heapfeed;
#[cfg(windows)]
pub use victory_gpu::{ls_texevents, mips, pager, pieces, rootsize, streamed, title_wc_heap, wcdemand, wcheap};
/// The known build's graphics heap, for `VICTORY_HEAP_TWIN=1` / `VICTORY_FED_HEAP=1`.
#[cfg(windows)]
pub use victory_gpu::heap_twin_layout;
/// Whether `VICTORY_FED_HEAP` is active (`1|on|verify|watch`).
#[cfg(windows)]
pub use victory_gpu::fed_heap_enabled;
/// Whether S9 Enhanced Barriers (`VICTORY_LS_ENHANCED_BARRIERS=1`) were requested.
#[cfg(windows)]
pub use victory_gpu::enhanced_barriers_requested;
/// S11-B (`VICTORY_LS_SHADER_REPLACE=1`, default OFF) startup banner hook.
pub use victory_gpu::shader_replace::init_at_startup as init_shader_replace;
/// The `VICTORY_CBV_ALIGN` level to apply before title code runs.
#[cfg(windows)]
pub use victory_gpu::cbv_align_level;
#[cfg(windows)]
pub use victory_gpu::{
    adapter_supports_dxr11, apply_hw_rt_startup_map, camera_speed_mps, parse_settings_file_bytes,
    stream_prefetch_enabled, stream_prefetch_headroom, update_stream_pool_stats,
    use_engine_split_hook, use_present_hook, use_rage_watches_hook, wants_hw_rt_candidate,
    write_diag_line,
};
#[cfg(windows)]
pub use victory_gpu::screenshot::request as request_screenshot;
#[cfg(windows)]
pub use victory_gpu::set_panel_mode;
#[cfg(windows)]
pub use victory_gpu::{WorldReadiness, world_readiness};
#[cfg(windows)]
pub use modules::dstorage::{
    pending_requests as dstorage_pending_requests, take_trace_window_summary,
};
#[cfg(windows)]
pub use modules::gameinput::set_bench_pad;

use victory_loader::{ImportResolver, Provenance, Resolution};
use victory_pe::ImportSymbol;

/// Resolves a title's imports against our runtime and the host.
#[derive(Debug, Default)]
pub struct HleResolver {
    pub host: HostPolicy,
}

impl HleResolver {
    pub fn new(host: HostPolicy) -> Self {
        #[cfg(windows)]
        if victory_gpu::trace_log::enabled() {
            modules::dstorage::ensure_trace_hooks_registered();
        }
        HleResolver { host }
    }

    /// Where an import would come from, without binding anything.
    pub fn classify(&self, dll: &str, symbol: &ImportSymbol) -> Option<Provenance> {
        match self.resolve(dll, symbol) {
            Resolution::Found { provenance, .. } => Some(provenance),
            Resolution::Missing => None,
        }
    }
}

impl ImportResolver for HleResolver {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        // Ordinal imports look up `#n`.
        if let Some(address) = registry::lookup(dll, &symbol.to_string()) {
            return Resolution::Found {
                address,
                provenance: Provenance::Hle,
            };
        }
        match self.host.resolve(dll, symbol) {
            Some(address) => Resolution::Found {
                address,
                provenance: Provenance::Host,
            },
            None => Resolution::Missing,
        }
    }
}

// The registry is code-only, so the "Missing" outcome can be checked on any
// host; host pass-through itself needs Windows.
#[cfg(test)]
mod tests {
    use super::*;

    fn name(n: &str) -> ImportSymbol {
        ImportSymbol::Name {
            hint: 0,
            name: n.into(),
        }
    }

    #[test]
    fn console_api_resolves_to_hle() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("XGameRuntime.dll", &name("XGameRuntimeInitialize")),
            Some(Provenance::Hle)
        );
    }

    #[test]
    fn strict_policy_reports_missing() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("api-ms-win-core-synch-l1-1-0.dll", &name("Sleep")),
            None
        );
    }

    /// ExitProcess is an exit a title can reach without the CRT's exit:
    /// it must be ours, so the loader's process-detach notices run before
    /// the host ends the process.
    #[test]
    fn exit_process_resolves_to_our_export() {
        let r = HleResolver::default();
        for dll in [
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processthreads-l1-1-0.dll",
        ] {
            assert_eq!(
                r.classify(dll, &name("ExitProcess")),
                Some(Provenance::Hle),
                "{dll}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn shared_api_sets_pass_through_to_host() {
        let r = HleResolver::default();
        assert_eq!(
            r.classify("api-ms-win-core-synch-l1-2-0.dll", &name("Sleep")),
            Some(Provenance::Host)
        );
        // Console-only DLLs never pass through.
        assert_eq!(
            r.classify("xmem.dll", &name("XMemSetAllocationHooks")),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn overrides_win_over_host() {
        let r = HleResolver::default();
        assert_eq!(
            r.classify(
                "api-ms-win-core-libraryloader-l1-2-0.dll",
                &name("GetModuleHandleW")
            ),
            Some(Provenance::Hle)
        );
    }

    // #510: the RPC runtime's GUID calls are ours, so the DLL itself stays
    // outside the host policy (its own `ws2_32` imports would be a network
    // path `modules::net` never sees).
    #[test]
    fn the_rpc_runtime_is_implemented_here() {
        let r = HleResolver::new(HostPolicy::none());
        for call in [
            "UuidCreate",
            "UuidCreateSequential",
            "UuidFromStringA",
            "UuidFromStringW",
            "UuidToStringA",
            "UuidToStringW",
            "RpcStringFreeA",
            "RpcStringFreeW",
        ] {
            assert_eq!(
                r.classify("rpcrt4.dll", &name(call)),
                Some(Provenance::Hle),
                "{call}"
            );
        }
        // A call we do not implement is not passed to the host either.
        assert_eq!(r.classify("rpcrt4.dll", &name("RpcServerRegisterIf")), None);
    }
}
