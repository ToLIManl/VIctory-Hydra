//! `victory-rage-hook` v3 (Stage 20 Track R): Reusable RAGE 9 (`game_scarlett_master.exe`
//! `1.0.2.1`) live hook framework, `.pdata`-verified dynamic RVA detours (`R1`), per-thread
//! and per-caller engine profiler (`R2` -> `ENGINE_SPLIT`), minimal-overhead title thread
//! sampling profiler (`R3` -> `ENGINE_SAMPLE`), `.data`/`.bss`-enforced frame-boundary atomic
//! writes (`R4`), unlimited named live watches wired into the F3 overlay + indexed `peek`/`poke`
//! (`R5`), `VirtualQuery`-validated multi-level pointer chains with external `structs.txt`
//! decoding (`R6`), and `.data`/`.bss` memory snapshots & diffs (`R7`).
//!
//! ### Supported `structs.txt` Syntax (`R6`)
//! Loaded from `D:\down\GTA.6.Recomp-InsaneRamZes\Launcher\engine-research\structs.txt`
//! (or `VICTORY_RAGE_STRUCTS_FILE`, always verified outside `.victory-root` via
//! [`victory_core::ensure_outside_repo`]). Both block and line formats are supported and
//! may be mixed freely (`#` and `//` start comments):
//!
//! 1. **Block format:**
//!    ```text
//!    struct CCamera {
//!        +0x00 fov: f32,
//!        +0x04 aspect: f32,
//!        +0x10 flags: u32,
//!        +0x18 owner: ptr,
//!        +0x20 raw_tag: hex:16
//!    }
//!    ```
//! 2. **Line format (`<StructName> <+0xOff> <field_name> <type>`):**
//!    ```text
//!    CCamera +0x00 fov f32
//!    CCamera +0x04 aspect f32
//!    CCamera +0x10 flags u32
//!    ```
//! Supported field types: `u8`, `u16`, `u32`, `u64`, `i32`, `f32`, `f64`, `ptr`, `hex:<len>`.
//!
//! ### Asset Policy & Safety (`П1`, `П3`, `П9`)
//! - Everything is **OFF by default** (`VICTORY_RAGE_HOOK=1` required to attach; `profile.sample`
//!   defaults to `0`; watches/hooks/snapshots only run when explicitly configured).
//! - Snapshots (`R7`) and `structs.txt` (`R6`) refuse any destination or source inside a
//!   directory hierarchy containing `.victory-root`.
//! - Dynamic hook removal (`hook.remove=<name>`) atomically clears the slot's enable flag so
//!   its entry stub jumps straight to the relocated prologue without re-patching `.text` while
//!   title threads execute.
//! - Live data writes (`R4`/`R5`) are restricted to writable non-executable `.data`/`.bss`
//!   sections, queued onto `on_frame_boundary()` (`Present`), applied with atomic stores, and
//!   logged with `frame`, `rva`, and `old -> new`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering,
};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree, SetLastError,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_CONTROL_AMD64, FlushInstructionCache, GetThreadContext,
    RtlCaptureStackBackTrace,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOPY, VirtualProtect, VirtualQuery,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription,
    GetThreadTimes, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
    WaitOnAddress,
};

use crate::callhook::{Before, Regs};
use victory_core::dirty_hints;

/// Default external research root (outside `.victory-root`).
pub const DEFAULT_RESEARCH_DIR: &str =
    r"D:\down\GTA.6.Recomp-InsaneRamZes\Launcher\engine-research";

/// Return hook callback: receives mutable pointer to return value (`rax`) and
/// writable pointer to the return-address slot (`*mut u64`) where the original
/// caller return address must be written before returning.
pub type ReturnAfter = unsafe extern "C" fn(*mut u64, *mut u64);

/// Verified RAGE 9 (`game_scarlett_master.exe` `1.0.2.1`, Xbox Series X|S)
/// image RVAs and expected byte sequences.
pub mod sdk {
    /// Expected `SizeOfImage` of `game_scarlett_master.exe` `1.0.2.1`.
    pub const EXPECTED_IMAGE_SIZE: usize = 0x0b06_d000;
    /// Expected COFF `TimeDateStamp` of `game_scarlett_master.exe` `1.0.2.1`.
    pub const EXPECTED_TIMESTAMP: u32 = 0x6af7_83d4;

    /// `f32`: Master world LOD scale global (stock Series X = `0.75`, Series S = `0.50`).
    pub const LOD_SCALE_GLOBAL: usize = 0xa15e200;
    /// `f32`: Derived LOD range (`clamp(lodScale, 0, 1) * 950.0 + 50.0`) written by `+0x5edebc0`.
    pub const LOD_SCALE_DERIVED_GLOBAL: usize = 0x6b520b0;
    /// `f32`: Small-object cull pixel threshold global (stock = `1.0`).
    pub const SMALL_CULL_GLOBAL: usize = 0x684984c;
    /// `f32`: Vehicle LOD bias global (`<vehicleLodBias>`, verified at `+0x551879d`:
    /// `distance_scale = 1.0 + vehicleLodBias`, stock = `0.0`, positive = higher detail further,
    /// negative = low-poly sooner; `-1.0` collapses vehicle LOD distance to `0.0`!).
    pub const VEHICLE_LOD_BIAS_GLOBAL: usize = 0x8fe0850;
    /// Verified `CSettingsManager::ApplySettings` (`+0x22434a0`) scalar globals for live inspection.
    pub const SETTINGS_VOL_RAYMARCH_Q: usize = 0x849ad38;
    pub const SETTINGS_VOL_CLOUD_Q: usize = 0x849ad3c;
    pub const SETTINGS_FLAG_876FEA0: usize = 0x876fea0;
    pub const SETTINGS_INT_85642B4: usize = 0x85642b4;
    pub const SETTINGS_FLAG_A943950: usize = 0xa943950;
    pub const SETTINGS_INT_6ADE5BC: usize = 0x6ade5bc;
    pub const SETTINGS_INT_84DB78C: usize = 0x84db78c;
    /// `u32`: Active shadow cascade count (stock = `4`, valid `1..=4`).
    pub const SHADOW_CASCADE_COUNT_GLOBAL: usize = 0x84dce38;
    /// `f32`: `1024.0 / shadow_res` inverse shadow texel scale.
    pub const SHADOW_INV_RES_GLOBAL: usize = 0x84ddbc0;
    /// `u8`: Volumetric / reflection dirty flag (`1` triggers rebuild).
    pub const VOLUMETRIC_DIRTY_GLOBAL: usize = 0x8554a74;
    /// `u32`: Volumetric / reflection map base resolution (`128` or `256`).
    pub const VOLUMETRIC_RES_GLOBAL: usize = 0x8551628;
    /// `u32`: Volumetric / reflection mip count (`7` or `8`).
    pub const VOLUMETRIC_MIPS_GLOBAL: usize = 0x855162c;
    /// `[f32; 4]`: Master squared world LOD distance table (`[LOD0, LOD1, LOD2, cat1]`).
    pub const WORLD_LOD_TABLE: usize = 0x7453e24;
    /// `u64`: Series X|S main 64 KiB physical streaming pool size (`qword_149C3E060`).
    pub const STREAM_POOL_GLOBAL: usize = 0x9c3e060;
    /// `[u64; 10]`: Series X static memory pool budget table (total `13,312 MiB`).
    pub const POOL_TABLE_SX: usize = 0x61862a0;
    /// `u64`: GPU constant ring #1 base pointer.
    pub const RING_BASE1: usize = 0x77ae318;
    /// `u64`: GPU constant ring #1 `(limit<<32)|offset` state.
    pub const RING_STATE1: usize = 0x77ae348;

    /// `u64`: Global `XboxBvhBuilder*` instance (`g_pXboxBvhBuilder`, written at `+0x2479455`).
    pub const BVH_BUILDER_PTR_GLOBAL: usize = 0x75df0a8;
    /// `u32`: Double-buffered ray-tracing state flip index (`+0xfe4ef1` / `+0x24901b2`).
    pub const RT_STATE_INDEX_GLOBAL: usize = 0x75a4824;

    /// `sub_144FD0680`: Per-batch world LOD threshold distance updater.
    pub const FN_WORLD_LOD_UPDATE: usize = 0x4fd0680;
    /// Verified 7-byte prologue of `sub_144FD0680`: `push rsi; push rdi; push rbx; sub rsp, 0x20`.
    pub const PROLOGUE_WORLD_LOD_UPDATE: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];

    /// `sub_142479690`: Physical streaming pool initializer (`sub rsp, 0x28; call rel32`).
    pub const FN_INIT_STREAMING_POOLS: usize = 0x2479690;
    pub const PROLOGUE_INIT_STREAMING_POOLS: &[u8] = &[0x48, 0x83, 0xec, 0x28, 0xe8, 0xa7, 0xba, 0xbf, 0xfd];

    /// `sub_141CE8BB0`: Central `GetShadowMapResolution` helper.
    pub const FN_GET_SHADOW_RES: usize = 0x1ce8bb0;
    pub const PROLOGUE_GET_SHADOW_RES: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20];

    /// `sub_141C9BEA0`: Volumetric / reflection map resolution setter.
    pub const FN_SET_VOLUMETRIC_RES: usize = 0x1c9bea0;
    pub const PROLOGUE_SET_VOLUMETRIC_RES: &[u8] = &[0x31, 0xc0, 0x85, 0xc9, 0xb9, 0x80, 0x00, 0x00, 0x00];

    /// `sub_140FE4E50` & `sub_142490110`: RAGE 9 batched ray-tracing BVH build wrappers
    /// (5th arg `u32 count` at `[entry_rsp+0x28]`; `count == 0` triggers built-in clean early return).
    pub const FN_BVH_BUILD_BATCHED_1: usize = 0xfe4e50;
    pub const FN_BVH_BUILD_BATCHED_2: usize = 0x2490110;
    /// Verified 12-byte prologue (`push rbp; push r15..r12; push rsi; push rdi; push rbx`).
    pub const PROLOGUE_BVH_BUILD_BATCHED: &[u8] = &[
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
    ];

    /// `sub_140EA6C60` & `sub_142490A20`: RAGE 9 batched ray-tracing BVH rehydrate wrappers
    /// (5th arg `u32 count` at `[entry_rsp+0x28]`; `count == 0` -> `je +0x240` clean void return).
    pub const FN_BVH_REHYDRATE_1: usize = 0xea6c60;
    pub const FN_BVH_REHYDRATE_2: usize = 0x2490a20;

    /// `sub_140BD96A0` & `sub_1424908F0`: RAGE 9 batched ray-tracing BVH copy wrappers
    /// (4th arg `u32 count` in `r9d`; `count == 0` -> `je +0xf4` clean void return).
    pub const FN_BVH_COPY_1: usize = 0xbd96a0;
    pub const FN_BVH_COPY_2: usize = 0x24908f0;

    /// Verified 12-byte prologue of `Rehydrate_1/2` and `CopyAS_1/2`
    /// (`push r15; push r14; push r13; push r12; push rsi; push rdi; push rbp; push rbx`).
    pub const PROLOGUE_BVH_REHYDRATE_COPY: &[u8] = &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
    ];

    /// `sub_140CBA630`: RAGE 9 BVH compute-skinning & hair-VB dispatcher, called
    /// exclusively by `bvh_skinning` (`0x56fdc00` at `+0x56fdc21`, registered at `+0x5b4773f`).
    /// Dispatches 12 BVH-only compute skinning / hair VB passes (`CSComputeSkinning*`,
    /// `CSGenerateHairVB`), all dropped on PC without a hardware BVH builder.
    pub const FN_BVH_SKINNING_PASSES: usize = 0xcba630;
    /// Verified 11-byte prologue (`push r15..r12; push rsi; push rdi; push rbx`).
    pub const PROLOGUE_BVH_SKINNING_PASSES: &[u8] = &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53,
    ];

    /// `sub_1416EF290`: RAGE 9 unconditional per-frame BVH update job body, called
    /// from `0x93cd10 -> 0x93cd30` (`+0x93cd9c`, enqueued unconditionally at `+0x137683`).
    /// Shares [`PROLOGUE_BVH_REHYDRATE_COPY`] (12-byte register-push prologue).
    pub const FN_BVH_JOB_UPDATE: usize = 0x16ef290;

    /// `sub_1415EB440`: RAGE 9 RT / Stochastic Reflections settings initializer
    /// (called from `+0x577ab98`), which overwrites `SR_NON_RT_FALLBACK_GLOBAL` at `+0x15eb674`.
    pub const FN_INIT_RT_SR_SETTINGS: usize = 0x15eb440;
    /// Verified 5-byte prologue (`push rsi; sub rsp, 70h`).
    pub const PROLOGUE_INIT_RT_SR_SETTINGS: &[u8] = &[0x56, 0x48, 0x83, 0xec, 0x70];

    /// `byte_146B4DF58` (`u8` in `.data`, static initial value `1`): RAGE 9 native
    /// non-RT Stochastic Reflections fallback switch (`0x4f942d0` getter).
    pub const SR_NON_RT_FALLBACK_GLOBAL: usize = 0x6b4df58;

    /// Verified RAGE 9 (`1.0.2.1`) master RT dispatch enable `u8` globals populated in
    /// `init_rt_sr_settings` (`0x15eb440`, `ENGINE_ACCESS_report.md` §5.2):
    pub const RT_MASTER_FLAG_A_GLOBAL: usize = 0x876e10c;
    pub const RT_MASTER_FLAG_B_GLOBAL: usize = 0x876e10d;
    pub const RT_MASTER_FLAG_C_GLOBAL: usize = 0x876e10e;
    pub const RT_PIPELINE_ACTIVE_GLOBAL: usize = 0x876e1c0;

    /// `sub_140120530`: Dynamic-resolution frame-time controller (`SETTINGS_FLAG_A943950`).
    pub const FN_DYNRES_UPDATE: usize = 0x120530;
    pub const PROLOGUE_DYNRES_UPDATE: &[u8] = &[0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];

    /// `dword_149C3D660` (`u32` in `.bss` tail of `.data`, initialized to `5` on first world frame):
    /// RAGE 9 `Subrender` worker thread count read by `dlDrawListMgr::DispatchAndDrainSubrender` (`+0x43c38a0`).
    pub const SUBRENDER_WORKER_COUNT_GLOBAL: usize = 0x9c3d660;
    /// Hard `.bss` ceiling for `SUBRENDER_WORKER_COUNT_GLOBAL` (`TRAP-03`):
    /// `0x9c3d670..0x9c3d7b0` holds at most `5` `0x40`-byte worker slots (`32` bytes before `byte_149C3D7D0`).
    /// Writing `> 5` would corrupt adjacent `.bss` globals!
    pub const SUBRENDER_MAX_WORKERS: u32 = 5;
    /// 10-byte RIP-relative 32-bit immediate store inside `+0x43c38a0` (`+0x43c38dc`, 4-byte immediate at `+0x43c38e2`)
    /// that lazily initializes [`SUBRENDER_WORKER_COUNT_GLOBAL`] to `5` on the first render frame.
    pub const SUBRENDER_WORKER_INIT_SITE: usize = 0x43c38dc;
    pub const SUBRENDER_WORKER_IMM_OFFSET: usize = 6;
    /// 8-byte stack immediate store inside `+0x43c38a0` (`+0x43c3977`, 4-byte immediate at `+0x43c397b`):
    /// `mov dword ptr [rsp+20h], 0x1F00` (`C7 44 24 20 00 1F 00 00`) passing Xbox Cluster 1 affinity
    /// mask (`LP 8..12`) to `sub_141AD0FD0`, which fails on `<= 12`-thread PCs (`0x0FFF`, bit 12 invalid)
    /// and over-constrains workers onto 2.5 cores on `>= 16`-thread PCs.
    /// Patched to `0xFFFFFFFF` (`SUBRENDER_AFFINITY_MASK_UNCONSTRAINED`) when `VICTORY_W2_SUBRENDER_WORKERS` is active.
    pub const SUBRENDER_AFFINITY_MASK_SITE: usize = 0x43c3977;
    pub const SUBRENDER_AFFINITY_MASK_IMM_OFFSET: usize = 4;
    pub const SUBRENDER_AFFINITY_MASK_STOCK: [u8; 8] =
        [0xc7, 0x44, 0x24, 0x20, 0x00, 0x1f, 0x00, 0x00];
    pub const SUBRENDER_AFFINITY_MASK_UNCONSTRAINED: [u8; 8] =
        [0xc7, 0x44, 0x24, 0x20, 0xff, 0xff, 0xff, 0xff];

    /// Bounds for `[LIM-09]` `VICTORY_CAP_FENCE_SPIN` (`1..=1000` `pause` polls before `WaitOnAddress`).
    pub const CAP_FENCE_SPIN_MIN: u32 = 1;
    pub const CAP_FENCE_SPIN_MAX: u32 = 1000;
    pub const CAP_FENCE_SPIN_DEFAULT_ON: u32 = 64;

    /// `sub_144FB0AD0` (`.pdata` `0x4fb0ad0..0x4fb0e84`): `WaitForQueueFence(fence, target, pred, spin_only)`.
    /// Shares [`PROLOGUE_BVH_REHYDRATE_COPY`] (12-byte register-push prologue).
    ///
    /// Verified `dumpbin /DISASM:BYTES` ground truth (`0x144FB0AD0..0x144FB0E84`):
    /// - `spin_only != 0` (`r9b != 0`, `+0x4fb0bd0..+0x4fb0c2f`): unbounded infinite loop over
    ///   `monitorx` (`+0x4fb0bd7`), `mwaitx` (`+0x4fb0c00`, patched to `pause; nop` on Intel), and
    ///   `call +0x4fb0e90` (`+0x4fb0c22: E8 69 02 00 00` = `Sleep(0)` / `SwitchToThread`).
    /// - `spin_only == 0` (`+0x4fb0cd4..+0x4fb0dac`): one `monitorx`/`mwaitx` (`+0x4fb0d21`/`+0x4fb0d52`),
    ///   then loops with `+0x4fb0d89 = B9 01 00 00 00` (`mov ecx, 1`) and `+0x4fb0d8e = E8 0D DF 97 FB`
    ///   (`call +0x92eca0` = `Sleep(1)`). There is no `0x000003E8` (`1000`) immediate in `.text`.
    pub const FN_WAIT_QUEUE_FENCE: usize = 0x4fb0ad0;

    /// `sub_14010A330`: Default 56-bit wrap-safe fence completion predicate function
    /// (checks bit 55 of `current.wrapping_sub(target) == 0`) passed at offset `+0x8` of the
    /// predicate descriptor by `grcQueueFence::WaitValue` (`+0x4fb0a90`).
    pub const FN_FENCE_DEFAULT_PRED: usize = 0x10a330;

    /// `sub_144F65820` (`.pdata` `0x4f65820..0x4f658bb`): `fiDeviceDirectStorage::PollStatusArrayAndRetire`
    /// (`vtable[+0x260]`), polled in a 1-`pause` spin loop by `0x4f657a0` and `0x65c0`.
    pub const FN_DSTORAGE_POLL_COMPLETE: usize = 0x4f65820;
    /// Verified 9-byte prologue (`push r14; push rsi; push rdi; push rbx; sub rsp, 0x28`).
    pub const PROLOGUE_DSTORAGE_POLL_COMPLETE: &[u8] = &[
        0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28,
    ];

    /// `sub_144DA86A0` (`.pdata` `0x4da86a0..0x4da86c4`): `pgStreamer::SpinWaitFenceGte(u64 target)`,
    /// tight 1-`pause` spin loop calling `0x4da86d0 -> 0x65c0`.
    pub const FN_PGSTREAMER_SPIN_WAIT: usize = 0x4da86a0;
    /// Verified 8-byte prologue (`push rsi; sub rsp, 0x20; mov rsi, rcx`).
    pub const PROLOGUE_PGSTREAMER_SPIN_WAIT: &[u8] = &[
        0x56, 0x48, 0x83, 0xec, 0x20, 0x48, 0x89, 0xce,
    ];
    /// `sub_1400065C0` (`.pdata` `0x65c0..0x6600`): `pgStreamer::PumpAndReadCompletedSeq() -> u64`,
    /// jumped to by `0x4da86d0` inside `0x4da86a0`.
    pub const FN_PGSTREAMER_PUMP_SEQ: usize = 0x65c0;

    /// `sub_144D9F670` (`.pdata` `0x4d9f670..0x4d9f693`): `audMixer::ClearSingleSubmixBuffer(pool, idx)`,
    /// checks `idx <= 0xFFFE` and tail-jumps to `0x4d9f6c0` (`32x vmovntps + sfence` 1024B zeroing).
    pub const FN_AUD_CLEAR_SUBMIX_BUF: usize = 0x4d9f670;
    /// Verified 10-byte prologue (`sub rsp, 0x28; cmp edx, 0xfffe`).
    pub const PROLOGUE_AUD_CLEAR_SUBMIX_BUF: &[u8] = &[
        0x48, 0x83, 0xec, 0x28, 0x81, 0xfa, 0xfe, 0xff, 0x00, 0x00,
    ];

    /// Verified "drawn this frame" flag write sites (`or byte [r9+9eh], 1` and
    /// `or byte [r9+31h], 80h`) patched by `VICTORY_WRITE_SITES=auto` to check
    /// before dirtying GPU-read write-watched pages.
    pub const WRITE_SITES: &[u32] = &[0x4e9_d2ae, 0x4e9_d821];

    /// Verified RAGE 9 constant-buffer pool alignment sites (Level 1 CBV 256B align).
    pub const CBV_ALIGN_POOL_SITES: &[usize] = &[
        0x3_78dd,
        0x248_d6ed,
        0x4d9_f530,
        0x4_c11d,
        0x248_d79d,
        0x4ee_ccd0,
    ];

    // -----------------------------------------------------------------------
    // W6: Engine-Driven CPU -> GPU Writer Hooks (`game_scarlett_master.exe` `1.0.2.1`)
    // Every hook RVA below was verified as an exact `.pdata` `BeginAddress` via `dumpbin`.
    // -----------------------------------------------------------------------

    /// `sub_140031E30` (`.pdata` `0x31e30..0x320dc`): Central global constant ring allocator
    /// called exclusively by `0x4e333d0` (176 xrefs) and `0x4e319c0` (26 xrefs).
    /// `ecx = byte_size`, returns `rax = dst_ptr`. Shares [`PROLOGUE_BVH_REHYDRATE_COPY`] (12 B).
    pub const FN_W6_RING_ALLOC_CORE: usize = 0x31e30;

    /// `sub_144D9F450` (`.pdata` `0x4d9f450..0x4d9f4e3`): Graphics inline/arena suballocator
    /// (`0x4d9f400`, `0x4d9f3e0`, `0x4d9f510`). `edx = byte_size`, returns `rax = dst_ptr`.
    pub const FN_W6_GFX_ARENA_SUBALLOC: usize = 0x4d9f450;
    /// Verified 11-byte prologue (`push r15; push r14; push rsi; push rdi; push rbx; sub rsp, 30h`).
    pub const PROLOGUE_W6_GFX_ARENA_SUBALLOC: &[u8] = &[
        0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x30,
    ];

    /// `sub_144E32460` (`.pdata` `0x4e32460..0x4e324ff`): Compute inline/arena suballocator
    /// (`0x4e32440`, `0x4e32420`). `edx = byte_size`, returns `rax = dst_ptr`.
    /// Shares [`PROLOGUE_BVH_SKINNING_PASSES`] (11 B).
    pub const FN_W6_CS_ARENA_SUBALLOC: usize = 0x4e32460;

    /// `sub_14517A290` (`.pdata` `0x517a290..0x517a440`, 81 xrefs): Dynamic VB/IB linear reserve.
    /// `edx = count`, `r8d = stride`, returns `rax = dst_ptr`. Shares [`PROLOGUE_BVH_REHYDRATE_COPY`] (12 B).
    pub const FN_W6_DYN_VBIB_RESERVE: usize = 0x517a290;

    /// `sub_144D9EFD0` (`.pdata` `0x4d9efd0..0x4d9f1f0`) & `sub_144EEC8E0` (`0x4eec8e0..0x4eecb15`):
    /// Graphics and Compute shader resource descriptor-table scatter copy.
    /// `r8 = dst_table`, `rdx = template`. Both share [`PROLOGUE_BVH_REHYDRATE_COPY`] (12 B).
    pub const FN_W6_GFX_DESC_TABLE_COPY: usize = 0x4d9efd0;
    pub const FN_W6_CS_DESC_TABLE_COPY: usize = 0x4eec8e0;

    /// `sub_1400F9F00` (`.pdata` `0xf9f00..0xfa0b0`, 5 xrefs): Material constant pool allocator.
    /// `rcx = out_ptr_slot: *mut usize`, `rdx = req_bytes: isize`.
    pub const FN_W6_MAT_CONST_ALLOC: usize = 0xf9f00;
    /// Verified 10-byte prologue (`push r15; push r14; push r12; push rsi; push rdi; push rbp; push rbx`).
    pub const PROLOGUE_W6_MAT_CONST_ALLOC: &[u8] = &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
    ];

    /// `sub_144F3F960` (`.pdata` `0x4f3f960..0x4f3fac5`, 25 xrefs): Lock-free pool suballocator.
    /// `ecx = pool_idx`, returns `rax = dst_ptr`. Descriptor table at [`POOL_SUBALLOC_DESC_TABLE`].
    pub const FN_W6_POOL_SUBALLOC: usize = 0x4f3f960;
    /// Verified 9-byte prologue (`push r15; push r14; push r12; push rsi; push rdi; push rbx`).
    pub const PROLOGUE_W6_POOL_SUBALLOC: &[u8] = &[
        0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53,
    ];
    /// Descriptor pointer array (`[base + 0x8f23600 + pool_idx * 8 + 8]` -> `+0x20` = `u32` stride).
    pub const POOL_SUBALLOC_DESC_TABLE: usize = 0x8f23600;

    /// `sub_142678250` (`.pdata` `0x2678250..0x26782a9`): Frame-end ring & global `0x77ae390` cache flush.
    /// Calls `0x4e4b670` (leaf without `.pdata`) on rings `0x77ae318/320/328` and `0x77ae390`.
    pub const FN_W6_FLUSH_RINGS_390: usize = 0x2678250;
    /// Verified 10-byte prologue (`sub rsp, 28h; mov edx, dword ptr [0x1477ae348]`, RIP disp at offset 6).
    pub const PROLOGUE_W6_FLUSH_RINGS_390: &[u8] = &[
        0x48, 0x83, 0xec, 0x28, 0x8b, 0x15, 0xee, 0x60, 0x13, 0x05,
    ];
    pub const W6_RING_FLUSH_PTRS: [usize; 3] = [0x77ae318, 0x77ae320, 0x77ae328];
    pub const W6_RING_FLUSH_SIZES: [usize; 3] = [0x77ae348, 0x77ae350, 0x77ae358];
    pub const W6_GLOBAL_390_PTR: usize = 0x77ae390;
    pub const W6_GLOBAL_390_SIZE: usize = 0x77ae398;

    /// `sub_14038FD30` (`.pdata` `0x38fd30..0x38fd92`) & `sub_1435B7830` (`0x35b7830..0x35b7892`):
    /// Submit argument flush helpers (`rdx = ctx`; flushes `[ctx+0x68]` of `u32@[ctx+0x14] << 2` bytes
    /// when `qword@[ctx+0x50] != 0`).
    pub const FN_W6_FLUSH_SUBMIT_ARGS_A: usize = 0x38fd30;
    pub const FN_W6_FLUSH_SUBMIT_ARGS_B: usize = 0x35b7830;
    /// Verified 6-byte prologue (`push rsi; push rdi; sub rsp, 38h`).
    pub const PROLOGUE_W6_FLUSH_SUBMIT_ARGS: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xec, 0x38];

    /// `sub_1451FC140` (`.pdata` `0x51fc140..0x51fc53c`): Draw-list instanced buffer body (`r8 = ctx`, `r9 = out`).
    /// Updates `[ctx+0x88]` (`count * 16`) and `[out+0x78] + start_idx * 4` (`count * 4`).
    /// Shares [`PROLOGUE_BVH_REHYDRATE_COPY`] (12 B).
    pub const FN_W6_FLUSH_DRAW_LIST_BODY: usize = 0x51fc140;

    /// `sub_141F95FF0` (`.pdata` `0x1f95ff0..0x1f9608d`): 48-byte-stride instance slab allocator.
    /// `ecx = count`, returns `rax = dst_ptr`. Shares [`PROLOGUE_WORLD_LOD_UPDATE`] (7 B).
    pub const FN_W6_INST_POOL48_ALLOC: usize = 0x1f95ff0;

    /// `sub_141F96090` (`.pdata` `0x1f96090..0x1f960e0`): 48-byte-stride global bump allocator (`0x77ae370`).
    /// `ecx = count`, returns `rax = dst_ptr`.
    pub const FN_W6_BUMP_POOL48_ALLOC: usize = 0x1f96090;
    /// Verified 6-byte prologue (`push rsi; push rdi; sub rsp, 28h`).
    pub const PROLOGUE_W6_BUMP_POOL48_ALLOC: &[u8] = &[0x56, 0x57, 0x48, 0x83, 0xec, 0x28];

    /// `sub_144E4B670` (30 B standalone leaf inside `.pdata` gap `0x4e4b625..0x4e4b690`, 33 xrefs):
    /// `CacheFlushRange(rcx = ptr, rdx = bytes)` (`clwb` cacheline loop before GPU DMA/read).
    pub const FN_W6_CACHE_FLUSH_RANGE: usize = 0x4e4b670;
    pub const FN_W6_CACHE_FLUSH_RANGE_END: usize = 0x4e4b68e;
    /// Verified 9-byte prologue (`lea rax, [rdx+rcx-1]; and rcx, -40h`).
    pub const PROLOGUE_W6_CACHE_FLUSH_RANGE: &[u8] = &[
        0x48, 0x8d, 0x44, 0x0a, 0xff, 0x48, 0x83, 0xe1, 0xc0,
    ];

    /// `sub_144E9D290` (`.pdata` `0x4e9d290..0x4e9d649`): encloses `WRITE_SITES[0]` (`+0x4e9d2ae`
    /// `or byte [r9+9eh], 1` drawn flag). Shares [`PROLOGUE_BVH_BUILD_BATCHED`] (12 B).
    pub const FN_W6_WRITE_SITE_1_FN: usize = 0x4e9d290;

    /// `sub_144E9D800` (184 B standalone leaf inside `.pdata` gap `0x4e9d7fa..0x4e9d8c0`):
    /// encloses `WRITE_SITES[1]` (`+0x4e9d821` `or byte [r9+31h], 80h` across lists `[rcx+50h..68h]`).
    pub const FN_W6_WRITE_SITE_2_FN: usize = 0x4e9d800;
    pub const FN_W6_WRITE_SITE_2_FN_END: usize = 0x4e9d8b8;
    /// Verified 7-byte prologue (`mov rdx, [rcx+50h]; test rdx, rdx`).
    pub const PROLOGUE_W6_WRITE_SITE_2_FN: &[u8] = &[0x48, 0x8b, 0x51, 0x50, 0x48, 0x85, 0xd2];

    /// Verified `.data` RVAs for 48B bump pool (`0x77ae370..0x77ae37c`) and material constant
    /// pool (`0x760e158..0x760e17c`) read by `fed_heap_hooks` cursor harvester.
    pub const W6_BUMP_POOL48_BASE: usize = 0x077a_e370;
    pub const W6_BUMP_POOL48_CAP: usize = 0x077a_e378;
    pub const W6_BUMP_POOL48_OFF: usize = 0x077a_e37c;
    pub const W6_MAT_CONST_BASE: usize = 0x0760_e158;
    pub const W6_MAT_CONST_CURSOR: usize = 0x0760_e168;
    pub const W6_MAT_CONST_LIMIT: usize = 0x0760_e17c;

    /// Verified W6 RAGE 9 (`1.0.2.1`) B4 shadow globals (`ENGINE_ACCESS_report.md`).
    pub const SHADOW_INV_RES_VEC4_GLOBAL: usize = 0x84ddbc0;
    pub const SHADOW_SOFT_FILTER_MODE_GLOBAL: usize = 0x84ddd54;
    pub const SHADOW_CONFIG_DIRTY_GLOBAL: usize = 0x84ddd8f;

    /// Verified RAGE 9 (`1.0.2.1`) texture & physical streaming pool globals (`OCCLUSION_PREFETCH_plan.md` §2.1).
    pub const TEX_STREAM_DIST_GLOBAL: usize = 0x6842f74;
    pub const TEX_STREAM_MIP_SCALE_GLOBAL: usize = 0x6842f78;
    pub const STREAM_POOL_USED_GLOBAL: usize = 0x98d26d8;
    pub const STREAM_POOL_OOM_LATCH_GLOBAL: usize = 0x98d26d0;

    // -----------------------------------------------------------------------
    // Verified RAGE 9 (`game_scarlett_master.exe` `1.0.2.1`, BLAKE3 `b99f876b74d4a77f`,
    // preferred base `0x140000000`) `CVehicle` pool & ECS AI LOD layout.
    //
    // Disassembly provenance (`dumpbin /DISASM:NOBYTES`):
    // - Crash dumper `sub_14222B700` (called at `0x1422288A8` under `========= VEHICLES =========`)
    //   decodes format string at `+0x618e57b` (`len = 0xB7`, XOR `(i + 0x19)`):
    //   `Cars: %d/%d (real: %d(%d traffic), dummy: %d, superdummy: %d) - clones: %d`.
    // - Snapshot updater `0x14088AE7E..0x14088B03B` reads `[ENTITY_POOLS[2]+0x0C/+0x10]`
    //   (`0x14ABBE7D0`) and calls `sub_145404380` (`0x14088B036`).
    // - `sub_145404380` (`0x145404380..0x145404519`) walks `CVehicle::ms_pPool` (`0x14ABBE8C8`),
    //   checks occupancy via `andn ecx, flags[i], [pool+0x30]` (`(!flag & occ_mask) == 0`),
    //   reads `veh_handle = *(u32*)(veh + 0x9C)`, resolves `CVehicleAiLodComponent` via
    //   `sub_144DA0DF0` (ECS comp `6`, `+0x28` flags: bit 1 = Dummy, bit 2 = SuperDummy, else Real),
    //   and checks real-vehicle traffic via `sub_144EE7290` (ECS comp `0x11`).
    // - Pool init `0x1424DE305..0x1424DE331` allocates `0x38`-byte `fwBasePool` and calls
    //   `fwBasePool::Init` (`0x1416CBE00`) with `elem_size = 0x100`, setting `occ_mask = 0x1FFFF`
    //   at `0x1416CBEF4`; `0x141D32DE9..0x141D32DFC` mirrors `0x14ABBE8C8` into `0x14ABBE7D0`.
    // - 10-bit pool slot ABA generation mask `0x07FE_0000` verified at `0x144EB382B`.
    // -----------------------------------------------------------------------
    /// `u64`: Global `fwBasePool*` for `CVehicle` (`CVehicle::ms_pPool`, `0x14ABBE8C8`).
    pub const VEHICLE_POOL_PTR_GLOBAL: usize = 0x0abb_e8c8;
    /// `u64`: Fallback `ENTITY_POOLS[2]` (`ENTITY_TYPE_VEHICLE = 2`, `0x14ABBE7D0`).
    pub const ENTITY_POOL_VEHICLE_GLOBAL: usize = 0x0abb_e7d0;
    /// `u32`: `CVehicle` ECS component-map stride per entity index (`0x14ABBDFE4`).
    pub const VEH_COMP_STRIDE_GLOBAL: usize = 0x0abb_dfe4;
    /// `u64`: `*const u16` `CVehicle` ECS entity->component slot map (`0x14ABBDFF0`).
    pub const VEH_COMP_MAP_GLOBAL: usize = 0x0abb_dff0;
    /// `u64`: `*const u8` `CVehicle` ECS component pool table (`+id*16 = base`, `+id*16+8 = stride`, `0x14ABBE000`).
    pub const VEH_COMP_POOLS_GLOBAL: usize = 0x0abb_e000;

    /// Verified `fwBasePool` header size (`0x38` bytes at `0x1424DE305`) and field offsets.
    pub const FW_POOL_HEADER_SIZE: usize = 0x38;
    pub const FW_POOL_STORAGE_OFF: usize = 0x00;
    pub const FW_POOL_ELEM_SIZE_OFF: usize = 0x08;
    pub const FW_POOL_CAPACITY_OFF: usize = 0x0c;
    pub const FW_POOL_USED_COUNT_OFF: usize = 0x10;
    pub const FW_POOL_FLAGS_OFF: usize = 0x28;
    pub const FW_POOL_OCC_MASK_OFF: usize = 0x30;
    /// 10-bit ABA generation counter inside `fwBasePool::m_aFlags[i]` (`0x144EB382B`).
    pub const FW_POOL_FLAG_GEN_MASK: u32 = 0x07fe_0000;

    /// `CVehicle` ECS entity handle (`u32`) offset (`0x145404477`) and bitfields (`0x144DA0DF0`).
    pub const VEHICLE_HANDLE_OFF: usize = 0x9c;
    /// `CVehicle` population/flags `u32` at `+0xE8` (`0x145404446`: `mov ecx, dword ptr [rsi+0E8h]`).
    pub const VEHICLE_POP_FLAGS_OFF: usize = 0xe8;
    pub const VEHICLE_HANDLE_TYPE_MASK: u32 = 0x003e_0000;
    pub const VEHICLE_HANDLE_TYPE_VEH: u32 = 0x0004_0000;
    pub const VEHICLE_HANDLE_INDEX_MASK: u32 = 0x0001_ffff;

    /// `CVehicle` ECS component IDs and `CVehicleAiLodComponent` LOD flag bits (`0x14540448B..0x145404504`).
    pub const VEH_COMP_ID_AI_LOD: usize = 6;
    pub const VEH_COMP_ID_TRAFFIC: usize = 0x11;
    pub const VEH_AI_LOD_FLAGS_OFF: usize = 0x28;
    pub const VEH_AI_LOD_FLAG_DUMMY: u32 = 0x02;
    pub const VEH_AI_LOD_FLAG_SUPERDUMMY: u32 = 0x04;

    /// Verified `GetEntityTransformComponent` (`sub_144D9FA60`) and `GetEntityWorldPos`
    /// (`sub_145404590`) layout for `game_scarlett_master.exe` `1.0.2.1` (BLAKE3 `b99f876b74d4a77f`):
    /// - `0x144D9FA65`: `lea rdx, [0x14ABBF3B0]` + `imul r8, entity_type, 0x238` (`CVehicle` = type `2` -> `0x0ABB_F820`).
    /// - `0x144D9FA78`: `comp_stride = *(u32*)(entry + 0x14)`.
    /// - `0x144D9FA84..0x144D9FA96`: if `*(u8*)(base + 0x0997_4AB0) != 0` then `id_base = entry`
    ///   else `id_base = entry + 0x1FFFF`; `transform_comp_id = *(u8*)(id_base + 0x38)` (`0xFF` = none).
    /// - `0x144D9FAAA..0x144D9FACF`: `comp_map = *(u64*)(entry + 0x20)`, `comp_pools = *(u64*)(entry + 0x30)`.
    /// - `0x1454045A2..0x1454045BE`: standard vtable `[xform]+0x58 == 0x140B5BB30`; when
    ///   `(*(u8*)(xform + 0x216) & 8) == 0`, world position `[f32; 3]` is at `xform + 0x10`.
    pub const ENTITY_TRANSFORM_TABLE_GLOBAL: usize = 0x0abb_f3b0;
    pub const ENTITY_TRANSFORM_TABLE_STRIDE: usize = 0x238;
    pub const ENTITY_TRANSFORM_VEH_ENTRY_GLOBAL: usize =
        ENTITY_TRANSFORM_TABLE_GLOBAL + 2 * ENTITY_TRANSFORM_TABLE_STRIDE;
    pub const ENTITY_TRANSFORM_ID_MODE_GLOBAL: usize = 0x0997_4ab0;
    pub const ENTITY_TRANSFORM_ID_ALT_DELTA: usize = 0x1ffff;
    pub const ENTITY_TRANSFORM_COMP_STRIDE_OFF: usize = 0x14;
    pub const ENTITY_TRANSFORM_COMP_MAP_OFF: usize = 0x20;
    pub const ENTITY_TRANSFORM_COMP_POOLS_OFF: usize = 0x30;
    pub const ENTITY_TRANSFORM_COMP_ID_OFF: usize = 0x38;
    pub const ENTITY_TRANSFORM_VTABLE_GETPOS_OFF: usize = 0x58;
    pub const ENTITY_TRANSFORM_STD_GETPOS_RVA: usize = 0x00b5_bb30;
    pub const ENTITY_TRANSFORM_POS_OFF: usize = 0x10;
    pub const ENTITY_TRANSFORM_INVALID_FLAGS_OFF: usize = 0x216;
    pub const ENTITY_TRANSFORM_INVALID_BIT: u8 = 0x08;
}

/// Active RAGE 9 image bounds recorded when [`install`] attaches to the loaded PE.
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_SIZE: AtomicUsize = AtomicUsize::new(0);
static RAGE_ACTIVE: AtomicBool = AtomicBool::new(false);
static CURRENT_FRAME: AtomicU64 = AtomicU64::new(0);
static DIAG_SINK: OnceLock<fn(&'static str, String)> = OnceLock::new();

#[derive(Clone, Copy)]
struct StreamPrefetchBridge {
    enabled: fn() -> bool,
    camera_speed_mps: fn() -> f32,
    headroom_tier: fn() -> u8,
    publish_pool: fn(u64, u64, u8),
}

static STREAM_PREFETCH_BRIDGE: OnceLock<StreamPrefetchBridge> = OnceLock::new();

/// Registers the `victory-gpu` bridge callbacks for `VICTORY_STREAM_PREFETCH=1`
/// (camera velocity, VRAM/RAM headroom tier, and RAGE streaming pool counter publish).
pub fn use_stream_prefetch_bridge(
    enabled: fn() -> bool,
    camera_speed_mps: fn() -> f32,
    headroom_tier: fn() -> u8,
    publish_pool: fn(u64, u64, u8),
) {
    let _ = STREAM_PREFETCH_BRIDGE.set(StreamPrefetchBridge {
        enabled,
        camera_speed_mps,
        headroom_tier,
        publish_pool,
    });
}

/// Pure `g_TexStreamDist` (`+0x6842f74`) lookahead bias for `VICTORY_STREAM_PREFETCH=1`:
/// - `headroom_tier == 2` (Green) and `speed_mps >= 8.0`: smoothly scales from `stock_dist`
///   up to `max(stock_dist, 55.0)` m as speed increases from `8..38 m/s`.
/// - `headroom_tier <= 1` (Yellow/Red) or `speed_mps < 8.0`: restores exact `stock_dist`.
pub fn compute_tex_stream_dist_bias(speed_mps: f32, headroom_tier: u8, stock_dist: f32) -> f32 {
    if headroom_tier < 2 || !speed_mps.is_finite() || speed_mps < 8.0 {
        return stock_dist;
    }
    let t = ((speed_mps - 8.0) / 30.0).clamp(0.0, 1.0);
    let target_max = stock_dist.max(55.0);
    stock_dist + (target_max - stock_dist) * t
}

/// Pure helper computing expected `g_ShadowInvResVec4` (`1024.0 / primary_res`) for B4 validation.
pub fn compute_b4_expected_inv_scale(primary_res: u32) -> f32 {
    if primary_res == 0 {
        1.0
    } else {
        1024.0 / (primary_res as f32)
    }
}

/// Pure helper adjusting a shadow-resolution override for `half_flag` (`r8 != 0` secondary atlas).
pub const fn shadow_override_for_call(ov: u32, half_flag: bool) -> u32 {
    if half_flag {
        let half = ov >> 1;
        if half < 256 { 256 } else { half }
    } else {
        ov
    }
}

/// Registers an optional sink (wired to `victory_gpu::write_diag_line`) so asynchronous
/// reports such as `ENGINE_SAMPLE` are written directly to `victory-diag.log`.
pub fn use_diag_sink(f: fn(&'static str, String)) {
    let _ = DIAG_SINK.set(f);
}

fn emit_diag_line(tag: &'static str, detail: String) {
    if let Some(&sink) = DIAG_SINK.get() {
        sink(tag, detail);
    }
}

/// Structured event payload emitted to Tracer `T3` (`VICTORY_TRACE=1`) whenever the
/// RAGE 9 world simulation, `pgStreamer`, or DirectStorage polling freezes `>= 200 ms`.
#[derive(Debug, Clone, Copy)]
pub struct StreamFreezeEvent {
    pub kind: &'static str,
    pub wait_ms: f64,
    pub tid: u32,
    pub fn_rva: u32,
    pub caller_rva: u32,
    pub present_frames: u64,
}

static STREAM_FREEZE_HOOK: OnceLock<fn(StreamFreezeEvent)> = OnceLock::new();
static LAST_WORLD_LOD_TICK_MS: AtomicU64 = AtomicU64::new(0);
static MAIN_WORLD_TID: AtomicU32 = AtomicU32::new(0);
static PRESENT_FRAMES_DURING_GAP: AtomicU64 = AtomicU64::new(0);
static LAST_FROZEN_NOW_BUCKET: AtomicU64 = AtomicU64::new(0);

/// Registers the `VICTORY_TRACE=1` `T3` streaming-freeze callback (wired from `victory-hle`).
pub fn register_stream_freeze_hook(f: fn(StreamFreezeEvent)) {
    let _ = STREAM_FREEZE_HOOK.set(f);
}

/// Returns `true` iff `VICTORY_TRACE=1` is active for this session.
#[inline]
pub fn trace_stream_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TRACE").is_some_and(|v| v == "1"))
}

#[inline]
fn trace_mono_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    (START.get_or_init(Instant::now).elapsed().as_millis() as u64).saturating_add(1)
}

fn emit_stream_freeze(ev: StreamFreezeEvent) {
    if let Some(&sink) = STREAM_FREEZE_HOOK.get() {
        // SAFETY: preserving current thread's Win32 LastError across tracer logging.
        let saved_err = unsafe { GetLastError() };
        sink(ev);
        // SAFETY: restoring saved Win32 LastError.
        unsafe { SetLastError(saved_err) };
    }
}

/// Thread ID of the RAGE 9 main world-simulation thread observed in `world_lod_tick` (`0x4fd0680`),
/// or `0` before the first world simulation tick.
#[inline]
pub fn main_world_tid() -> u32 {
    MAIN_WORLD_TID.load(Ordering::Relaxed)
}

fn resolve_va_to_rvas(va: u64) -> (u32, u32) {
    let base = IMAGE_BASE.load(Ordering::Relaxed) as u64;
    let size = IMAGE_SIZE.load(Ordering::Relaxed) as u64;
    if base == 0 || size == 0 || va < base || va >= base.saturating_add(size) {
        return (0, 0);
    }
    let call_rva = (va - base) as u32;
    let fn_rva = PDATA_TABLE
        .try_lock()
        .ok()
        .and_then(|t| lookup_pdata_function(&t, call_rva))
        .map_or(0, |e| e.begin_rva);
    (fn_rva, call_rva)
}

/// Walks up to 12 stack frames from the caller via `RtlCaptureStackBackTrace(1, 12, ...)`
/// and returns `(fn_begin_rva, call_return_rva)` for the innermost return address inside
/// the RAGE 9 title image (`IMAGE_BASE..IMAGE_BASE+IMAGE_SIZE`).
pub fn resolve_stack_title_rva() -> (u32, u32) {
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    let size = IMAGE_SIZE.load(Ordering::Relaxed);
    if base == 0 || size == 0 {
        return (0, 0);
    }
    let mut frames = [std::ptr::null_mut::<c_void>(); 12];
    // SAFETY: `frames` has 12 valid writable pointer slots.
    let captured = unsafe { RtlCaptureStackBackTrace(1, 12, frames.as_mut_ptr(), std::ptr::null_mut()) };
    let end = base.saturating_add(size);
    for &frame_ptr in &frames[..usize::from(captured).min(frames.len())] {
        let va = frame_ptr as usize;
        if va >= base && va < end {
            let call_rva = (va - base) as u32;
            let fn_rva = PDATA_TABLE
                .try_lock()
                .ok()
                .and_then(|t| lookup_pdata_function(&t, call_rva))
                .map_or(0, |e| e.begin_rva);
            return (fn_rva, call_rva);
        }
    }
    (0, 0)
}

/// Returns `true` once `victory-rage-hook` has attached to a verified RAGE 9 image.
#[inline]
pub fn is_rage_active() -> bool {
    RAGE_ACTIVE.load(Ordering::Acquire)
}

/// Returns `(image_base, image_size)` when [`is_rage_active`] is `true`.
#[inline]
pub fn image_bounds() -> Option<(usize, usize)> {
    if !is_rage_active() {
        return None;
    }
    Some((IMAGE_BASE.load(Ordering::Relaxed), IMAGE_SIZE.load(Ordering::Relaxed)))
}

/// Safely reads a `Copy` global at `rva` inside the attached RAGE 9 image.
///
/// # Safety
/// The caller must ensure `T` matches the actual layout at `rva` and that
/// plain numeric bit patterns are valid for `T`.
pub unsafe fn read_global<T: Copy>(rva: usize) -> Option<T> {
    let (base, size) = image_bounds()?;
    let end = rva.checked_add(size_of::<T>())?;
    if end > size {
        return None;
    }
    let bytes = read_safe_bytes(base + rva, size_of::<T>())?;
    // SAFETY: `bytes` has exact length `size_of::<T>()`.
    Some(unsafe { std::ptr::read_unaligned(bytes.as_ptr().cast::<T>()) })
}

// ---------------------------------------------------------------------------
// PE Section Table & `.pdata` Exception Directory Parsers (R1, R3, R4, R7)
// ---------------------------------------------------------------------------

pub const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
pub const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
pub const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

/// Parsed PE32+ section entry used to enforce `.text` hook bounds and `.data`/`.bss` write bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeSection {
    pub name: String,
    pub start_rva: usize,
    pub end_rva: usize,
    pub characteristics: u32,
}

impl PeSection {
    /// Returns `true` strictly for writable, non-executable `.data` / `.bss` sections.
    pub fn is_writable_data(&self) -> bool {
        (self.name == ".data" || self.name == ".bss")
            && (self.characteristics & IMAGE_SCN_MEM_WRITE) != 0
            && (self.characteristics & IMAGE_SCN_MEM_EXECUTE) == 0
    }

    /// Returns `true` strictly for executable, non-writable `.text` code sections.
    pub fn is_executable_text(&self) -> bool {
        self.name == ".text"
            && (self.characteristics & IMAGE_SCN_MEM_EXECUTE) != 0
            && (self.characteristics & IMAGE_SCN_MEM_WRITE) == 0
    }
}

/// Parses all non-empty PE32+ section headers in `header_bytes`.
pub fn parse_pe_sections(header_bytes: &[u8], image_size: usize) -> Result<Vec<PeSection>> {
    if header_bytes.len() < 0x40 || &header_bytes[0..2] != b"MZ" {
        bail!("missing MZ header");
    }
    let pe_off = u32::from_le_bytes(header_bytes[0x3c..0x40].try_into().unwrap()) as usize;
    if pe_off.saturating_add(24) > header_bytes.len() || &header_bytes[pe_off..pe_off + 4] != b"PE\0\0" {
        bail!("missing PE signature");
    }
    let num_sections = u16::from_le_bytes(header_bytes[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
    let opt_size = u16::from_le_bytes(header_bytes[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
    let sec_table = pe_off
        .checked_add(24)
        .and_then(|o| o.checked_add(opt_size))
        .ok_or_else(|| anyhow::anyhow!("PE section table overflow"))?;
    let table_end = sec_table
        .checked_add(num_sections.saturating_mul(40))
        .ok_or_else(|| anyhow::anyhow!("PE section table size overflow"))?;
    if table_end > header_bytes.len() {
        bail!("PE section table truncated ({table_end} > {})", header_bytes.len());
    }
    let mut out = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let s = sec_table + i * 40;
        let raw_name = &header_bytes[s..s + 8];
        let trim_end = raw_name.iter().position(|&b| b == 0).unwrap_or(8);
        let name = String::from_utf8_lossy(&raw_name[..trim_end]).into_owned();
        let vsize = u32::from_le_bytes(header_bytes[s + 8..s + 12].try_into().unwrap()) as usize;
        let va = u32::from_le_bytes(header_bytes[s + 12..s + 16].try_into().unwrap()) as usize;
        let chars = u32::from_le_bytes(header_bytes[s + 36..s + 40].try_into().unwrap());
        if vsize > 0 {
            let end = va.saturating_add(vsize).min(image_size);
            if va < end {
                out.push(PeSection {
                    name,
                    start_rva: va,
                    end_rva: end,
                    characteristics: chars,
                });
            }
        }
    }
    Ok(out)
}

/// Parses PE32+ section headers in `header_bytes` and returns `(start_rva, end_rva)`
/// exclusively for `.data` / `.bss` sections that are writable and NOT executable.
pub fn parse_writable_data_sections(header_bytes: &[u8], image_size: usize) -> Result<Vec<(usize, usize)>> {
    Ok(parse_pe_sections(header_bytes, image_size)?
        .into_iter()
        .filter(PeSection::is_writable_data)
        .map(|s| (s.start_rva, s.end_rva))
        .collect())
}

/// Parses PE32+ section headers in `header_bytes` and returns `(start_rva, end_rva)`
/// exclusively for non-writable executable `.text` sections.
pub fn parse_executable_text_sections(header_bytes: &[u8], image_size: usize) -> Result<Vec<(usize, usize)>> {
    Ok(parse_pe_sections(header_bytes, image_size)?
        .into_iter()
        .filter(PeSection::is_executable_text)
        .map(|s| (s.start_rva, s.end_rva))
        .collect())
}

/// One 12-byte x64 `.pdata` (`IMAGE_RUNTIME_FUNCTION_ENTRY`) record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeFunctionEntry {
    pub begin_rva: u32,
    pub end_rva: u32,
    pub unwind_rva: u32,
}

/// Extracts `(rva, size)` of the PE32+ Exception Directory (`IMAGE_DIRECTORY_ENTRY_EXCEPTION`).
pub fn parse_exception_directory_rva(header_bytes: &[u8]) -> Result<Option<(usize, usize)>> {
    if header_bytes.len() < 0x40 || &header_bytes[0..2] != b"MZ" {
        bail!("missing MZ header");
    }
    let Some(dir_off) = victory_pe::layout::data_directory_offset(
        header_bytes,
        victory_pe::layout::dir::EXCEPTION,
    ) else {
        return Ok(None);
    };
    let Some(rva) = victory_pe::layout::read_u32(header_bytes, dir_off) else {
        bail!("truncated exception data directory");
    };
    let Some(size) = victory_pe::layout::read_u32(header_bytes, dir_off + 4) else {
        bail!("truncated exception data directory size");
    };
    if rva == 0 || size < 12 {
        return Ok(None);
    }
    Ok(Some((rva as usize, size as usize)))
}

/// Parses raw `.pdata` bytes (`[BeginAddress, EndAddress, UnwindInfoAddress]`, 12 bytes each)
/// into a sorted, deduplicated table of valid [`RuntimeFunctionEntry`] records within `image_size`.
pub fn parse_pdata_bytes(pdata_bytes: &[u8], image_size: usize) -> Vec<RuntimeFunctionEntry> {
    let mut entries = Vec::with_capacity(pdata_bytes.len() / 12);
    for chunk in pdata_bytes.chunks_exact(12) {
        let begin_rva = u32::from_le_bytes(chunk[0..4].try_into().unwrap());
        let end_rva = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        let unwind_rva = u32::from_le_bytes(chunk[8..12].try_into().unwrap());
        if begin_rva == 0 && end_rva == 0 {
            continue;
        }
        if begin_rva < end_rva && (end_rva as usize) <= image_size {
            entries.push(RuntimeFunctionEntry {
                begin_rva,
                end_rva,
                unwind_rva,
            });
        }
    }
    entries.sort_unstable_by_key(|e| (e.begin_rva, std::cmp::Reverse(e.end_rva)));
    entries.dedup_by_key(|e| e.begin_rva);
    entries
}

/// Validates that `rva` equals an **exact** `.pdata` `BeginAddress` via binary search.
pub fn is_pdata_function_start(table: &[RuntimeFunctionEntry], rva: u32) -> Option<RuntimeFunctionEntry> {
    let idx = table.binary_search_by_key(&rva, |e| e.begin_rva).ok()?;
    Some(table[idx])
}

/// Maps any instruction `rva` inside a function body `[begin_rva, end_rva)` back to its
/// enclosing `.pdata` [`RuntimeFunctionEntry`] via binary search (`R3` sampler).
pub fn lookup_pdata_function(table: &[RuntimeFunctionEntry], rva: u32) -> Option<RuntimeFunctionEntry> {
    let idx = table.partition_point(|e| e.begin_rva <= rva);
    let entry = *table.get(idx.checked_sub(1)?)?;
    (rva >= entry.begin_rva && rva < entry.end_rva).then_some(entry)
}

/// Writable non-executable `.data`/`.bss` `(start_rva, end_rva)` ranges parsed from the PE header.
static WRITABLE_DATA_RANGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
/// Executable non-writable `.text` `(start_rva, end_rva)` ranges parsed from the PE header.
static EXECUTABLE_TEXT_RANGES: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
/// Sorted `.pdata` runtime function table for `R1` start checks and `R3` RIP symbolication.
static PDATA_TABLE: Mutex<Vec<RuntimeFunctionEntry>> = Mutex::new(Vec::new());

/// Checks whether `[rva, rva + len)` lies completely within a verified `.data`/`.bss` range.
pub fn is_writable_data_rva(rva: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let Some(end) = rva.checked_add(len) else {
        return false;
    };
    let ranges = WRITABLE_DATA_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    ranges.iter().any(|&(lo, hi)| rva >= lo && end <= hi)
}

/// Checks whether `[rva, rva + len)` lies completely within a verified executable `.text` range.
pub fn is_executable_text_rva(rva: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let Some(end) = rva.checked_add(len) else {
        return false;
    };
    let ranges = EXECUTABLE_TEXT_RANGES.lock().unwrap_or_else(|e| e.into_inner());
    ranges.iter().any(|&(lo, hi)| rva >= lo && end <= hi)
}

/// Returns a snapshot of the verified executable `.text` `(start_rva, end_rva)` ranges.
pub(crate) fn executable_text_ranges() -> Vec<(usize, usize)> {
    EXECUTABLE_TEXT_RANGES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Returns a snapshot of the sorted `.pdata` `(begin_rva, end_rva)` function ranges.
pub(crate) fn pdata_function_ranges() -> Vec<(usize, usize)> {
    PDATA_TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|e| (e.begin_rva as usize, e.end_rva as usize))
        .collect()
}

/// Verifies that `[rva, rva + prologue_len)` lies inside a non-writable executable `.text`
/// section AND that `rva` equals an exact `.pdata` `BeginAddress` whose function span is
/// at least `prologue_len` bytes before any built-in detour patches `.text`.
pub fn verify_pdata_and_text_for_detour(rva: usize, prologue_len: usize) -> Result<RuntimeFunctionEntry> {
    if prologue_len < 5 {
        bail!("detour prologue length {prologue_len} at {rva:#x} is shorter than 5-byte jump");
    }
    if !is_executable_text_rva(rva, prologue_len) {
        bail!(
            "RVA {rva:#x}..{:#x} lies outside verified executable .text",
            rva.saturating_add(prologue_len)
        );
    }
    let rva_u32 = u32::try_from(rva).map_err(|_| anyhow::anyhow!("RVA {rva:#x} overflows u32"))?;
    let entry = {
        let pdata = PDATA_TABLE.lock().unwrap_or_else(|e| e.into_inner());
        is_pdata_function_start(&pdata, rva_u32).ok_or_else(|| {
            anyhow::anyhow!("RVA {rva:#x} is not an exact .pdata function BeginAddress")
        })?
    };
    let func_len = (entry.end_rva - entry.begin_rva) as usize;
    if func_len < prologue_len {
        bail!(
            "function at {rva:#x} is only {func_len} bytes (< {prologue_len}-byte detour prologue)"
        );
    }
    Ok(entry)
}

/// Verifies a standalone leaf function `[rva, leaf_end)` that has no `.pdata` unwind entry
/// (pure leaf with no stack allocations/calls): `[rva, leaf_end)` must lie inside executable
/// `.text`, be at least `prologue_len` bytes (`>= 5`), and have zero overlapping `.pdata` ranges.
pub fn verify_pdata_leaf_gap_and_text(
    rva: usize,
    leaf_end: usize,
    prologue_len: usize,
) -> Result<()> {
    if prologue_len < 5 {
        bail!("detour prologue length {prologue_len} at {rva:#x} is shorter than 5-byte jump");
    }
    let Some(span) = leaf_end.checked_sub(rva) else {
        bail!("invalid leaf range {rva:#x}..{leaf_end:#x}");
    };
    if span < prologue_len {
        bail!("leaf {rva:#x}..{leaf_end:#x} is only {span} bytes (< {prologue_len}-byte detour)");
    }
    if !is_executable_text_rva(rva, span) {
        bail!("leaf {rva:#x}..{leaf_end:#x} lies outside verified executable .text");
    }
    let rva_u32 = u32::try_from(rva).map_err(|_| anyhow::anyhow!("RVA {rva:#x} overflows u32"))?;
    let end_u32 =
        u32::try_from(leaf_end).map_err(|_| anyhow::anyhow!("leaf end {leaf_end:#x} overflows u32"))?;
    let pdata = PDATA_TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let idx = pdata.partition_point(|e| e.end_rva <= rva_u32);
    if let Some(overlap) = pdata.get(idx).filter(|e| e.begin_rva < end_u32) {
        bail!(
            "leaf {rva:#x}..{leaf_end:#x} overlaps .pdata entry {:#x}..{:#x}",
            overlap.begin_rva,
            overlap.end_rva
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Safe `VirtualQuery` Memory Readers & Atomic `.data`/`.bss` Writes (R4, R5)
// ---------------------------------------------------------------------------

const MAX_SAFE_REGION_BYTES: usize = 256 << 20;

/// Returns `true` iff a Win32 `MEMORY_BASIC_INFORMATION::Protect` value allows CPU reads
/// without faulting (`PAGE_GUARD` / `PAGE_NOACCESS` rejected; `PAGE_EXECUTE_WRITECOPY` allowed).
#[inline]
const fn is_readable_page_protect(prot: u32) -> bool {
    if (prot & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return false;
    }
    matches!(
        prot & 0xFF,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
            | PAGE_EXECUTE_WRITECOPY
    )
}

/// Validates via `VirtualQuery` that every page in `[addr, addr + len)` is `MEM_COMMIT`,
/// readable, and free of `PAGE_GUARD` / `PAGE_NOACCESS`.
fn is_readable_range(addr: usize, len: usize) -> bool {
    if addr < 0x10000 || len == 0 || len > MAX_SAFE_REGION_BYTES {
        return false;
    }
    let Some(end) = addr.checked_add(len) else {
        return false;
    };
    let mut cur = addr;
    while cur < end {
        // SAFETY: `mbi` is plain data written by `VirtualQuery`.
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: querying virtual memory state of our own address space.
        let queried = unsafe {
            VirtualQuery(cur as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>())
        };
        if queried == 0 || mbi.State != MEM_COMMIT {
            return false;
        }
        if !is_readable_page_protect(mbi.Protect) {
            return false;
        }
        let Some(region_end) = (mbi.BaseAddress as usize).checked_add(mbi.RegionSize) else {
            return false;
        };
        if region_end <= cur {
            return false;
        }
        cur = region_end;
    }
    true
}

/// Safely reads `len` bytes (`1..=256 MiB`) from an arbitrary virtual address after verifying
/// via `VirtualQuery` that every page in `[addr, addr + len)` is `MEM_COMMIT`, readable, and
/// free of `PAGE_GUARD` / `PAGE_NOACCESS`.
pub fn read_safe_region(addr: usize, len: usize) -> Option<Vec<u8>> {
    if !is_readable_range(addr, len) {
        return None;
    }
    let mut out = vec![0u8; len];
    // SAFETY: every page in `addr..addr+len` was verified committed and readable above.
    unsafe { std::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), len) };
    Some(out)
}

/// Safely reads up to `4096` bytes from `addr` after `VirtualQuery` validation.
pub fn read_safe_bytes(addr: usize, len: usize) -> Option<Vec<u8>> {
    if len > 4096 {
        return None;
    }
    read_safe_region(addr, len)
}

/// Scalar types supported by `watch.<name>`, `peek.<id>`, `poke.<id>`, and `follow.<name>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    U8,
    U16,
    U32,
    U64,
    I32,
    F32,
    F64,
}

impl ScalarType {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "u8" => Some(Self::U8),
            "u16" => Some(Self::U16),
            "u32" => Some(Self::U32),
            "u64" => Some(Self::U64),
            "i32" => Some(Self::I32),
            "f32" => Some(Self::F32),
            "f64" => Some(Self::F64),
            _ => None,
        }
    }

    pub const fn size(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::U64 | Self::F64 => 8,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::I32 => "i32",
            Self::F32 => "f32",
            Self::F64 => "f64",
        }
    }
}

/// Typed scalar value used for atomic `.data`/`.bss` reads, writes, watches, and pointer chains.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScalarValue {
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    I32(i32),
    F32(f32),
    F64(f64),
}

impl ScalarValue {
    pub const fn ty(self) -> ScalarType {
        match self {
            Self::U8(_) => ScalarType::U8,
            Self::U16(_) => ScalarType::U16,
            Self::U32(_) => ScalarType::U32,
            Self::U64(_) => ScalarType::U64,
            Self::I32(_) => ScalarType::I32,
            Self::F32(_) => ScalarType::F32,
            Self::F64(_) => ScalarType::F64,
        }
    }

    pub fn parse(ty: ScalarType, raw: &str) -> Option<Self> {
        let s = raw.trim();
        match ty {
            ScalarType::U8 => parse_u64_auto(s).and_then(|v| u8::try_from(v).ok()).map(Self::U8),
            ScalarType::U16 => parse_u64_auto(s).and_then(|v| u16::try_from(v).ok()).map(Self::U16),
            ScalarType::U32 => parse_u64_auto(s).and_then(|v| u32::try_from(v).ok()).map(Self::U32),
            ScalarType::U64 => parse_u64_auto(s).map(Self::U64),
            ScalarType::I32 => parse_i64_auto(s).and_then(|v| i32::try_from(v).ok()).map(Self::I32),
            ScalarType::F32 => s.parse::<f32>().ok().filter(|v| v.is_finite()).map(Self::F32),
            ScalarType::F64 => s.parse::<f64>().ok().filter(|v| v.is_finite()).map(Self::F64),
        }
    }

    pub fn from_le_slice(ty: ScalarType, bytes: &[u8]) -> Option<Self> {
        if bytes.len() < ty.size() {
            return None;
        }
        Some(match ty {
            ScalarType::U8 => Self::U8(bytes[0]),
            ScalarType::U16 => Self::U16(u16::from_le_bytes(bytes[..2].try_into().ok()?)),
            ScalarType::U32 => Self::U32(u32::from_le_bytes(bytes[..4].try_into().ok()?)),
            ScalarType::U64 => Self::U64(u64::from_le_bytes(bytes[..8].try_into().ok()?)),
            ScalarType::I32 => Self::I32(i32::from_le_bytes(bytes[..4].try_into().ok()?)),
            ScalarType::F32 => Self::F32(f32::from_le_bytes(bytes[..4].try_into().ok()?)),
            ScalarType::F64 => Self::F64(f64::from_le_bytes(bytes[..8].try_into().ok()?)),
        })
    }

    pub fn format_log(self) -> String {
        match self {
            Self::U8(v) => format!("{v} ({v:#x})"),
            Self::U16(v) => format!("{v} ({v:#x})"),
            Self::U32(v) => format!("{v} ({v:#x})"),
            Self::U64(v) => format!("{v:#x}"),
            Self::I32(v) => format!("{v}"),
            Self::F32(v) => format!("{v:.4}"),
            Self::F64(v) => format!("{v:.6}"),
        }
    }

    pub fn format_panel(self) -> String {
        match self {
            Self::U8(v) => format!("{v}"),
            Self::U16(v) => format!("{v}"),
            Self::U32(v) => format!("{v}"),
            Self::U64(v) => format!("0X{v:X}"),
            Self::I32(v) => format!("{v}"),
            Self::F32(v) => format!("{v:.4}"),
            Self::F64(v) => format!("{v:.4}"),
        }
    }
}

fn read_scalar_at_rva(rva: usize, ty: ScalarType) -> Option<ScalarValue> {
    let (base, size) = image_bounds()?;
    let end = rva.checked_add(ty.size())?;
    if end > size {
        return None;
    }
    let bytes = read_safe_bytes(base + rva, ty.size())?;
    ScalarValue::from_le_slice(ty, &bytes)
}

/// Safely writes a `Copy` scalar global (`1`, `2`, `4`, or `8` bytes, naturally aligned)
/// at `rva` inside `.data`/`.bss` of the attached RAGE 9 image without calling `VirtualProtect`.
///
/// # Safety
/// The caller must ensure `T` matches the target global's type.
pub unsafe fn write_global<T: Copy>(rva: usize, value: T) -> bool {
    let Some((base, size)) = image_bounds() else {
        return false;
    };
    let len = size_of::<T>();
    let Some(end) = rva.checked_add(len) else {
        return false;
    };
    if end > size || !is_writable_data_rva(rva, len) {
        tracing::warn!(
            rva = format_args!("{rva:#x}"),
            len,
            "rage_hook: refused write_global outside writable .data/.bss section"
        );
        return false;
    }
    let addr = base + rva;
    if !matches!(len, 1 | 2 | 4 | 8) || !addr.is_multiple_of(len) {
        tracing::warn!(
            rva = format_args!("{rva:#x}"),
            len,
            "rage_hook: refused unaligned or non-atomic write_global"
        );
        return false;
    }
    // SAFETY: `mbi` is plain data written by `VirtualQuery`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: querying virtual memory attributes of `addr`.
    let queried = unsafe {
        VirtualQuery(addr as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>())
    };
    let prot = mbi.Protect & 0xFF;
    if queried == 0 || mbi.State != MEM_COMMIT || !matches!(prot, PAGE_READWRITE | PAGE_WRITECOPY) {
        tracing::warn!(
            rva = format_args!("{rva:#x}"),
            protect = format_args!("{:#x}", mbi.Protect),
            "rage_hook: refused write_global on non-RW page"
        );
        return false;
    }
    // SAFETY: verified committed `PAGE_READWRITE` `.data`/`.bss` memory, naturally aligned.
    unsafe {
        match len {
            1 => {
                let v = std::ptr::read_unaligned((&raw const value).cast::<u8>());
                AtomicU8::from_ptr(addr as *mut u8).store(v, Ordering::Relaxed);
            }
            2 => {
                let v = std::ptr::read_unaligned((&raw const value).cast::<u16>());
                AtomicU16::from_ptr(addr as *mut u16).store(v, Ordering::Relaxed);
            }
            4 => {
                let v = std::ptr::read_unaligned((&raw const value).cast::<u32>());
                AtomicU32::from_ptr(addr as *mut u32).store(v, Ordering::Relaxed);
            }
            8 => {
                let v = std::ptr::read_unaligned((&raw const value).cast::<u64>());
                AtomicU64::from_ptr(addr as *mut u64).store(v, Ordering::Relaxed);
            }
            _ => unreachable!(),
        }
    }
    true
}

fn write_scalar_atomic(rva: usize, val: ScalarValue) -> bool {
    // SAFETY: all variants are plain numeric primitives verified inside `.data`/`.bss` by `write_global`.
    unsafe {
        match val {
            ScalarValue::U8(v) => write_global::<u8>(rva, v),
            ScalarValue::U16(v) => write_global::<u16>(rva, v),
            ScalarValue::U32(v) => write_global::<u32>(rva, v),
            ScalarValue::U64(v) => write_global::<u64>(rva, v),
            ScalarValue::I32(v) => write_global::<u32>(rva, v as u32),
            ScalarValue::F32(v) => write_global::<u32>(rva, v.to_bits()),
            ScalarValue::F64(v) => write_global::<u64>(rva, v.to_bits()),
        }
    }
}

/// Atomically writes 4 consecutive `f32` lanes (`[f32; 4]`) in `.data`/`.bss`
/// using four aligned `AtomicU32` stores so readers never observe torn floats.
///
/// # Safety
/// `rva` must name a verified `[f32; 4]` global in `.data`/`.bss`.
pub unsafe fn write_f32x4_atomic(rva: usize, values: [f32; 4]) -> bool {
    let Some((base, size)) = image_bounds() else {
        return false;
    };
    if rva.checked_add(16).is_none_or(|end| end > size) || !is_writable_data_rva(rva, 16) {
        tracing::warn!(rva = format_args!("{rva:#x}"), "rage_hook: refused write_f32x4_atomic outside .data/.bss");
        return false;
    }
    let addr = base + rva;
    if !addr.is_multiple_of(4) {
        return false;
    }
    // SAFETY: `mbi` is plain data written by `VirtualQuery`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: querying virtual memory attributes of `addr`.
    let queried = unsafe {
        VirtualQuery(addr as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>())
    };
    let prot = mbi.Protect & 0xFF;
    if queried == 0 || mbi.State != MEM_COMMIT || !matches!(prot, PAGE_READWRITE | PAGE_WRITECOPY) {
        return false;
    }
    for (i, val) in values.into_iter().enumerate() {
        // SAFETY: verified committed RW `.data` slice and 4-byte alignment per lane.
        unsafe {
            AtomicU32::from_ptr((addr + i * 4) as *mut u32).store(val.to_bits(), Ordering::Relaxed);
        }
    }
    true
}

/// Audit record captured for each frame-boundary atomic write (`R4` / `R9`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteAuditEntry {
    pub frame: u64,
    pub rva: usize,
    pub tag: String,
    pub old_value: String,
    pub new_value: String,
}

#[derive(Debug, Clone)]
struct PendingWrite {
    rva: usize,
    value: ScalarValue,
    tag: String,
}

static PENDING_WRITES: Mutex<Vec<PendingWrite>> = Mutex::new(Vec::new());
static HAS_PENDING_WRITES: AtomicBool = AtomicBool::new(false);
static WRITE_AUDIT_LOG: Mutex<Vec<WriteAuditEntry>> = Mutex::new(Vec::new());

/// Takes and clears accumulated [`WriteAuditEntry`] records (up to 64 recent entries).
pub fn take_write_audit() -> Vec<WriteAuditEntry> {
    let mut guard = WRITE_AUDIT_LOG.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *guard)
}

fn enqueue_scalar_write(rva: usize, value: ScalarValue, tag: impl Into<String>) -> bool {
    let tag = tag.into();
    let len = value.ty().size();
    let enforce_sections = is_rage_active()
        || !WRITABLE_DATA_RANGES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
    if enforce_sections && !is_writable_data_rva(rva, len) {
        tracing::warn!(
            tag = %tag,
            rva = format_args!("{rva:#x}"),
            len,
            "rage_hook: rejected queued write outside writable .data/.bss"
        );
        return false;
    }
    PENDING_WRITES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(PendingWrite { rva, value, tag });
    HAS_PENDING_WRITES.store(true, Ordering::Release);
    true
}

/// Drains queued `.data`/`.bss` global writes synchronously on the frame boundary (`Present`),
/// logging `frame`, `rva`, and `old -> new`. Returns how many writes succeeded.
pub fn flush_pending_writes(frame: u64) -> usize {
    if !HAS_PENDING_WRITES.swap(false, Ordering::AcqRel) {
        return 0;
    }
    let batch: Vec<PendingWrite> = {
        let mut q = PENDING_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *q)
    };
    if !is_rage_active() {
        return 0;
    }
    let mut applied = 0usize;
    let mut audits = Vec::new();
    for item in batch {
        let old_str = read_scalar_at_rva(item.rva, item.value.ty())
            .map_or_else(|| "<unreadable>".to_owned(), ScalarValue::format_log);
        let new_str = item.value.format_log();
        let ok = write_scalar_atomic(item.rva, item.value);
        tracing::info!(
            frame,
            tag = %item.tag,
            ty = item.value.ty().as_str(),
            rva = format_args!("{:#x}", item.rva),
            transition = format_args!("{old_str} -> {new_str}"),
            ok,
            "rage_hook: frame-boundary write"
        );
        if ok {
            applied += 1;
            audits.push(WriteAuditEntry {
                frame,
                rva: item.rva,
                tag: item.tag,
                old_value: old_str,
                new_value: new_str,
            });
        }
    }
    if !audits.is_empty() {
        let mut log = WRITE_AUDIT_LOG.lock().unwrap_or_else(|e| e.into_inner());
        log.extend(audits);
        if log.len() > 64 {
            let drain = log.len() - 64;
            log.drain(0..drain);
        }
    }
    applied
}

// ---------------------------------------------------------------------------
// Wave 5 (`CLAUDE 19:47` п.3): 1-Hz RAGE 9 `CVehicle` Pool Diagnostic Logger
// ---------------------------------------------------------------------------

const VEHICLE_POOL_MAX_CAP: u32 = 65_536;
const VEHICLE_POOL_MIN_STRIDE: u32 = (sdk::VEHICLE_HANDLE_OFF + 4) as u32;
const VEHICLE_POOL_MAX_STRIDE: u32 = 65_536;
const VEH_ECS_MIN_COMP_STRIDE: u32 = (sdk::VEH_COMP_ID_AI_LOD + 1) as u32;
const VEH_ECS_MAX_COMP_STRIDE: u32 = 4096;
const VEH_AI_LOD_MIN_ELEM_SIZE: u64 = (sdk::VEH_AI_LOD_FLAGS_OFF + 4) as u64;
const VEH_AI_LOD_MAX_ELEM_SIZE: u64 = 0x10_0000;
const VEHICLE_POOL_LOG_INTERVAL_MS: u64 = 1000;

/// Parses `VICTORY_VEHICLE_POOL_LOG` (default ON unless `"0"`, `"off"`, `"false"`, or `"no"`).
pub fn parse_vehicle_pool_log_env(spec: Option<&str>) -> bool {
    !matches!(
        spec.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0") | Some("off") | Some("false") | Some("no")
    )
}

#[inline]
fn vehicle_pool_log_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_vehicle_pool_log_env(
            std::env::var("VICTORY_VEHICLE_POOL_LOG").ok().as_deref(),
        );
        if on {
            victory_core::larp_bus::camera_pose::request();
        }
        on
    })
}

/// RAGE 9 `CVehicle` AI LOD classification matching `sub_145404380` (`0x14540448B..0x145404504`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleLodState {
    Real,
    Dummy,
    SuperDummy,
    /// Occupied `CVehicle` slot without an active `CVehicleAiLodComponent` (or transient handle).
    Other,
}

/// Returns `true` iff `fwBasePool::m_aFlags[i]` marks an occupied slot (`0x14540440A`:
/// `andn ecx, flag, occ_mask; setne cl` -> occupied iff `(!flag & occ_mask) == 0`).
#[inline]
pub const fn is_fw_pool_slot_occupied(flag: u32, occ_mask: u32) -> bool {
    occ_mask != 0 && (!flag & occ_mask) == 0
}

/// Extracts the 10-bit ABA generation counter from `fwBasePool::m_aFlags[i]` (`0x144EB382B`).
#[inline]
pub const fn fw_pool_slot_generation(flag: u32) -> u32 {
    flag & sdk::FW_POOL_FLAG_GEN_MASK
}

/// Classifies `*(u32*)(ai_lod_comp + 0x28)` identically to `sub_145404380` (`0x14540448B..0x145404504`):
/// - bit 1 (`0x02`) set -> `Dummy` (takes precedence over bit 2, matching `test al, 2; jne -> 2`)
/// - bit 1 clear & bit 2 (`0x04`) set -> `SuperDummy` (`((4 >> 1) + 1) == 3`)
/// - both clear -> `Real` (`((0 >> 1) + 1) == 1`)
#[inline]
pub const fn classify_vehicle_ai_lod_flags(lod_flags: u32) -> VehicleLodState {
    if (lod_flags & sdk::VEH_AI_LOD_FLAG_DUMMY) != 0 {
        VehicleLodState::Dummy
    } else if (lod_flags & sdk::VEH_AI_LOD_FLAG_SUPERDUMMY) != 0 {
        VehicleLodState::SuperDummy
    } else {
        VehicleLodState::Real
    }
}

/// Maximum world-space distance (meters) from the camera for emitting
/// per-vehicle deletion / `Real -> SuperDummy` diagnostic lines.
pub const VEHICLE_NEAR_CAMERA_MAX_DIST_M: f32 = 80.0;
const VEHICLE_NEAR_LOG_MAX_PER_TICK: usize = 8;
const VEH_XFORM_MIN_ELEM_SIZE: u64 = 0x218;
const VEH_XFORM_MAX_ELEM_SIZE: u64 = 0x2000;
const VEH_WORLD_COORD_ABS_MAX: f32 = 1_000_000.0;

/// Per-slot snapshot identity used to diff consecutive 1-Hz `CVehicle` pool scans.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleSlotEntry {
    pub generation: u32,
    pub state: VehicleLodState,
    pub lod_flags: Option<u32>,
    pub pop_flags: u32,
    pub is_traffic: bool,
    pub pos: Option<[f32; 3]>,
}

/// Kind of near-camera vehicle disappearance/demotion event emitted by the 1-Hz pool logger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleNearEventKind {
    Deleted,
    DemotedRealToSuperDummy,
}

impl VehicleNearEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deleted => "deleted",
            Self::DemotedRealToSuperDummy => "r->sd",
        }
    }
}

/// Compact per-vehicle event detected within [`VEHICLE_NEAR_CAMERA_MAX_DIST_M`] of the camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleNearEvent {
    pub kind: VehicleNearEventKind,
    pub slot: usize,
    pub dist_m: f32,
    pub vis_dot: f32,
    pub prev_state: VehicleLodState,
    pub next_state: Option<VehicleLodState>,
    pub prev_lod_flags: Option<u32>,
    pub next_lod_flags: Option<u32>,
    pub pop_flags: u32,
    pub is_traffic: bool,
    pub pos: [f32; 3],
    pub reason: &'static str,
}

#[inline]
pub fn classify_vehicle_near_vis(dot: f32) -> &'static str {
    if dot >= 0.25 {
        "front"
    } else if dot <= -0.25 {
        "behind"
    } else {
        "side"
    }
}

/// Pure detector collecting all `deleted` (`slot_freed` / `slot_reallocated`) and
/// `Real -> SuperDummy` (`lod_demote_r_to_sd`) transitions within `max_dist_m` of `cam_pos`,
/// sorted closest-first.
pub fn collect_near_camera_vehicle_events(
    prev: &[Option<VehicleSlotEntry>],
    cur: &[Option<VehicleSlotEntry>],
    cam_pos: [f32; 3],
    cam_fwd: [f32; 3],
    max_dist_m: f32,
) -> Vec<VehicleNearEvent> {
    if !cam_pos.iter().all(|v| v.is_finite())
        || !cam_fwd.iter().all(|v| v.is_finite())
        || !max_dist_m.is_finite()
        || max_dist_m <= 0.0
    {
        return Vec::new();
    }
    let fwd_len = (cam_fwd[0] * cam_fwd[0] + cam_fwd[1] * cam_fwd[1] + cam_fwd[2] * cam_fwd[2]).sqrt();
    let fwd_unit = if fwd_len > 1e-4 {
        [cam_fwd[0] / fwd_len, cam_fwd[1] / fwd_len, cam_fwd[2] / fwd_len]
    } else {
        [0.0, 0.0, 0.0]
    };

    let mut out = Vec::new();
    let len = prev.len().max(cur.len());
    for slot in 0..len {
        let p = prev.get(slot).copied().flatten();
        let c = cur.get(slot).copied().flatten();
        let candidate = match (p, c) {
            (Some(old), None) => Some((
                VehicleNearEventKind::Deleted,
                "slot_freed",
                old.pos,
                old.state,
                None,
                old.lod_flags,
                None,
                old.pop_flags,
                old.is_traffic,
            )),
            (Some(old), Some(new)) if old.generation != new.generation => Some((
                VehicleNearEventKind::Deleted,
                "slot_reallocated",
                old.pos,
                old.state,
                Some(new.state),
                old.lod_flags,
                new.lod_flags,
                old.pop_flags,
                old.is_traffic,
            )),
            (Some(old), Some(new))
                if old.state == VehicleLodState::Real
                    && new.state == VehicleLodState::SuperDummy =>
            {
                Some((
                    VehicleNearEventKind::DemotedRealToSuperDummy,
                    "lod_demote_r_to_sd",
                    new.pos.or(old.pos),
                    old.state,
                    Some(new.state),
                    old.lod_flags,
                    new.lod_flags,
                    new.pop_flags,
                    old.is_traffic || new.is_traffic,
                ))
            }
            _ => None,
        };
        let Some((
            kind,
            reason,
            Some(pos),
            prev_state,
            next_state,
            prev_lod_flags,
            next_lod_flags,
            pop_flags,
            is_traffic,
        )) = candidate
        else {
            continue;
        };
        if !pos.iter().all(|v| v.is_finite()) {
            continue;
        }
        let dx = pos[0] - cam_pos[0];
        let dy = pos[1] - cam_pos[1];
        let dz = pos[2] - cam_pos[2];
        let dist_m = (dx * dx + dy * dy + dz * dz).sqrt();
        if !dist_m.is_finite() || dist_m > max_dist_m {
            continue;
        }
        let vis_dot = if dist_m > 1e-4 && fwd_len > 1e-4 {
            ((dx * fwd_unit[0] + dy * fwd_unit[1] + dz * fwd_unit[2]) / dist_m).clamp(-1.0, 1.0)
        } else {
            1.0
        };
        out.push(VehicleNearEvent {
            kind,
            slot,
            dist_m,
            vis_dot,
            prev_state,
            next_state,
            prev_lod_flags,
            next_lod_flags,
            pop_flags,
            is_traffic,
            pos,
            reason,
        });
    }
    out.sort_by(|a, b| a.dist_m.total_cmp(&b.dist_m).then_with(|| a.slot.cmp(&b.slot)));
    out
}

/// Formats one near-camera (`<= 80 m`) vehicle deletion / `real -> superdummy` diagnostic line.
pub fn format_vehicle_near_event_line(
    ev: &VehicleNearEvent,
    counts: VehiclePoolCounts,
    cam_pos: [f32; 3],
    stream_used_bytes: u64,
    stream_oom: u8,
) -> String {
    let lod_str = match (ev.prev_lod_flags, ev.next_lod_flags) {
        (Some(a), Some(b)) => format!("{a:#x}->{b:#x}"),
        (Some(a), None) => format!("{a:#x}->none"),
        (None, Some(b)) => format!("none->{b:#x}"),
        (None, None) => "none".to_owned(),
    };
    let next_str = match ev.next_state {
        Some(s) => format!("{s:?}"),
        None => "None".to_owned(),
    };
    let stream_mb = stream_used_bytes as f64 / (1024.0 * 1024.0);
    format!(
        "rage_hook: VEHICLE_NEAR event={} slot={} dist={:.1}m vis={}({:+.2}) prev={:?} next={} reason={} lod_flags={} pop_flags={:#010x} traffic={} pool={}/{}(real={},sd={}) stream_used_mb={:.1} oom={} pos=({:.1},{:.1},{:.1}) cam=({:.1},{:.1},{:.1})",
        ev.kind.as_str(),
        ev.slot,
        ev.dist_m,
        classify_vehicle_near_vis(ev.vis_dot),
        ev.vis_dot,
        ev.prev_state,
        next_str,
        ev.reason,
        lod_str,
        ev.pop_flags,
        ev.is_traffic,
        counts.total,
        counts.cap,
        counts.real,
        counts.superdummy,
        stream_mb,
        stream_oom,
        ev.pos[0],
        ev.pos[1],
        ev.pos[2],
        cam_pos[0],
        cam_pos[1],
        cam_pos[2],
    )
}

/// Aggregate `CVehicle` pool counts from a single 1-Hz snapshot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VehiclePoolCounts {
    pub cap: u32,
    pub total: u32,
    pub real: u32,
    pub dummy: u32,
    pub superdummy: u32,
    pub other: u32,
    pub traffic: u32,
}

/// Per-second slot spawn/delete and AI-LOD transition counters between snapshots `t-1` and `t`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VehiclePoolTransitions {
    pub spawned: u32,
    pub deleted: u32,
    pub r_to_d: u32,
    pub r_to_sd: u32,
    pub d_to_r: u32,
    pub sd_to_r: u32,
    pub d_to_sd: u32,
    pub sd_to_d: u32,
}

impl VehiclePoolTransitions {
    #[inline]
    pub const fn any(self) -> bool {
        self.spawned != 0
            || self.deleted != 0
            || self.r_to_d != 0
            || self.r_to_sd != 0
            || self.d_to_r != 0
            || self.sd_to_r != 0
            || self.d_to_sd != 0
            || self.sd_to_d != 0
    }
}

/// Pure diff comparing `prev` and `cur` per-slot snapshots (handles pool resizing safely).
pub fn diff_vehicle_pool_slots(
    prev: &[Option<VehicleSlotEntry>],
    cur: &[Option<VehicleSlotEntry>],
) -> VehiclePoolTransitions {
    let mut t = VehiclePoolTransitions::default();
    let len = prev.len().max(cur.len());
    for i in 0..len {
        let p = prev.get(i).copied().flatten();
        let c = cur.get(i).copied().flatten();
        match (p, c) {
            (None, None) => {}
            (None, Some(_)) => t.spawned += 1,
            (Some(_), None) => t.deleted += 1,
            (Some(old), Some(new)) if old.generation != new.generation => {
                // Slot freed and reallocated to a new CVehicle instance within the 1s window.
                t.deleted += 1;
                t.spawned += 1;
            }
            (Some(old), Some(new)) => match (old.state, new.state) {
                (VehicleLodState::Real, VehicleLodState::Dummy) => t.r_to_d += 1,
                (VehicleLodState::Real, VehicleLodState::SuperDummy) => t.r_to_sd += 1,
                (VehicleLodState::Dummy, VehicleLodState::Real) => t.d_to_r += 1,
                (VehicleLodState::SuperDummy, VehicleLodState::Real) => t.sd_to_r += 1,
                (VehicleLodState::Dummy, VehicleLodState::SuperDummy) => t.d_to_sd += 1,
                (VehicleLodState::SuperDummy, VehicleLodState::Dummy) => t.sd_to_d += 1,
                _ => {}
            },
        }
    }
    t
}

/// Formats the compact single-line 1-Hz `VEHICLE` pool diagnostic log entry.
pub fn format_vehicle_pool_log_line(
    counts: VehiclePoolCounts,
    tr: VehiclePoolTransitions,
) -> String {
    format!(
        "rage_hook: VEHICLE pool total={} real={} dummy={} superdummy={} other={} | 1s: +spawn={} -del={} r->d={} r->sd={} d->r={} sd->r={} (cap={} traffic={} d->sd={} sd->d={})",
        counts.total,
        counts.real,
        counts.dummy,
        counts.superdummy,
        counts.other,
        tr.spawned,
        tr.deleted,
        tr.r_to_d,
        tr.r_to_sd,
        tr.d_to_r,
        tr.sd_to_r,
        counts.cap,
        counts.traffic,
        tr.d_to_sd,
        tr.sd_to_d,
    )
}

/// Stack-local `VirtualQuery` region cache valid strictly for one snapshot pass
/// (never persisted across ticks so unmapped or reprotected pages are never stale).
struct ReadableRegionCache {
    regions: [(usize, usize); 8],
    next: usize,
}

impl ReadableRegionCache {
    const fn new() -> Self {
        Self {
            regions: [(0, 0); 8],
            next: 0,
        }
    }

    fn ensure_readable(&mut self, addr: usize, len: usize) -> bool {
        if addr < MIN_USER_VA || len == 0 || len > MAX_SAFE_REGION_BYTES {
            return false;
        }
        let Some(end) = addr.checked_add(len) else {
            return false;
        };
        if end.saturating_sub(1) > MAX_USER_VA {
            return false;
        }
        for &(r_start, r_end) in &self.regions {
            if addr >= r_start && end <= r_end {
                return true;
            }
        }
        let mut cur = addr;
        let mut first_span: Option<(usize, usize)> = None;
        let mut regions_crossed = 0usize;
        while cur < end {
            // SAFETY: `mbi` is plain data written by `VirtualQuery`.
            let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
            // SAFETY: querying virtual memory state of our own address space.
            let queried = unsafe {
                VirtualQuery(cur as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>())
            };
            if queried == 0 || mbi.State != MEM_COMMIT {
                return false;
            }
            if !is_readable_page_protect(mbi.Protect) {
                return false;
            }
            let r_start = mbi.BaseAddress as usize;
            let Some(r_end) = r_start.checked_add(mbi.RegionSize) else {
                return false;
            };
            if r_end <= cur {
                return false;
            }
            if regions_crossed == 0 {
                first_span = Some((r_start, r_end));
            }
            regions_crossed += 1;
            cur = r_end;
        }
        if regions_crossed == 1
            && let Some(span) = first_span
        {
            self.regions[self.next] = span;
            self.next = (self.next + 1) & 7;
        }
        true
    }

    fn read_u8(&mut self, addr: usize) -> Option<u8> {
        if !self.ensure_readable(addr, 1) {
            return None;
        }
        // SAFETY: `addr..addr+1` was just verified committed and readable by `VirtualQuery`.
        Some(unsafe { std::ptr::read_unaligned(addr as *const u8) })
    }

    fn read_u16(&mut self, addr: usize) -> Option<u16> {
        if !self.ensure_readable(addr, 2) {
            return None;
        }
        // SAFETY: `addr..addr+2` was just verified committed and readable by `VirtualQuery`.
        Some(unsafe { std::ptr::read_unaligned(addr as *const u16) })
    }

    fn read_u32(&mut self, addr: usize) -> Option<u32> {
        if !self.ensure_readable(addr, 4) {
            return None;
        }
        // SAFETY: `addr..addr+4` was just verified committed and readable by `VirtualQuery`.
        Some(unsafe { std::ptr::read_unaligned(addr as *const u32) })
    }

    fn read_u64(&mut self, addr: usize) -> Option<u64> {
        if !self.ensure_readable(addr, 8) {
            return None;
        }
        // SAFETY: `addr..addr+8` was just verified committed and readable by `VirtualQuery`.
        Some(unsafe { std::ptr::read_unaligned(addr as *const u64) })
    }

    fn read_f32_3(&mut self, addr: usize) -> Option<[f32; 3]> {
        if !self.ensure_readable(addr, 12) {
            return None;
        }
        // SAFETY: `addr..addr+12` was just verified committed and readable by `VirtualQuery`.
        let raw: [u32; 3] = unsafe { std::ptr::read_unaligned(addr as *const [u32; 3]) };
        let v = [
            f32::from_bits(raw[0]),
            f32::from_bits(raw[1]),
            f32::from_bits(raw[2]),
        ];
        if v.iter().all(|c| c.is_finite() && c.abs() <= VEH_WORLD_COORD_ABS_MAX) {
            Some(v)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
struct VehiclePoolLayoutRvas {
    pool_rva: usize,
    fallback_pool_rva: usize,
    stride_rva: usize,
    map_rva: usize,
    pools_rva: usize,
    xform_entry_rva: Option<usize>,
    xform_id_mode_rva: Option<usize>,
    xform_std_getpos_rva: Option<usize>,
}

impl VehiclePoolLayoutRvas {
    const LIVE_1021: Self = Self {
        pool_rva: sdk::VEHICLE_POOL_PTR_GLOBAL,
        fallback_pool_rva: sdk::ENTITY_POOL_VEHICLE_GLOBAL,
        stride_rva: sdk::VEH_COMP_STRIDE_GLOBAL,
        map_rva: sdk::VEH_COMP_MAP_GLOBAL,
        pools_rva: sdk::VEH_COMP_POOLS_GLOBAL,
        xform_entry_rva: Some(sdk::ENTITY_TRANSFORM_VEH_ENTRY_GLOBAL),
        xform_id_mode_rva: Some(sdk::ENTITY_TRANSFORM_ID_MODE_GLOBAL),
        xform_std_getpos_rva: Some(sdk::ENTITY_TRANSFORM_STD_GETPOS_RVA),
    };
}

struct VehicleTransformContext {
    comp_stride: usize,
    comp_id: usize,
    comp_map: usize,
    xform_base: usize,
    xform_stride: usize,
    expected_getpos_va: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VehicleTransformDiag {
    reason: &'static str,
    comp_stride: u32,
    comp_id: u8,
    id_mode: u8,
    comp_map: usize,
    xform_base: usize,
    xform_stride: u64,
}

fn read_vehicle_transform_context(
    mem: &mut ReadableRegionCache,
    base: usize,
    size: usize,
    rvas: VehiclePoolLayoutRvas,
) -> Option<std::result::Result<VehicleTransformContext, VehicleTransformDiag>> {
    let (entry_rva, id_mode_rva) = (rvas.xform_entry_rva?, rvas.xform_id_mode_rva?);
    let mut diag = VehicleTransformDiag {
        reason: "",
        comp_stride: 0,
        comp_id: 0xff,
        id_mode: 0,
        comp_map: 0,
        xform_base: 0,
        xform_stride: 0,
    };
    if entry_rva
        .checked_add(sdk::ENTITY_TRANSFORM_COMP_ID_OFF + 1)
        .is_none_or(|end| end > size)
        || id_mode_rva.checked_add(1).is_none_or(|end| end > size)
    {
        diag.reason = "rva_oob";
        return Some(Err(diag));
    }
    let Some(entry_va) = base.checked_add(entry_rva) else {
        diag.reason = "va_overflow";
        return Some(Err(diag));
    };
    let Some(mode_va) = base.checked_add(id_mode_rva) else {
        diag.reason = "va_overflow";
        return Some(Err(diag));
    };
    let Some(comp_stride) = mem.read_u32(entry_va + sdk::ENTITY_TRANSFORM_COMP_STRIDE_OFF) else {
        diag.reason = "stride_unreadable";
        return Some(Err(diag));
    };
    diag.comp_stride = comp_stride;
    if !(VEH_ECS_MIN_COMP_STRIDE..=VEH_ECS_MAX_COMP_STRIDE).contains(&comp_stride) {
        diag.reason = "comp_stride_out_of_range";
        return Some(Err(diag));
    }
    let Some(id_mode) = mem.read_u8(mode_va) else {
        diag.reason = "id_mode_unreadable";
        return Some(Err(diag));
    };
    diag.id_mode = id_mode;
    let id_base = if id_mode != 0 {
        entry_va
    } else {
        let Some(alt) = entry_va.checked_add(sdk::ENTITY_TRANSFORM_ID_ALT_DELTA) else {
            diag.reason = "alt_id_overflow";
            return Some(Err(diag));
        };
        alt
    };
    let Some(comp_id_va) = id_base.checked_add(sdk::ENTITY_TRANSFORM_COMP_ID_OFF) else {
        diag.reason = "comp_id_overflow";
        return Some(Err(diag));
    };
    let Some(comp_id) = mem.read_u8(comp_id_va) else {
        diag.reason = "comp_id_unreadable";
        return Some(Err(diag));
    };
    diag.comp_id = comp_id;
    if comp_id == 0xff || usize::from(comp_id) >= comp_stride as usize {
        diag.reason = "comp_id_invalid";
        return Some(Err(diag));
    }
    let map_opt = mem.read_u64(entry_va + sdk::ENTITY_TRANSFORM_COMP_MAP_OFF);
    let pools_opt = mem.read_u64(entry_va + sdk::ENTITY_TRANSFORM_COMP_POOLS_OFF);
    diag.comp_map = map_opt.and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
    let comp_pools = pools_opt.and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&diag.comp_map) {
        diag.reason = "comp_map_invalid";
        return Some(Err(diag));
    }
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&comp_pools) {
        diag.reason = "comp_pools_invalid";
        return Some(Err(diag));
    }
    let Some(desc_off) = usize::from(comp_id).checked_mul(16) else {
        diag.reason = "desc_overflow";
        return Some(Err(diag));
    };
    let Some(base_va) = comp_pools.checked_add(desc_off) else {
        diag.reason = "desc_overflow";
        return Some(Err(diag));
    };
    let Some(stride_va) = base_va.checked_add(8) else {
        diag.reason = "desc_overflow";
        return Some(Err(diag));
    };
    let xform_base_opt = mem.read_u64(base_va);
    let xform_stride_opt = mem.read_u64(stride_va);
    diag.xform_base = xform_base_opt
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    diag.xform_stride = xform_stride_opt.unwrap_or(0);
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&diag.xform_base) {
        diag.reason = "xform_base_invalid";
        return Some(Err(diag));
    }
    if !(VEH_XFORM_MIN_ELEM_SIZE..=VEH_XFORM_MAX_ELEM_SIZE).contains(&diag.xform_stride) {
        diag.reason = "xform_stride_out_of_range";
        return Some(Err(diag));
    }
    let Ok(xform_stride) = usize::try_from(diag.xform_stride) else {
        diag.reason = "xform_stride_overflow";
        return Some(Err(diag));
    };
    let expected_getpos_va = rvas
        .xform_std_getpos_rva
        .and_then(|rva| base.checked_add(rva));
    Some(Ok(VehicleTransformContext {
        comp_stride: comp_stride as usize,
        comp_id: usize::from(comp_id),
        comp_map: diag.comp_map,
        xform_base: diag.xform_base,
        xform_stride,
        expected_getpos_va,
    }))
}

fn read_vehicle_world_pos(
    mem: &mut ReadableRegionCache,
    xform: &VehicleTransformContext,
    ent_idx: usize,
    non_std_xform: &mut u32,
    first_non_std_vfunc: &mut usize,
) -> Option<[f32; 3]> {
    let row_base = ent_idx.checked_mul(xform.comp_stride)?;
    let map_idx = row_base.checked_add(xform.comp_id)?;
    let map_byte_off = map_idx.checked_mul(2)?;
    let map_va = xform.comp_map.checked_add(map_byte_off)?;
    let comp_slot = mem.read_u16(map_va)?;
    if comp_slot == u16::MAX {
        return None;
    }
    let comp_off = usize::from(comp_slot).checked_mul(xform.xform_stride)?;
    let xform_va = xform.xform_base.checked_add(comp_off)?;
    if let Some(expected_va) = xform.expected_getpos_va {
        let vtable = usize::try_from(mem.read_u64(xform_va)?).ok()?;
        let vfunc_va = vtable.checked_add(sdk::ENTITY_TRANSFORM_VTABLE_GETPOS_OFF)?;
        let vfunc = usize::try_from(mem.read_u64(vfunc_va)?).ok()?;
        if vfunc != expected_va {
            *non_std_xform = non_std_xform.saturating_add(1);
            if *first_non_std_vfunc == 0 {
                *first_non_std_vfunc = vfunc;
            }
            return None;
        }
    }
    let invalid_va = xform_va.checked_add(sdk::ENTITY_TRANSFORM_INVALID_FLAGS_OFF)?;
    let invalid_flags = mem.read_u8(invalid_va)?;
    if (invalid_flags & sdk::ENTITY_TRANSFORM_INVALID_BIT) != 0 {
        return None;
    }
    let pos_va = xform_va.checked_add(sdk::ENTITY_TRANSFORM_POS_OFF)?;
    mem.read_f32_3(pos_va)
}

struct VehicleEcsContext {
    comp_stride: usize,
    comp_map: usize,
    ai_lod_base: usize,
    ai_lod_stride: usize,
    traffic_enabled: bool,
}

/// Diagnostic payload capturing raw `CVehicle` ECS globals when AI-LOD lookup is unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VehicleEcsDiag {
    reason: &'static str,
    comp_stride: u32,
    comp_map: usize,
    comp_pools: usize,
    ai_lod_base: usize,
    ai_lod_stride: u64,
}

/// Structured failure detail returned by [`sample_vehicle_pool_with_rvas`] so the 1-Hz
/// vehicle pool logger never fails silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VehiclePoolSampleError {
    step: &'static str,
    pool_ptr: usize,
    storage_ptr: usize,
    flags_ptr: usize,
    cap: u32,
    elem_size: u32,
    occ_mask: u32,
    used_count: u32,
}

/// Optional per-sample metadata populated on a successful [`sample_vehicle_pool_with_rvas`] scan.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct VehiclePoolSampleMeta {
    pool_ptr: usize,
    storage_ptr: usize,
    flags_ptr: usize,
    elem_size: u32,
    occ_mask: u32,
    used_count: u32,
    ecs_diag: Option<VehicleEcsDiag>,
    xform_diag: Option<VehicleTransformDiag>,
    non_std_xform: u32,
    first_non_std_vfunc: usize,
}

fn read_vehicle_ecs_context(
    mem: &mut ReadableRegionCache,
    base: usize,
    size: usize,
    rvas: VehiclePoolLayoutRvas,
) -> std::result::Result<VehicleEcsContext, VehicleEcsDiag> {
    let mut diag = VehicleEcsDiag {
        reason: "",
        comp_stride: 0,
        comp_map: 0,
        comp_pools: 0,
        ai_lod_base: 0,
        ai_lod_stride: 0,
    };
    if rvas.stride_rva.checked_add(4).is_none_or(|end| end > size)
        || rvas.map_rva.checked_add(8).is_none_or(|end| end > size)
        || rvas.pools_rva.checked_add(8).is_none_or(|end| end > size)
    {
        diag.reason = "rva_oob";
        return Err(diag);
    }
    let Some(stride_va) = base.checked_add(rvas.stride_rva) else {
        diag.reason = "va_overflow";
        return Err(diag);
    };
    let Some(map_va) = base.checked_add(rvas.map_rva) else {
        diag.reason = "va_overflow";
        return Err(diag);
    };
    let Some(pools_va) = base.checked_add(rvas.pools_rva) else {
        diag.reason = "va_overflow";
        return Err(diag);
    };
    // Read all three raw globals before validating so diagnostics always report raw values.
    let stride_opt = mem.read_u32(stride_va);
    let map_opt = mem.read_u64(map_va);
    let pools_opt = mem.read_u64(pools_va);
    diag.comp_stride = stride_opt.unwrap_or(0);
    diag.comp_map = map_opt.and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
    diag.comp_pools = pools_opt.and_then(|v| usize::try_from(v).ok()).unwrap_or(0);

    if stride_opt.is_none() || map_opt.is_none() || pools_opt.is_none() {
        diag.reason = "globals_unreadable";
        return Err(diag);
    }
    if !(VEH_ECS_MIN_COMP_STRIDE..=VEH_ECS_MAX_COMP_STRIDE).contains(&diag.comp_stride) {
        diag.reason = "comp_stride_out_of_range";
        return Err(diag);
    }
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&diag.comp_map) {
        diag.reason = "comp_map_invalid";
        return Err(diag);
    }
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&diag.comp_pools) {
        diag.reason = "comp_pools_invalid";
        return Err(diag);
    }
    let Some(ai_desc_off) = sdk::VEH_COMP_ID_AI_LOD.checked_mul(16) else {
        diag.reason = "ai_desc_overflow";
        return Err(diag);
    };
    let Some(ai_base_va) = diag.comp_pools.checked_add(ai_desc_off) else {
        diag.reason = "ai_desc_overflow";
        return Err(diag);
    };
    let Some(ai_stride_va) = ai_base_va.checked_add(8) else {
        diag.reason = "ai_desc_overflow";
        return Err(diag);
    };
    let ai_base_opt = mem.read_u64(ai_base_va);
    let ai_stride_opt = mem.read_u64(ai_stride_va);
    diag.ai_lod_base = ai_base_opt
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(0);
    diag.ai_lod_stride = ai_stride_opt.unwrap_or(0);
    if ai_base_opt.is_none() || ai_stride_opt.is_none() {
        diag.reason = "ai_lod_desc_unreadable";
        return Err(diag);
    }
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&diag.ai_lod_base) {
        diag.reason = "ai_lod_base_invalid";
        return Err(diag);
    }
    if !(VEH_AI_LOD_MIN_ELEM_SIZE..=VEH_AI_LOD_MAX_ELEM_SIZE).contains(&diag.ai_lod_stride) {
        diag.reason = "ai_lod_stride_out_of_range";
        return Err(diag);
    }
    let Ok(ai_lod_stride) = usize::try_from(diag.ai_lod_stride) else {
        diag.reason = "ai_lod_stride_overflow";
        return Err(diag);
    };
    let comp_stride = diag.comp_stride as usize;
    let traffic_enabled = comp_stride > sdk::VEH_COMP_ID_TRAFFIC
        && diag
            .comp_pools
            .checked_add(sdk::VEH_COMP_ID_TRAFFIC * 16)
            .and_then(|va| mem.read_u64(va))
            .is_some_and(|p| p != 0);
    Ok(VehicleEcsContext {
        comp_stride,
        comp_map: diag.comp_map,
        ai_lod_base: diag.ai_lod_base,
        ai_lod_stride,
        traffic_enabled,
    })
}

fn sample_vehicle_pool_with_rvas(
    base: usize,
    size: usize,
    rvas: VehiclePoolLayoutRvas,
    out_slots: &mut Vec<Option<VehicleSlotEntry>>,
    out_meta: Option<&mut VehiclePoolSampleMeta>,
) -> std::result::Result<VehiclePoolCounts, VehiclePoolSampleError> {
    let mut err = VehiclePoolSampleError {
        step: "",
        pool_ptr: 0,
        storage_ptr: 0,
        flags_ptr: 0,
        cap: 0,
        elem_size: 0,
        occ_mask: 0,
        used_count: 0,
    };
    if rvas.pool_rva.checked_add(8).is_none_or(|end| end > size) {
        err.step = "pool_rva_oob";
        return Err(err);
    }
    let mut mem = ReadableRegionCache::new();
    let Some(primary_va) = base.checked_add(rvas.pool_rva) else {
        err.step = "pool_rva_overflow";
        return Err(err);
    };
    let primary_raw = mem.read_u64(primary_va);
    let mut pool_ptr = primary_raw
        .and_then(|raw| usize::try_from(raw).ok())
        .unwrap_or(0);
    let mut fallback_raw = None;
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&pool_ptr)
        && rvas
            .fallback_pool_rva
            .checked_add(8)
            .is_some_and(|end| end <= size)
        && let Some(fb_va) = base.checked_add(rvas.fallback_pool_rva)
    {
        fallback_raw = mem.read_u64(fb_va);
        if let Some(fb_ptr) = fallback_raw.and_then(|raw| usize::try_from(raw).ok())
            && ((MIN_USER_VA..=MAX_USER_VA).contains(&fb_ptr) || pool_ptr == 0)
        {
            pool_ptr = fb_ptr;
        }
    }
    err.pool_ptr = pool_ptr;
    if primary_raw.is_none() && fallback_raw.is_none() {
        err.step = "pool_global_unreadable";
        return Err(err);
    }
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&pool_ptr) {
        err.step = if pool_ptr == 0 {
            "pool_ptr_null"
        } else {
            "pool_ptr_invalid"
        };
        return Err(err);
    }
    if !mem.ensure_readable(pool_ptr, sdk::FW_POOL_HEADER_SIZE) {
        err.step = "pool_header_unreadable";
        return Err(err);
    }
    let (
        Some(storage_raw),
        Some(elem_size),
        Some(cap),
        Some(used_count),
        Some(flags_raw_u64),
        Some(occ_mask),
    ) = (
        mem.read_u64(pool_ptr + sdk::FW_POOL_STORAGE_OFF),
        mem.read_u32(pool_ptr + sdk::FW_POOL_ELEM_SIZE_OFF),
        mem.read_u32(pool_ptr + sdk::FW_POOL_CAPACITY_OFF),
        mem.read_u32(pool_ptr + sdk::FW_POOL_USED_COUNT_OFF),
        mem.read_u64(pool_ptr + sdk::FW_POOL_FLAGS_OFF),
        mem.read_u32(pool_ptr + sdk::FW_POOL_OCC_MASK_OFF),
    )
    else {
        err.step = "pool_header_read_failed";
        return Err(err);
    };
    let storage_ptr = usize::try_from(storage_raw).unwrap_or(0);
    let flags_ptr = usize::try_from(flags_raw_u64).unwrap_or(0);
    err.storage_ptr = storage_ptr;
    err.flags_ptr = flags_ptr;
    err.cap = cap;
    err.elem_size = elem_size;
    err.occ_mask = occ_mask;
    err.used_count = used_count;

    if !(1..=VEHICLE_POOL_MAX_CAP).contains(&cap) {
        err.step = "cap_out_of_range";
        return Err(err);
    }
    if !(VEHICLE_POOL_MIN_STRIDE..=VEHICLE_POOL_MAX_STRIDE).contains(&elem_size) {
        err.step = "elem_size_out_of_range";
        return Err(err);
    }
    if occ_mask == 0 {
        err.step = "occ_mask_zero";
        return Err(err);
    }
    let cap_usize = cap as usize;
    let elem_size_usize = elem_size as usize;
    let Some(flags_byte_len) = cap_usize.checked_mul(4) else {
        err.step = "flags_len_overflow";
        return Err(err);
    };
    let Some(storage_byte_len) = cap_usize.checked_mul(elem_size_usize) else {
        err.step = "storage_len_overflow";
        return Err(err);
    };

    if !(MIN_USER_VA..=MAX_USER_VA).contains(&flags_ptr)
        || flags_ptr
            .checked_add(flags_byte_len.saturating_sub(1))
            .is_none_or(|last| last > MAX_USER_VA)
    {
        err.step = "flags_va_invalid";
        return Err(err);
    }
    // `CVehicle::ms_pPool` (`fwBasePool::Init` at `0x1416CC053..0x1416CC0A5`) reserves virtual
    // storage and demand-commits 64 KiB pages on slot allocation; unoccupied pages stay
    // `MEM_RESERVE`. Validate only user-mode VA bounds here and validate each occupied slot's
    // handle per-slot via `mem.read_u32(handle_va)`.
    if !(MIN_USER_VA..=MAX_USER_VA).contains(&storage_ptr)
        || storage_ptr
            .checked_add(storage_byte_len.saturating_sub(1))
            .is_none_or(|last| last > MAX_USER_VA)
    {
        err.step = "storage_va_invalid";
        return Err(err);
    }
    let Some(flags_raw) = read_safe_region(flags_ptr, flags_byte_len) else {
        err.step = "flags_unreadable";
        return Err(err);
    };

    let (ecs, ecs_diag) = match read_vehicle_ecs_context(&mut mem, base, size, rvas) {
        Ok(ctx) => (Some(ctx), None),
        Err(diag) => (None, Some(diag)),
    };
    let (xform, xform_diag) = match read_vehicle_transform_context(&mut mem, base, size, rvas) {
        Some(Ok(ctx)) => (Some(ctx), None),
        Some(Err(diag)) => (None, Some(diag)),
        None => (None, None),
    };
    let mut non_std_xform = 0u32;
    let mut first_non_std_vfunc = 0usize;

    out_slots.clear();
    out_slots.resize(cap_usize, None);
    let mut counts = VehiclePoolCounts {
        cap,
        ..VehiclePoolCounts::default()
    };

    for i in 0..cap_usize {
        let flag = u32::from_le_bytes(flags_raw[i * 4..i * 4 + 4].try_into().unwrap());
        if !is_fw_pool_slot_occupied(flag, occ_mask) {
            continue;
        }
        counts.total += 1;
        let slot_va = i
            .checked_mul(elem_size_usize)
            .and_then(|off| storage_ptr.checked_add(off));
        let veh_handle = slot_va
            .and_then(|va| va.checked_add(sdk::VEHICLE_HANDLE_OFF))
            .and_then(|handle_va| mem.read_u32(handle_va))
            .unwrap_or(0);
        let pop_flags = slot_va
            .and_then(|va| va.checked_add(sdk::VEHICLE_POP_FLAGS_OFF))
            .and_then(|pop_va| mem.read_u32(pop_va))
            .unwrap_or(0);

        let mut state = VehicleLodState::Other;
        let mut lod_flags_opt = None;
        let mut is_traffic = false;
        let mut pos = None;
        let is_veh_handle =
            (veh_handle & sdk::VEHICLE_HANDLE_TYPE_MASK) == sdk::VEHICLE_HANDLE_TYPE_VEH;
        let ent_idx = (veh_handle & sdk::VEHICLE_HANDLE_INDEX_MASK) as usize;
        if is_veh_handle && ent_idx < sdk::VEHICLE_HANDLE_INDEX_MASK as usize {
            if let Some(ref ecs) = ecs
                && let Some(row_base) = ent_idx.checked_mul(ecs.comp_stride)
                && let Some(ai_idx) = row_base.checked_add(sdk::VEH_COMP_ID_AI_LOD)
                && let Some(ai_byte_off) = ai_idx.checked_mul(2)
                && let Some(map_va) = ecs.comp_map.checked_add(ai_byte_off)
                && let Some(comp_slot) = mem.read_u16(map_va)
                && comp_slot != u16::MAX
                && let Some(comp_off) = usize::from(comp_slot).checked_mul(ecs.ai_lod_stride)
                && let Some(comp_va) = ecs.ai_lod_base.checked_add(comp_off)
                && let Some(flags_va) = comp_va.checked_add(sdk::VEH_AI_LOD_FLAGS_OFF)
                && let Some(lod_flags) = mem.read_u32(flags_va)
            {
                lod_flags_opt = Some(lod_flags);
                state = classify_vehicle_ai_lod_flags(lod_flags);
                if state == VehicleLodState::Real
                    && ecs.traffic_enabled
                    && let Some(tr_idx) = row_base.checked_add(sdk::VEH_COMP_ID_TRAFFIC)
                    && let Some(tr_byte_off) = tr_idx.checked_mul(2)
                    && let Some(tr_map_va) = ecs.comp_map.checked_add(tr_byte_off)
                    && let Some(tr_slot) = mem.read_u16(tr_map_va)
                    && tr_slot != u16::MAX
                {
                    is_traffic = true;
                }
            }
            if let Some(ref xf) = xform {
                pos = read_vehicle_world_pos(
                    &mut mem,
                    xf,
                    ent_idx,
                    &mut non_std_xform,
                    &mut first_non_std_vfunc,
                );
            }
        }

        match state {
            VehicleLodState::Real => {
                counts.real += 1;
                if is_traffic {
                    counts.traffic += 1;
                }
            }
            VehicleLodState::Dummy => counts.dummy += 1,
            VehicleLodState::SuperDummy => counts.superdummy += 1,
            VehicleLodState::Other => counts.other += 1,
        }
        out_slots[i] = Some(VehicleSlotEntry {
            generation: fw_pool_slot_generation(flag),
            state,
            lod_flags: lod_flags_opt,
            pop_flags,
            is_traffic,
            pos,
        });
    }

    if let Some(meta) = out_meta {
        *meta = VehiclePoolSampleMeta {
            pool_ptr,
            storage_ptr,
            flags_ptr,
            elem_size,
            occ_mask,
            used_count,
            ecs_diag,
            xform_diag,
            non_std_xform,
            first_non_std_vfunc,
        };
    }

    Ok(counts)
}

#[inline]
fn should_log_vehicle_pool_failure(fail_tick: u64) -> bool {
    fail_tick == 1
        || fail_tick == 5
        || fail_tick == 15
        || (fail_tick >= 30 && fail_tick.is_multiple_of(30))
}

#[inline]
fn should_emit_vehicle_pool_line(
    counts: VehiclePoolCounts,
    tr: VehiclePoolTransitions,
    became_active: bool,
    empty_ticks: u64,
) -> bool {
    if counts.total > 0 || tr.any() {
        true
    } else {
        became_active || empty_ticks == 1 || (empty_ticks >= 10 && empty_ticks.is_multiple_of(10))
    }
}

struct VehiclePoolTracker {
    prev_slots: Vec<Option<VehicleSlotEntry>>,
    cur_slots: Vec<Option<VehicleSlotEntry>>,
    active: bool,
    fail_ticks: u64,
    last_fail_step: Option<&'static str>,
    empty_ticks: u64,
    ecs_miss_logged: bool,
    xform_miss_logged: bool,
    non_std_xform_logged: bool,
    cam_pose_miss_logged: bool,
}

impl VehiclePoolTracker {
    const fn new() -> Self {
        Self {
            prev_slots: Vec::new(),
            cur_slots: Vec::new(),
            active: false,
            fail_ticks: 0,
            last_fail_step: None,
            empty_ticks: 0,
            ecs_miss_logged: false,
            xform_miss_logged: false,
            non_std_xform_logged: false,
            cam_pose_miss_logged: false,
        }
    }
}

/// Verified read-only `1.0.2.1` image bounds armed during [`install`] even when no
/// `.text` detours are active, so `VICTORY_VEHICLE_POOL_LOG` works without touching `RAGE_ACTIVE`.
static VEHICLE_POOL_IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static VEHICLE_POOL_IMAGE_SIZE: AtomicUsize = AtomicUsize::new(0);
static VEHICLE_POOL_LAST_TICK_MS: AtomicU64 = AtomicU64::new(0);
static VEHICLE_POOL_TRACKER: Mutex<VehiclePoolTracker> = Mutex::new(VehiclePoolTracker::new());

#[inline]
fn vehicle_pool_image_bounds() -> Option<(usize, usize)> {
    if let Some(bounds) = image_bounds() {
        return Some(bounds);
    }
    let base = VEHICLE_POOL_IMAGE_BASE.load(Ordering::Acquire);
    let size = VEHICLE_POOL_IMAGE_SIZE.load(Ordering::Relaxed);
    (base != 0 && size != 0).then_some((base, size))
}

fn verify_rage_1021_header(base: usize, size: usize) -> bool {
    if size != sdk::EXPECTED_IMAGE_SIZE {
        return false;
    }
    let Some(header) = read_safe_bytes(base, 4096) else {
        return false;
    };
    if header.len() < 0x40 || &header[0..2] != b"MZ" {
        return false;
    }
    let pe_off = u32::from_le_bytes(header[0x3c..0x40].try_into().unwrap()) as usize;
    if pe_off.saturating_add(24) > header.len() || &header[pe_off..pe_off + 4] != b"PE\0\0" {
        return false;
    }
    let timestamp = u32::from_le_bytes(header[pe_off + 8..pe_off + 12].try_into().unwrap());
    timestamp == sdk::EXPECTED_TIMESTAMP
}

fn tick_vehicle_pool_log_on_boundary() {
    if !vehicle_pool_log_enabled() {
        return;
    }
    let Some((base, size)) = vehicle_pool_image_bounds() else {
        return;
    };
    let now_ms = trace_mono_ms();
    let last_ms = VEHICLE_POOL_LAST_TICK_MS.load(Ordering::Relaxed);
    if last_ms != 0 && now_ms.saturating_sub(last_ms) < VEHICLE_POOL_LOG_INTERVAL_MS {
        return;
    }
    if VEHICLE_POOL_LAST_TICK_MS
        .compare_exchange(last_ms, now_ms, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let Ok(mut tracker) = VEHICLE_POOL_TRACKER.try_lock() else {
        return;
    };
    let mut meta = VehiclePoolSampleMeta::default();
    let counts = match sample_vehicle_pool_with_rvas(
        base,
        size,
        VehiclePoolLayoutRvas::LIVE_1021,
        &mut tracker.cur_slots,
        Some(&mut meta),
    ) {
        Ok(c) => c,
        Err(err) => {
            if tracker.active {
                tracker.active = false;
                tracker.prev_slots.clear();
                tracker.empty_ticks = 0;
                tracker.fail_ticks = 0;
                tracker.last_fail_step = None;
            }
            tracker.fail_ticks = tracker.fail_ticks.saturating_add(1);
            let step_changed = tracker.last_fail_step != Some(err.step);
            tracker.last_fail_step = Some(err.step);
            if step_changed || should_log_vehicle_pool_failure(tracker.fail_ticks) {
                tracing::info!(
                    fail_tick = tracker.fail_ticks,
                    step = err.step,
                    pool_ptr = format_args!("{:#x}", err.pool_ptr),
                    storage_ptr = format_args!("{:#x}", err.storage_ptr),
                    flags_ptr = format_args!("{:#x}", err.flags_ptr),
                    cap = err.cap,
                    elem_size = format_args!("{:#x}", err.elem_size),
                    occ_mask = format_args!("{:#x}", err.occ_mask),
                    used_count = err.used_count,
                    "rage_hook: VEHICLE pool unavailable"
                );
            }
            return;
        }
    };

    let became_active = !tracker.active;
    if became_active {
        tracker.active = true;
        tracker.fail_ticks = 0;
        tracker.last_fail_step = None;
        tracker.empty_ticks = 0;
        tracing::info!(
            pool_ptr = format_args!("{:#x}", meta.pool_ptr),
            storage_ptr = format_args!("{:#x}", meta.storage_ptr),
            flags_ptr = format_args!("{:#x}", meta.flags_ptr),
            cap = counts.cap,
            elem_size = format_args!("{:#x}", meta.elem_size),
            occ_mask = format_args!("{:#x}", meta.occ_mask),
            used_hdr = meta.used_count,
            ecs_ok = meta.ecs_diag.is_none(),
            "rage_hook: VEHICLE pool active"
        );
    }

    if counts.total > 0 {
        if let Some(ecs_err) = meta.ecs_diag {
            if !tracker.ecs_miss_logged {
                tracker.ecs_miss_logged = true;
                tracing::info!(
                    reason = ecs_err.reason,
                    comp_stride = ecs_err.comp_stride,
                    comp_map = format_args!("{:#x}", ecs_err.comp_map),
                    comp_pools = format_args!("{:#x}", ecs_err.comp_pools),
                    ai_lod_base = format_args!("{:#x}", ecs_err.ai_lod_base),
                    ai_lod_stride = format_args!("{:#x}", ecs_err.ai_lod_stride),
                    total = counts.total,
                    "rage_hook: VEHICLE ECS AI-LOD unavailable (counting vehicles as other)"
                );
            }
        } else if tracker.ecs_miss_logged {
            tracker.ecs_miss_logged = false;
            tracing::info!("rage_hook: VEHICLE ECS AI-LOD active");
        }
        if let Some(xf_err) = meta.xform_diag {
            if !tracker.xform_miss_logged {
                tracker.xform_miss_logged = true;
                tracing::info!(
                    reason = xf_err.reason,
                    comp_stride = xf_err.comp_stride,
                    comp_id = xf_err.comp_id,
                    id_mode = xf_err.id_mode,
                    comp_map = format_args!("{:#x}", xf_err.comp_map),
                    xform_base = format_args!("{:#x}", xf_err.xform_base),
                    xform_stride = format_args!("{:#x}", xf_err.xform_stride),
                    total = counts.total,
                    "rage_hook: VEHICLE transform resolver unavailable (near-camera distances disabled)"
                );
            }
        } else if tracker.xform_miss_logged {
            tracker.xform_miss_logged = false;
            tracing::info!("rage_hook: VEHICLE transform resolver active");
        }
        if meta.non_std_xform > 0 && !tracker.non_std_xform_logged {
            tracker.non_std_xform_logged = true;
            let first_rva = meta.first_non_std_vfunc.saturating_sub(base);
            tracing::info!(
                count = meta.non_std_xform,
                first_vfunc_va = format_args!("{:#x}", meta.first_non_std_vfunc),
                first_vfunc_rva = format_args!("{:#x}", first_rva),
                "rage_hook: VEHICLE slots with non-standard transform vtable observed (skipped safely)"
            );
        }
    }

    let VehiclePoolTracker {
        prev_slots,
        cur_slots,
        empty_ticks,
        cam_pose_miss_logged,
        ..
    } = &mut *tracker;
    let tr = diff_vehicle_pool_slots(prev_slots, cur_slots);
    if !became_active && (tr.deleted > 0 || tr.r_to_sd > 0) {
        if let Some((cam_pos, cam_fwd)) = victory_core::larp_bus::camera_pose::load() {
            if *cam_pose_miss_logged {
                *cam_pose_miss_logged = false;
            }
            let near = collect_near_camera_vehicle_events(
                prev_slots,
                cur_slots,
                cam_pos,
                cam_fwd,
                VEHICLE_NEAR_CAMERA_MAX_DIST_M,
            );
            if !near.is_empty() {
                // SAFETY: verified read-only `1.0.2.1` globals (`0x98d26d8` u64, `0x98d26d0` u8).
                let stream_used =
                    unsafe { read_global::<u64>(sdk::STREAM_POOL_USED_GLOBAL) }.unwrap_or(0);
                let stream_oom =
                    unsafe { read_global::<u8>(sdk::STREAM_POOL_OOM_LATCH_GLOBAL) }.unwrap_or(0);
                for ev in near.iter().take(VEHICLE_NEAR_LOG_MAX_PER_TICK) {
                    let line = format_vehicle_near_event_line(
                        ev,
                        counts,
                        cam_pos,
                        stream_used,
                        stream_oom,
                    );
                    tracing::info!("{line}");
                }
                if near.len() > VEHICLE_NEAR_LOG_MAX_PER_TICK {
                    tracing::info!(
                        suppressed = near.len() - VEHICLE_NEAR_LOG_MAX_PER_TICK,
                        total_near = near.len(),
                        max_dist_m = VEHICLE_NEAR_CAMERA_MAX_DIST_M,
                        "rage_hook: VEHICLE_NEAR additional near-camera vehicle events suppressed this tick"
                    );
                }
            }
        } else if !*cam_pose_miss_logged {
            *cam_pose_miss_logged = true;
            tracing::info!(
                deleted = tr.deleted,
                r_to_sd = tr.r_to_sd,
                "rage_hook: VEHICLE_NEAR waiting for velocity-pass camera pose"
            );
        }
    }
    std::mem::swap(prev_slots, cur_slots);
    if counts.total > 0 || tr.any() {
        *empty_ticks = 0;
    } else {
        *empty_ticks = empty_ticks.saturating_add(1);
    }
    if should_emit_vehicle_pool_line(counts, tr, became_active, *empty_ticks) {
        let line = format_vehicle_pool_log_line(counts, tr);
        tracing::info!("{line}");
    }
}

static INIT_RT_SR_RAN: AtomicBool = AtomicBool::new(false);

fn enforce_w4_rt_off_drift_on_boundary(frame: u64) {
    if frame == 0 || !frame.is_multiple_of(60) || !INIT_RT_SR_RAN.load(Ordering::Acquire) {
        return;
    }
    if W4_ENGINE_RT_OFF.load(Ordering::Relaxed) && !rt_structures_needed() {
        let mut drifted = 0u32;
        for rva in [
            sdk::RT_MASTER_FLAG_A_GLOBAL,
            sdk::RT_MASTER_FLAG_B_GLOBAL,
            sdk::RT_MASTER_FLAG_C_GLOBAL,
            sdk::RT_PIPELINE_ACTIVE_GLOBAL,
        ] {
            // SAFETY: verified `u8` `.data`/`.bss` globals in RAGE 9 `1.0.2.1`.
            if unsafe { read_global::<u8>(rva) }.is_some_and(|v| v != 0)
                && unsafe { write_global(rva, 0u8) }
            {
                drifted += 1;
            }
        }
        if drifted > 0 {
            tracing::info!(
                frame,
                drifted,
                "rage_hook: [NIGHT:W4_SKIP_CPU] re-enforced drifted VICTORY_SKIP_BVH=3 master RT globals back to 0"
            );
        }
    }
    if SR_NON_RT_FALLBACK.load(Ordering::Relaxed)
        && unsafe { read_global::<u8>(sdk::SR_NON_RT_FALLBACK_GLOBAL) } == Some(0)
        && unsafe { write_global(sdk::SR_NON_RT_FALLBACK_GLOBAL, 1u8) }
    {
        tracing::info!(
            frame,
            rva = format_args!("{:#x}", sdk::SR_NON_RT_FALLBACK_GLOBAL),
            "rage_hook: re-enforced drifted native RAGE 9 non-RT Stochastic Reflections fallback (0x6b4df58=1)"
        );
    }
}

/// Callback wired into `victory_gpu::use_present_hook` to advance `VICTORY_AB` live
/// phase switches, apply queued global writes, refresh R5 watches, and reset per-frame
/// sampler suspend budgets at `Present`.
pub fn on_frame_boundary(frame: u64) {
    CURRENT_FRAME.store(frame, Ordering::Relaxed);
    SAMPLE_SUSPEND_NS_THIS_FRAME.store(0, Ordering::Relaxed);
    tick_rage_ab_on_frame_boundary(frame);
    let _ = flush_pending_writes(frame);
    apply_world_lod_mult_on_boundary(frame);
    enforce_w4_rt_off_drift_on_boundary(frame);
    tick_watches_on_frame_boundary(frame);
    tick_vehicle_pool_log_on_boundary();
    if trace_stream_enabled() {
        let last_tick = LAST_WORLD_LOD_TICK_MS.load(Ordering::Acquire);
        if last_tick != 0 {
            let presents = PRESENT_FRAMES_DURING_GAP.fetch_add(1, Ordering::AcqRel) + 1;
            let now_ms = trace_mono_ms();
            let gap_ms = now_ms.saturating_sub(last_tick);
            if gap_ms >= 1000 && presents >= 2 {
                let bucket = gap_ms / 1000;
                let prev_bucket = LAST_FROZEN_NOW_BUCKET.load(Ordering::Relaxed);
                let should_emit =
                    bucket > prev_bucket && (bucket <= 30 || bucket.is_multiple_of(10));
                if should_emit
                    && LAST_FROZEN_NOW_BUCKET
                        .compare_exchange(
                            prev_bucket,
                            bucket,
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        )
                        .is_ok()
                {
                    emit_stream_freeze(StreamFreezeEvent {
                        kind: "WORLD_SIM_FROZEN_NOW",
                        wait_ms: gap_ms as f64,
                        tid: MAIN_WORLD_TID.load(Ordering::Relaxed),
                        fn_rva: sdk::FN_WORLD_LOD_UPDATE as u32,
                        caller_rva: 0,
                        present_frames: presents,
                    });
                }
            }
        }
    }
}

fn format_hex_ascii(bytes: &[u8]) -> String {
    let hex: String = bytes.iter().map(|b| format!("{b:02x} ")).collect();
    let ascii: String = bytes
        .iter()
        .map(|&b| if (0x20..=0x7e).contains(&b) { b as char } else { '.' })
        .collect();
    format!("{} |{ascii}|", hex.trim_end())
}

// ---------------------------------------------------------------------------
// R2: Lock-Free Per-Slot Engine Function Profiler (`ENGINE_SPLIT`)
// ---------------------------------------------------------------------------

const NUM_FIXED_PROFILE_SLOTS: usize = 31;
/// Maximum dynamic RVA detour slots (`R1`).
pub const MAX_DYN_HOOKS: usize = 64;
const TOTAL_PROFILE_SLOTS: usize = NUM_FIXED_PROFILE_SLOTS + MAX_DYN_HOOKS;
const BUCKETS_PER_HOOK: usize = 8;
const EMPTY_CALLER_SENTINEL: u32 = u32::MAX;
const EXTERNAL_CALLER_SENTINEL: u32 = u32::MAX - 1;

struct ThreadTimingBucket {
    tid: AtomicU32,
    calls: AtomicU64,
    ns: AtomicU64,
}

impl ThreadTimingBucket {
    const fn new() -> Self {
        Self {
            tid: AtomicU32::new(0),
            calls: AtomicU64::new(0),
            ns: AtomicU64::new(0),
        }
    }
}

struct CallerTimingBucket {
    caller_rva: AtomicU32,
    calls: AtomicU64,
    ns: AtomicU64,
}

impl CallerTimingBucket {
    const fn new() -> Self {
        Self {
            caller_rva: AtomicU32::new(EMPTY_CALLER_SENTINEL),
            calls: AtomicU64::new(0),
            ns: AtomicU64::new(0),
        }
    }
}

struct TimingProfileSlot {
    window_calls: AtomicU64,
    window_ns: AtomicU64,
    threads: [ThreadTimingBucket; BUCKETS_PER_HOOK],
    callers: [CallerTimingBucket; BUCKETS_PER_HOOK],
}

impl TimingProfileSlot {
    const fn new() -> Self {
        Self {
            window_calls: AtomicU64::new(0),
            window_ns: AtomicU64::new(0),
            threads: [const { ThreadTimingBucket::new() }; BUCKETS_PER_HOOK],
            callers: [const { CallerTimingBucket::new() }; BUCKETS_PER_HOOK],
        }
    }

    #[inline]
    fn record(&self, tid: u32, caller_rva: u32, ns: u64) {
        self.window_calls.fetch_add(1, Ordering::Relaxed);
        self.window_ns.fetch_add(ns, Ordering::Relaxed);

        let t_key = tid.max(1);
        let t_start = (t_key as usize).wrapping_mul(0x9e37_79b9) & (BUCKETS_PER_HOOK - 1);
        for step in 0..BUCKETS_PER_HOOK {
            let b = &self.threads[(t_start + step) & (BUCKETS_PER_HOOK - 1)];
            let cur = b.tid.load(Ordering::Relaxed);
            if cur == t_key
                || (cur == 0
                    && b.tid
                        .compare_exchange(0, t_key, Ordering::Relaxed, Ordering::Relaxed)
                        .is_ok())
                || b.tid.load(Ordering::Relaxed) == t_key
            {
                b.calls.fetch_add(1, Ordering::Relaxed);
                b.ns.fetch_add(ns, Ordering::Relaxed);
                break;
            }
        }

        let c_start = (caller_rva as usize).wrapping_mul(0x85eb_ca6b) & (BUCKETS_PER_HOOK - 1);
        for step in 0..BUCKETS_PER_HOOK {
            let b = &self.callers[(c_start + step) & (BUCKETS_PER_HOOK - 1)];
            let cur = b.caller_rva.load(Ordering::Relaxed);
            if cur == caller_rva
                || (cur == EMPTY_CALLER_SENTINEL
                    && b.caller_rva
                        .compare_exchange(
                            EMPTY_CALLER_SENTINEL,
                            caller_rva,
                            Ordering::Relaxed,
                            Ordering::Relaxed,
                        )
                        .is_ok())
                || b.caller_rva.load(Ordering::Relaxed) == caller_rva
            {
                b.calls.fetch_add(1, Ordering::Relaxed);
                b.ns.fetch_add(ns, Ordering::Relaxed);
                break;
            }
        }
    }

    fn reset(&self) {
        self.window_calls.store(0, Ordering::Relaxed);
        self.window_ns.store(0, Ordering::Relaxed);
        for b in &self.threads {
            b.tid.store(0, Ordering::Relaxed);
            b.calls.store(0, Ordering::Relaxed);
            b.ns.store(0, Ordering::Relaxed);
        }
        for b in &self.callers {
            b.caller_rva.store(EMPTY_CALLER_SENTINEL, Ordering::Relaxed);
            b.calls.store(0, Ordering::Relaxed);
            b.ns.store(0, Ordering::Relaxed);
        }
    }

    fn take_window(&self) -> Option<(u64, u64, Option<(u32, u64)>, Option<(u32, u64)>)> {
        let calls = self.window_calls.swap(0, Ordering::Relaxed);
        let ns = self.window_ns.swap(0, Ordering::Relaxed);
        if calls == 0 {
            return None;
        }
        let mut best_thr: Option<(u32, u64)> = None;
        for b in &self.threads {
            let tid = b.tid.swap(0, Ordering::Relaxed);
            let _c = b.calls.swap(0, Ordering::Relaxed);
            let t_ns = b.ns.swap(0, Ordering::Relaxed);
            if tid != 0 && best_thr.is_none_or(|(_, best_ns)| t_ns > best_ns) {
                best_thr = Some((tid, t_ns));
            }
        }
        let mut best_caller: Option<(u32, u64)> = None;
        for b in &self.callers {
            let rva = b.caller_rva.swap(EMPTY_CALLER_SENTINEL, Ordering::Relaxed);
            let _c = b.calls.swap(0, Ordering::Relaxed);
            let c_ns = b.ns.swap(0, Ordering::Relaxed);
            if rva != EMPTY_CALLER_SENTINEL && best_caller.is_none_or(|(_, best_ns)| c_ns > best_ns) {
                best_caller = Some((rva, c_ns));
            }
        }
        Some((calls, ns, best_thr, best_caller))
    }
}

static TIMING_PROFILE_SLOTS: [TimingProfileSlot; TOTAL_PROFILE_SLOTS] =
    [const { TimingProfileSlot::new() }; TOTAL_PROFILE_SLOTS];

std::thread_local! {
    static CACHED_TID: Cell<u32> = const { Cell::new(0) };
}

#[inline]
fn current_tid_fast() -> u32 {
    CACHED_TID.with(|c| {
        let v = c.get();
        if v != 0 {
            v
        } else {
            // SAFETY: plain Win32 query of the calling thread's ID.
            let id = unsafe { GetCurrentThreadId() };
            c.set(id);
            id
        }
    })
}

#[inline]
fn return_addr_to_rva(ret_va: u64) -> u32 {
    let base = IMAGE_BASE.load(Ordering::Relaxed) as u64;
    let size = IMAGE_SIZE.load(Ordering::Relaxed) as u64;
    if base != 0 && ret_va >= base && ret_va < base.saturating_add(size) {
        (ret_va - base) as u32
    } else {
        EXTERNAL_CALLER_SENTINEL
    }
}

#[inline]
fn record_profile_timing(profile_idx: usize, ret_va: u64, ns: u64) {
    if let Some(slot) = TIMING_PROFILE_SLOTS.get(profile_idx) {
        slot.record(current_tid_fast(), return_addr_to_rva(ret_va), ns);
    }
}

static THREAD_NAME_CACHE: OnceLock<Mutex<HashMap<u32, String>>> = OnceLock::new();

fn query_thread_description_by_handle(thread: HANDLE) -> String {
    let mut name_ptr = std::ptr::null_mut();
    // SAFETY: Win32 allocates `name_ptr` on success; freed with `LocalFree` immediately below.
    unsafe {
        if GetThreadDescription(thread, &mut name_ptr) < 0 || name_ptr.is_null() {
            return String::new();
        }
        let len = (0usize..4096).take_while(|&i| *name_ptr.add(i) != 0).count();
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(name_ptr, len));
        LocalFree(name_ptr.cast::<c_void>());
        text
    }
}

fn cached_thread_label(tid: u32) -> String {
    let cache_lock = THREAD_NAME_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(found) = cache_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&tid)
        .cloned()
    {
        return found;
    }
    // SAFETY: opens a thread in our process with minimal query access.
    let handle = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    let desc = if handle.is_null() {
        String::new()
    } else {
        let s = query_thread_description_by_handle(handle);
        // SAFETY: closing handle opened above.
        unsafe { CloseHandle(handle) };
        s
    };
    let label = if desc.trim().is_empty() {
        format!("tid#{tid}")
    } else {
        let clean: String = desc
            .trim()
            .chars()
            .take(20)
            .map(|c| if c.is_ascii_whitespace() { '_' } else { c })
            .collect();
        format!("{clean}#{tid}")
    };
    if !desc.trim().is_empty() {
        let mut guard = cache_lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() < 512 {
            guard.insert(tid, label.clone());
        }
    }
    label
}

/// One harvested engine function entry for [`format_engine_split`] (`R2`).
#[derive(Debug, Clone)]
pub struct EngineSplitEntry {
    pub name: String,
    pub rva: usize,
    pub calls: u64,
    pub total_ns: u64,
    pub top_thread: String,
    pub top_caller_rva: Option<u32>,
}

/// Pure formatter for `ENGINE_SPLIT` (`R2` / `R9`): sorts descending by inclusive time,
/// keeps `top_n` (15 in production), and formats `ms/frame`, `calls/frame`, top thread,
/// and top caller RVA.
pub fn format_engine_split(
    entries: &[EngineSplitEntry],
    frames: f64,
    top_n: usize,
) -> Option<String> {
    if entries.is_empty() || frames <= 0.0 || top_n == 0 {
        return None;
    }
    let mut sorted: Vec<&EngineSplitEntry> = entries.iter().filter(|e| e.calls > 0).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| {
        b.total_ns
            .cmp(&a.total_ns)
            .then_with(|| b.calls.cmp(&a.calls))
            .then_with(|| a.rva.cmp(&b.rva))
    });
    let parts: Vec<String> = sorted
        .into_iter()
        .take(top_n)
        .map(|e| {
            let ms_pf = (e.total_ns as f64 / 1_000_000.0) / frames;
            let calls_pf = e.calls as f64 / frames;
            let caller = match e.top_caller_rva {
                Some(EXTERNAL_CALLER_SENTINEL) | None => "ext".to_owned(),
                Some(rva) => format!("+{rva:#x}"),
            };
            format!(
                "{}@{:#x}={ms_pf:.2}ms({calls_pf:.1}c,thr={},caller={caller})",
                e.name, e.rva, e.top_thread
            )
        })
        .collect();
    Some(parts.join(" | "))
}

/// Harvests the 1-second `ENGINE_SPLIT` window across all fixed and dynamic `timing` hooks.
/// Wired into `victory_gpu::use_engine_split_hook`.
pub fn take_engine_split(frames: f64) -> Option<String> {
    if !is_rage_active() || frames <= 0.0 {
        return None;
    }
    let mut entries = Vec::new();
    for (idx, fixed) in FIXED_HOOK_SLOTS.iter().enumerate() {
        if let Some((calls, ns, top_thr, top_caller)) = TIMING_PROFILE_SLOTS[idx].take_window() {
            entries.push(EngineSplitEntry {
                name: fixed.name.to_owned(),
                rva: fixed.rva,
                calls,
                total_ns: ns,
                top_thread: top_thr.map_or_else(|| "n/a".to_owned(), |(tid, _)| cached_thread_label(tid)),
                top_caller_rva: top_caller.map(|(rva, _)| rva),
            });
        }
    }
    let dyn_meta = DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner());
    for slot_idx in 0..MAX_DYN_HOOKS {
        let prof_idx = NUM_FIXED_PROFILE_SLOTS + slot_idx;
        if let Some((calls, ns, top_thr, top_caller)) = TIMING_PROFILE_SLOTS[prof_idx].take_window() {
            let (name, rva) = match &dyn_meta[slot_idx] {
                Some(m) => (m.name.to_owned(), m.rva),
                None => (format!("dyn_{slot_idx}"), DYN_SLOT_RVA[slot_idx].load(Ordering::Relaxed)),
            };
            entries.push(EngineSplitEntry {
                name,
                rva,
                calls,
                total_ns: ns,
                top_thread: top_thr.map_or_else(|| "n/a".to_owned(), |(tid, _)| cached_thread_label(tid)),
                top_caller_rva: top_caller.map(|(rva, _)| rva),
            });
        }
    }
    drop(dyn_meta);
    format_engine_split(&entries, frames, 15)
}

// ---------------------------------------------------------------------------
// Fixed Hook Registry & Built-in Hook Infrastructure
// ---------------------------------------------------------------------------

/// Kind of installed RAGE 9 hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    Entry,
    EntryWithReturn,
    CallSite,
}

#[derive(Debug, Clone)]
struct PatchBackup {
    entry: usize,
    original: Vec<u8>,
}

/// Runtime slot owned by each installed hook (lives for `'static`).
pub struct HookSlot {
    pub name: &'static str,
    pub rva: usize,
    pub kind: HookKind,
    pub enabled: AtomicBool,
    pub installed: AtomicBool,
    pub calls: AtomicU64,
    pub active_calls: AtomicU64,
    pub timed_calls: AtomicU64,
    pub total_ns: AtomicU64,
    pub max_ns: AtomicU64,
    backup: Mutex<Option<PatchBackup>>,
}

impl HookSlot {
    pub const fn new(name: &'static str, rva: usize, kind: HookKind, enabled: bool) -> Self {
        Self {
            name,
            rva,
            kind,
            enabled: AtomicBool::new(enabled),
            installed: AtomicBool::new(false),
            calls: AtomicU64::new(0),
            active_calls: AtomicU64::new(0),
            timed_calls: AtomicU64::new(0),
            total_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
            backup: Mutex::new(None),
        }
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn record_call(&self, active: bool, elapsed_ns: Option<u64>) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if active {
            self.active_calls.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(ns) = elapsed_ns {
            self.timed_calls.fetch_add(1, Ordering::Relaxed);
            self.total_ns.fetch_add(ns, Ordering::Relaxed);
            self.max_ns.fetch_max(ns, Ordering::Relaxed);
        }
    }

    pub fn stats(&self) -> HookStats {
        HookStats {
            name: self.name,
            rva: self.rva,
            kind: self.kind,
            enabled: self.enabled.load(Ordering::Relaxed),
            installed: self.installed.load(Ordering::Relaxed),
            calls: self.calls.load(Ordering::Relaxed),
            active_calls: self.active_calls.load(Ordering::Relaxed),
            timed_calls: self.timed_calls.load(Ordering::Relaxed),
            total_ns: self.total_ns.load(Ordering::Relaxed),
            max_ns: self.max_ns.load(Ordering::Relaxed),
        }
    }

    fn set_backup(&self, entry: usize, original: &[u8]) {
        let mut guard = self.backup.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(PatchBackup {
            entry,
            original: original.to_vec(),
        });
        self.installed.store(true, Ordering::Release);
    }
}

/// Read-only telemetry snapshot of one installed hook.
#[derive(Debug, Clone)]
pub struct HookStats {
    pub name: &'static str,
    pub rva: usize,
    pub kind: HookKind,
    pub enabled: bool,
    pub installed: bool,
    pub calls: u64,
    pub active_calls: u64,
    pub timed_calls: u64,
    pub total_ns: u64,
    pub max_ns: u64,
}

static REGISTRY: OnceLock<Mutex<Vec<&'static HookSlot>>> = OnceLock::new();

fn registry() -> &'static Mutex<Vec<&'static HookSlot>> {
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

/// Registers a hook slot in the global registry for live hot-control & stats.
pub fn register_slot(slot: &'static HookSlot) {
    let mut reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    if !reg.iter().any(|s| s.name == slot.name) {
        reg.push(slot);
    }
}

/// Checks whether an entry hook is already installed at `rva` in [`REGISTRY`].
pub fn is_rva_hooked_in_registry(rva: usize) -> bool {
    let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
    reg.iter()
        .any(|s| s.rva == rva && s.installed.load(Ordering::Acquire))
}

/// Toggles an installed built-in or dynamic hook ON or OFF live without rewriting `.text`.
pub fn toggle_hook(name: &str, enabled: bool) -> bool {
    {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = reg.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
            slot.enabled.store(enabled, Ordering::Release);
            return true;
        }
    }
    let meta = DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner());
    for (idx, item) in meta.iter().enumerate() {
        if let Some(m) = item
            && m.name.eq_ignore_ascii_case(name)
        {
            DYN_SLOT_ENABLED[idx].store(u8::from(enabled), Ordering::Release);
            return true;
        }
    }
    false
}

/// Restores original prologue bytes for a named built-in hook and marks it uninstalled.
///
/// # Safety
/// No thread may be executing the exact entry bytes concurrently while they are
/// being restored. For live threads, use `hook.remove=<name>` / [`remove_dynamic_hook`].
pub unsafe fn uninstall_hook(name: &str) -> Result<bool> {
    let slot = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.iter().copied().find(|s| s.name.eq_ignore_ascii_case(name))
    };
    let Some(slot) = slot else {
        return Ok(false);
    };
    let backup = {
        let mut guard = slot.backup.lock().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    let Some(PatchBackup { entry, original }) = backup else {
        return Ok(false);
    };
    slot.enabled.store(false, Ordering::Release);
    slot.installed.store(false, Ordering::Release);
    // SAFETY: caller guarantees quiescence on `entry..entry + original.len()`.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(entry as *const c_void, original.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            bail!("VirtualProtect(uninstall RWX) failed: {}", std::io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(original.as_ptr(), entry as *mut u8, original.len());
        VirtualProtect(entry as *const c_void, original.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), entry as *const c_void, original.len());
    }
    Ok(true)
}

/// Restores original prologue bytes for every installed built-in hook in the registry.
///
/// # Safety
/// Same quiescence requirement as [`uninstall_hook`].
pub unsafe fn uninstall_all() -> usize {
    let names: Vec<&'static str> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.iter().map(|s| s.name).collect()
    };
    let mut restored = 0usize;
    for name in names {
        // SAFETY: forwarded from caller.
        if unsafe { uninstall_hook(name) }.unwrap_or(false) {
            restored += 1;
        }
    }
    restored
}

/// Returns a live telemetry snapshot of all installed built-in and dynamic (`R1`) hooks.
pub fn snapshot() -> Vec<HookStats> {
    let mut out: Vec<HookStats> = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        reg.iter().map(|s| s.stats()).collect()
    };
    let meta = DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner());
    for (idx, item) in meta.iter().enumerate() {
        if let Some(m) = item {
            let mode = DynHookMode::from_u8(DYN_SLOT_MODE[idx].load(Ordering::Relaxed));
            out.push(HookStats {
                name: m.name,
                rva: m.rva,
                kind: match mode {
                    DynHookMode::Timing => HookKind::EntryWithReturn,
                    DynHookMode::Entry | DynHookMode::Count => HookKind::Entry,
                },
                enabled: DYN_SLOT_ENABLED[idx].load(Ordering::Relaxed) != 0,
                installed: DYN_SLOT_INSTALLED[idx].load(Ordering::Relaxed) != 0,
                calls: DYN_SLOT_CALLS[idx].load(Ordering::Relaxed),
                active_calls: DYN_SLOT_ACTIVE_CALLS[idx].load(Ordering::Relaxed),
                timed_calls: DYN_SLOT_TIMED_CALLS[idx].load(Ordering::Relaxed),
                total_ns: DYN_SLOT_TOTAL_NS[idx].load(Ordering::Relaxed),
                max_ns: DYN_SLOT_MAX_NS[idx].load(Ordering::Relaxed),
            });
        }
    }
    out
}

/// Resets per-hook call, timing, `ENGINE_SPLIT`, and BVH skip counters across all hooks.
pub fn reset_stats() -> usize {
    let fixed_len = {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        for s in reg.iter() {
            s.calls.store(0, Ordering::Relaxed);
            s.active_calls.store(0, Ordering::Relaxed);
            s.timed_calls.store(0, Ordering::Relaxed);
            s.total_ns.store(0, Ordering::Relaxed);
            s.max_ns.store(0, Ordering::Relaxed);
        }
        reg.len()
    };
    let mut dyn_len = 0usize;
    for idx in 0..MAX_DYN_HOOKS {
        if DYN_SLOT_INSTALLED[idx].load(Ordering::Relaxed) != 0 {
            dyn_len += 1;
        }
        DYN_SLOT_CALLS[idx].store(0, Ordering::Relaxed);
        DYN_SLOT_ACTIVE_CALLS[idx].store(0, Ordering::Relaxed);
        DYN_SLOT_TIMED_CALLS[idx].store(0, Ordering::Relaxed);
        DYN_SLOT_TOTAL_NS[idx].store(0, Ordering::Relaxed);
        DYN_SLOT_MAX_NS[idx].store(0, Ordering::Relaxed);
        DYN_SLOT_ENTRY_LOGGED[idx].store(0, Ordering::Relaxed);
    }
    for prof in &TIMING_PROFILE_SLOTS {
        prof.reset();
    }
    BVH_SKIPPED_BATCHES.store(0, Ordering::Relaxed);
    BVH_SKIPPED_DESCS.store(0, Ordering::Relaxed);
    BVH_REHYDRATE_SKIPPED_BATCHES.store(0, Ordering::Relaxed);
    BVH_REHYDRATE_SKIPPED_DESCS.store(0, Ordering::Relaxed);
    BVH_COPY_SKIPPED_BATCHES.store(0, Ordering::Relaxed);
    BVH_COPY_SKIPPED_DESCS.store(0, Ordering::Relaxed);
    BVH_JOB_UPDATE_SKIPPED.store(0, Ordering::Relaxed);
    W2_FENCE_FAST_DONE.store(0, Ordering::Relaxed);
    W2_FENCE_WAITED_CALLS.store(0, Ordering::Relaxed);
    W2_FENCE_WAITED_NS.store(0, Ordering::Relaxed);
    W2_FENCE_FALLTHROUGH.store(0, Ordering::Relaxed);
    W5_WORKER_FAST_DONE.store(0, Ordering::Relaxed);
    W5_WORKER_BACKOFF_STEPS.store(0, Ordering::Relaxed);
    W5_WORKER_WAITED_NS.store(0, Ordering::Relaxed);
    W5_AUD_NTCLEAR_CALLS.store(0, Ordering::Relaxed);
    fixed_len + dyn_len
}

// ---------------------------------------------------------------------------
// Automatic x64 Prologue Scanner & RIP-Relative Relocator (with Zen 2 VEX)
// ---------------------------------------------------------------------------

/// Decodes ModRM (+ optional SIB and displacement) starting at `code[pos]`,
/// returning `(bytes_consumed, Option<rip_rel32_disp_offset>)`.
fn decode_modrm(code: &[u8], pos: usize) -> Result<(usize, Option<usize>)> {
    if pos >= code.len() {
        bail!("truncated ModRM byte at offset {pos}");
    }
    let modrm = code[pos];
    let md = modrm >> 6;
    let rm = modrm & 0x07;
    let mut len = 1usize;
    let mut rip_disp = None;

    if md != 0b11 && rm == 0b100 {
        if pos + len >= code.len() {
            bail!("truncated SIB byte at offset {}", pos + len);
        }
        let sib = code[pos + len];
        len += 1;
        if md == 0b00 && (sib & 0x07) == 0b101 {
            len += 4;
        }
    }
    match md {
        0b00 if rm == 0b101 => {
            rip_disp = Some(pos + len);
            len += 4;
        }
        0b01 => len += 1,
        0b10 => len += 4,
        _ => {}
    }
    if pos + len > code.len() {
        bail!("truncated ModRM displacement at offset {pos}");
    }
    Ok((len, rip_disp))
}

/// Decodes one x64 instruction starting at `code[start]`, returning
/// `(next_pos, optional_rip_rel32_disp_offset, is_control_flow_terminator)`.
fn decode_one_x64_insn(code: &[u8], start: usize) -> Result<(usize, Option<usize>, bool)> {
    let mut i = start;
    let mut rex_w = false;
    let mut op_size_16 = false;

    while i < code.len() {
        match code[i] {
            0x66 => {
                op_size_16 = true;
                i += 1;
            }
            0x67 | 0xF0 | 0xF2 | 0xF3 | 0x2E | 0x3E | 0x26 | 0x64 | 0x65 => i += 1,
            _ => break,
        }
    }

    // VEX-encoded AVX/AVX2 instructions (Zen 2 `vmovaps`, `vmovdqu`, `vxorps`, etc.).
    if i < code.len() && (code[i] == 0xC5 || code[i] == 0xC4) {
        let vex_lead = code[i];
        let map_select = if vex_lead == 0xC5 {
            if i + 2 >= code.len() {
                bail!("truncated 2-byte VEX instruction at offset {start}");
            }
            i += 2;
            1u8 // 0x0F map
        } else {
            if i + 3 >= code.len() {
                bail!("truncated 3-byte VEX instruction at offset {start}");
            }
            let mmmmm = code[i + 1] & 0x1F;
            i += 3;
            mmmmm
        };
        let vop = code[i];
        i += 1;
        if vop == 0x77 {
            // vzeroupper / vzeroall (no ModRM)
            return Ok((i, None, false));
        }
        match map_select {
            1 => match vop {
                0x10..=0x17
                | 0x28..=0x2F
                | 0x51..=0x5F
                | 0x60..=0x6F
                | 0x74..=0x76
                | 0x7E
                | 0x7F
                | 0xD1..=0xDF
                | 0xE0..=0xEF
                | 0xF1..=0xFE => {
                    let (m_len, rip) = decode_modrm(code, i)?;
                    return Ok((i + m_len, rip, false));
                }
                0x70..=0x73 | 0xC2 | 0xC4 | 0xC6 => {
                    let (m_len, rip) = decode_modrm(code, i)?;
                    if i + m_len + 1 > code.len() {
                        bail!("truncated VEX imm8 at offset {start}");
                    }
                    return Ok((i + m_len + 1, rip, false));
                }
                _ => bail!("unsupported VEX 0F opcode {vop:#04x} in prologue at offset {start}"),
            },
            2 => {
                let (m_len, rip) = decode_modrm(code, i)?;
                return Ok((i + m_len, rip, false));
            }
            3 => {
                let (m_len, rip) = decode_modrm(code, i)?;
                if i + m_len + 1 > code.len() {
                    bail!("truncated VEX 0F3A imm8 at offset {start}");
                }
                return Ok((i + m_len + 1, rip, false));
            }
            _ => bail!("invalid VEX map {map_select:#x} at offset {start}"),
        }
    }

    if i < code.len() && (0x40..=0x4F).contains(&code[i]) {
        rex_w = (code[i] & 0x08) != 0;
        i += 1;
    }
    if i >= code.len() {
        bail!("truncated instruction after prefix at offset {start}");
    }
    let op = code[i];
    i += 1;
    let mut rip_disp = None;
    let mut term = false;

    match op {
        0x50..=0x5F | 0x90 | 0x98 | 0x99 => {}
        0xC3 | 0xCC => {
            term = true;
        }
        0xC2 => {
            if i + 2 > code.len() {
                bail!("truncated ret imm16 at offset {start}");
            }
            i += 2;
            term = true;
        }
        0xE8 | 0xE9 => {
            if i + 4 > code.len() {
                bail!("truncated rel32 branch at offset {i}");
            }
            rip_disp = Some(i);
            i += 4;
            if op == 0xE9 {
                term = true;
            }
        }
        0xEB | 0x70..=0x7F | 0xE0..=0xE3 => {
            bail!("short rel8 branch ({op:#x}) at offset {} cannot be relocated", i - 1);
        }
        0xA8 => {
            if i + 1 > code.len() {
                bail!("truncated test al, imm8 at offset {start}");
            }
            i += 1;
        }
        0xA9 => {
            let imm = if op_size_16 { 2 } else { 4 };
            if i + imm > code.len() {
                bail!("truncated test eax, imm at offset {start}");
            }
            i += imm;
        }
        0xB0..=0xB7 => {
            if i + 1 > code.len() {
                bail!("truncated mov r8, imm8 at offset {start}");
            }
            i += 1;
        }
        0xB8..=0xBF => {
            let imm = if rex_w { 8 } else if op_size_16 { 2 } else { 4 };
            if i + imm > code.len() {
                bail!("truncated mov r, imm at offset {start}");
            }
            i += imm;
        }
        0x6A => {
            if i + 1 > code.len() {
                bail!("truncated push imm8 at offset {start}");
            }
            i += 1;
        }
        0x68 => {
            let imm = if op_size_16 { 2 } else { 4 };
            if i + imm > code.len() {
                bail!("truncated push imm32 at offset {start}");
            }
            i += imm;
        }
        0x00..=0x03
        | 0x08..=0x0B
        | 0x10..=0x13
        | 0x18..=0x1B
        | 0x20..=0x23
        | 0x28..=0x2B
        | 0x30..=0x33
        | 0x38..=0x3B
        | 0x63
        | 0x84..=0x8B
        | 0x8D
        | 0x8F
        | 0xFF => {
            let reg = (code.get(i).copied().unwrap_or(0) >> 3) & 7;
            if op == 0xFF && (reg == 4 || reg == 5) {
                term = true;
            }
            let (m_len, rip) = decode_modrm(code, i)?;
            rip_disp = rip;
            i += m_len;
        }
        0x80 | 0x83 | 0xC0 | 0xC1 | 0xC6 | 0x6B => {
            let (m_len, rip) = decode_modrm(code, i)?;
            rip_disp = rip;
            i += m_len + 1;
        }
        0x81 | 0xC7 | 0x69 => {
            let (m_len, rip) = decode_modrm(code, i)?;
            rip_disp = rip;
            i += m_len + if op_size_16 { 2 } else { 4 };
        }
        0xF6 => {
            let reg = (code.get(i).copied().unwrap_or(0) >> 3) & 7;
            let (m_len, rip) = decode_modrm(code, i)?;
            rip_disp = rip;
            i += m_len + usize::from(reg <= 1);
        }
        0xF7 => {
            let reg = (code.get(i).copied().unwrap_or(0) >> 3) & 7;
            let (m_len, rip) = decode_modrm(code, i)?;
            rip_disp = rip;
            i += m_len + if reg <= 1 { if op_size_16 { 2 } else { 4 } } else { 0 };
        }
        0x0F => {
            if i >= code.len() {
                bail!("truncated 0F opcode at offset {i}");
            }
            let op2 = code[i];
            i += 1;
            match op2 {
                0x80..=0x8F => {
                    if i + 4 > code.len() {
                        bail!("truncated 0F Jcc rel32 at offset {i}");
                    }
                    rip_disp = Some(i);
                    i += 4;
                }
                0x10..=0x17
                | 0x1F
                | 0x28..=0x2F
                | 0x40..=0x4F
                | 0x51..=0x5F
                | 0x6E
                | 0x6F
                | 0x7E
                | 0x7F
                | 0xAF
                | 0xB6
                | 0xB7
                | 0xBE
                | 0xBF
                | 0xD6 => {
                    let (m_len, rip) = decode_modrm(code, i)?;
                    rip_disp = rip;
                    i += m_len;
                }
                _ => bail!("unsupported 0F {op2:#04x} opcode in prologue at offset {}", i - 2),
            }
        }
        _ => bail!("unsupported opcode {op:#04x} in prologue at offset {}", i - 1),
    }
    if i > code.len() {
        bail!("instruction at end of prologue overran {} bytes", code.len());
    }
    Ok((i, rip_disp, term))
}

/// Scans an x64 instruction sequence (`prologue`) and automatically identifies
/// all RIP-relative `rel32` displacement offsets (`CALL rel32`, `JMP rel32`,
/// `Jcc rel32`, and ModRM `[rip + disp32]`).
pub fn find_rip_rel32_offsets(code: &[u8]) -> Result<Vec<usize>> {
    let mut offsets = Vec::new();
    let mut i = 0usize;
    while i < code.len() {
        let (next, rip, _) = decode_one_x64_insn(code, i)?;
        if let Some(off) = rip {
            offsets.push(off);
        }
        i = next;
    }
    Ok(offsets)
}

/// Decodes whole x64 instructions starting at `code[0]` until at least `min_bytes` (`>= 5`)
/// have been covered, returning `(prologue_len, rip_rel32_disp_offsets)`.
/// Refuses short `rel8` branches, unrecognized opcodes, or control-flow terminators (`ret`,
/// `int3`, unconditional `jmp`) occurring before `min_bytes`.
pub fn measure_prologue(code: &[u8], min_bytes: usize) -> Result<(usize, Vec<usize>)> {
    if code.len() < min_bytes {
        bail!(
            "function body ({} bytes) is shorter than {min_bytes}-byte jump",
            code.len()
        );
    }
    let mut offsets = Vec::new();
    let mut pos = 0usize;
    while pos < min_bytes {
        let (next, rip, is_term) = decode_one_x64_insn(code, pos)?;
        if is_term && next < min_bytes {
            bail!(
                "control-flow terminator at offset {pos} ends function before {min_bytes}-byte detour fits"
            );
        }
        if let Some(off) = rip {
            offsets.push(off);
        }
        pos = next;
    }
    Ok((pos, offsets))
}

/// Relocates x64 instructions copied from `src_addr` into `dst_addr` using explicit
/// `rel32_disp_offsets`.
pub fn relocate_prologue(
    prologue: &[u8],
    src_addr: usize,
    dst_addr: usize,
    rel32_disp_offsets: &[usize],
) -> Result<Vec<u8>> {
    let mut out = prologue.to_vec();
    for &disp_off in rel32_disp_offsets {
        if disp_off + 4 > out.len() {
            bail!("rel32 displacement offset {disp_off} out of prologue bounds ({})", out.len());
        }
        let old_disp = i32::from_le_bytes(out[disp_off..disp_off + 4].try_into().unwrap());
        let src_next = src_addr as i64 + (disp_off + 4) as i64;
        let target = src_next + i64::from(old_disp);
        let dst_next = dst_addr as i64 + (disp_off + 4) as i64;
        let new_disp = i32::try_from(target - dst_next)
            .map_err(|_| anyhow::anyhow!("relocated target {target:#x} out of rel32 reach from {dst_next:#x}"))?;
        out[disp_off..disp_off + 4].copy_from_slice(&new_disp.to_le_bytes());
    }
    Ok(out)
}

/// Automatically scans `prologue` with [`find_rip_rel32_offsets`] and relocates
/// every RIP-relative instruction from `src_addr` to `dst_addr`.
pub fn relocate_prologue_auto(prologue: &[u8], src_addr: usize, dst_addr: usize) -> Result<Vec<u8>> {
    let offsets = find_rip_rel32_offsets(prologue)?;
    relocate_prologue(prologue, src_addr, dst_addr, &offsets)
}

/// Builds a register-preserving x64 entry thunk (identical `Regs` ABI to
/// [`crate::callhook`]) with RIP-relative relocation of the replaced prologue bytes.
fn build_relocated_thunk(
    before: usize,
    prologue: &[u8],
    src_addr: usize,
    thunk_base: usize,
    rel32_disp_offsets: Option<&[usize]>,
) -> Result<Vec<u8>> {
    let mut c = vec![0x9C, 0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53];
    c.extend([0x48, 0x81, 0xEC, 0x88, 0, 0, 0]);
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x7F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]);
    }
    c.extend([0x48, 0x8D, 0x8C, 0x24, 0x88, 0, 0, 0]);
    c.extend([0x48, 0xB8]);
    c.extend((before as u64).to_le_bytes());
    c.extend([0xFF, 0xD0]);
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x6F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]);
    }
    c.extend([0x48, 0x81, 0xC4, 0x88, 0, 0, 0]);
    c.extend([0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58, 0x9D]);
    let prologue_dst = thunk_base + c.len();
    let relocated = match rel32_disp_offsets {
        Some(offs) => relocate_prologue(prologue, src_addr, prologue_dst, offs)?,
        None => relocate_prologue_auto(prologue, src_addr, prologue_dst)?,
    };
    c.extend_from_slice(&relocated);
    c.extend([0xFF, 0x25, 0, 0, 0, 0]);
    c.extend(((src_addr + prologue.len()) as u64).to_le_bytes());
    Ok(c)
}

/// Builds a return-intercept stub that preserves `xmm0`, passes `(&mut rax, &mut ret_slot)`
/// to `after: ReturnAfter`, and returns to `*ret_slot` with the (possibly mutated) `rax`.
fn build_return_stub(after: ReturnAfter) -> Vec<u8> {
    let mut c = vec![
        0x48, 0x83, 0xEC, 0x08,
        0x50,
        0x48, 0x83, 0xEC, 0x30,
    ];
    c.extend([0xF3, 0x0F, 0x7F, 0x44, 0x24, 0x20]);
    c.extend([0x48, 0x8D, 0x4C, 0x24, 0x30]);
    c.extend([0x48, 0x8D, 0x54, 0x24, 0x38]);
    c.extend([0x48, 0xB8]);
    c.extend((after as usize as u64).to_le_bytes());
    c.extend([0xFF, 0xD0]);
    c.extend([0xF3, 0x0F, 0x6F, 0x44, 0x24, 0x20]);
    c.extend([0x48, 0x83, 0xC4, 0x30, 0x58, 0xC3]);
    c
}

/// Allocates a small RX page near `near_to` holding a [`ReturnAfter`] stub.
pub fn make_return_stub(near_to: usize, after: ReturnAfter) -> Result<usize> {
    let code = build_return_stub(after);
    let page = crate::tls::near(near_to, 0)?;
    // SAFETY: fresh writable 4096-byte page from `tls::near`.
    unsafe {
        std::ptr::copy_nonoverlapping(code.as_ptr(), page, code.len());
        let mut old = 0u32;
        if VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old) == 0 {
            bail!("VirtualProtect(return stub RX) failed: {}", std::io::Error::last_os_error());
        }
    }
    Ok(page as usize)
}

/// Installs an entry detour at `entry` with byte verification, automatic or
/// explicit RIP-relative prologue relocation, original-byte backup for
/// [`uninstall_hook`], and registration in [`REGISTRY`].
///
/// # Safety
/// `entry..entry + prologue.len()` must be mapped title code that no thread is executing yet.
pub unsafe fn install_entry_detour(
    slot: &'static HookSlot,
    entry: usize,
    prologue: &[u8],
    rel32_disp_offsets: Option<&[usize]>,
    before: Before,
) -> Result<usize> {
    if prologue.len() < 5 {
        bail!("prologue of {} bytes at {entry:#x} is shorter than 5-byte jmp", prologue.len());
    }
    // SAFETY: caller promises `entry` is mapped.
    let found = unsafe { std::slice::from_raw_parts(entry as *const u8, prologue.len()) };
    if found != prologue {
        bail!("bytes at {entry:#x} differ from expected prologue (got {found:02x?})");
    }
    let page = crate::tls::near(entry, 0)?;
    let thunk_addr = page as usize;
    let thunk_bytes = build_relocated_thunk(before as usize, prologue, entry, thunk_addr, rel32_disp_offsets)?;
    if thunk_bytes.len() > 4096 {
        bail!("detour thunk exceeded 4096 bytes");
    }
    // SAFETY: fresh 4096-byte writable page from `tls::near`.
    unsafe {
        std::ptr::copy_nonoverlapping(thunk_bytes.as_ptr(), page, thunk_bytes.len());
        let mut old = 0u32;
        if VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old) == 0 {
            bail!("VirtualProtect(thunk RX) failed: {}", std::io::Error::last_os_error());
        }
    }
    let rel = i32::try_from(thunk_addr as i64 - (entry as i64 + 5))
        .map_err(|_| anyhow::anyhow!("detour thunk {thunk_addr:#x} out of rel32 reach of {entry:#x}"))?;
    let mut jmp = vec![0xE9];
    jmp.extend_from_slice(&rel.to_le_bytes());
    jmp.resize(prologue.len(), 0x90);
    // SAFETY: caller promises no thread executes `entry` yet; verified bounds above.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(entry as *const c_void, jmp.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            bail!("VirtualProtect(entry RWX) failed: {}", std::io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(jmp.as_ptr(), entry as *mut u8, jmp.len());
        VirtualProtect(entry as *const c_void, jmp.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), entry as *const c_void, jmp.len());
    }
    slot.set_backup(entry, prologue);
    register_slot(slot);
    Ok(thunk_addr)
}

/// Installs a 100% fiber-safe, native Win64 ABI wrapper detour at `entry`
/// (identical to `larp.exe`'s detours):
/// - Verifies `entry..entry + prologue.len()` against `prologue`.
/// - Relocates `prologue` into a fresh RX page (`thunk_addr + 0`) followed by
///   an absolute `jmp [rip+0]` back to `entry + prologue.len()`, and stores
///   `thunk_addr` in `orig_slot` so the wrapper can call the original function directly.
/// - Places an absolute `jmp [rip+0]` to `wrapper_fn` at `thunk_addr + 64`, and
///   patches `entry` with a 5-byte `jmp rel32` to `thunk_addr + 64` + NOP padding.
///
/// # Safety
/// `entry..entry + prologue.len()` must be mapped title code with no title thread
/// executing it yet, and `wrapper_fn` must match the target's x64 calling convention.
pub unsafe fn install_wrapper_detour(
    slot: &'static HookSlot,
    entry: usize,
    prologue: &[u8],
    rel32_disp_offsets: Option<&[usize]>,
    wrapper_fn: usize,
    orig_slot: &'static AtomicUsize,
) -> Result<usize> {
    if prologue.len() < 5 {
        bail!("wrapper prologue of {} bytes at {entry:#x} is shorter than 5-byte jmp", prologue.len());
    }
    // SAFETY: caller promises `entry` is mapped.
    let found = unsafe { std::slice::from_raw_parts(entry as *const u8, prologue.len()) };
    if found != prologue {
        bail!("bytes at {entry:#x} differ from expected prologue (got {found:02x?})");
    }
    let page = crate::tls::near(entry, 0)?;
    let tramp_addr = page as usize;
    let relocated = match rel32_disp_offsets {
        Some(offs) => relocate_prologue(prologue, entry, tramp_addr, offs)?,
        None => relocate_prologue_auto(prologue, entry, tramp_addr)?,
    };
    let mut tramp = relocated;
    tramp.extend([0xFF, 0x25, 0, 0, 0, 0]);
    tramp.extend(((entry + prologue.len()) as u64).to_le_bytes());
    if tramp.len() > 64 {
        bail!("wrapper trampoline exceeded 64 bytes ({} B)", tramp.len());
    }
    let stub_offset = 64usize;
    let stub_addr = tramp_addr + stub_offset;
    let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
    stub.extend((wrapper_fn as u64).to_le_bytes());

    // SAFETY: fresh 4096-byte writable page from `tls::near`.
    unsafe {
        std::ptr::copy_nonoverlapping(tramp.as_ptr(), page, tramp.len());
        std::ptr::copy_nonoverlapping(stub.as_ptr(), page.add(stub_offset), stub.len());
        let mut old = 0u32;
        if VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old) == 0 {
            bail!("VirtualProtect(wrapper thunk RX) failed: {}", std::io::Error::last_os_error());
        }
    }
    orig_slot.store(tramp_addr, Ordering::Release);

    let rel = i32::try_from(stub_addr as i64 - (entry as i64 + 5))
        .map_err(|_| anyhow::anyhow!("wrapper stub {stub_addr:#x} out of rel32 reach of {entry:#x}"))?;
    let mut jmp = vec![0xE9];
    jmp.extend_from_slice(&rel.to_le_bytes());
    jmp.resize(prologue.len(), 0x90);
    // SAFETY: single-threaded startup; verified bounds above.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(entry as *const c_void, jmp.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            bail!("VirtualProtect(entry RWX) failed: {}", std::io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(jmp.as_ptr(), entry as *mut u8, jmp.len());
        VirtualProtect(entry as *const c_void, jmp.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), entry as *const c_void, jmp.len());
    }
    slot.set_backup(entry, prologue);
    register_slot(slot);
    Ok(tramp_addr)
}

/// Callback for [`install_skip_detour`]: returns `1` to skip the hooked function
/// immediately (returning `(*regs).rax` to caller) or `0` to run the original body.
pub type SkipGate = unsafe extern "C" fn(*mut Regs) -> u8;

fn build_skip_detour_thunk(
    gate: usize,
    prologue: &[u8],
    src_addr: usize,
    thunk_base: usize,
    rel32_disp_offsets: Option<&[usize]>,
) -> Result<Vec<u8>> {
    let mut c = vec![0x9C, 0x50, 0x51, 0x52, 0x41, 0x50, 0x41, 0x51, 0x41, 0x52, 0x41, 0x53];
    c.extend([0x48, 0x81, 0xEC, 0x88, 0, 0, 0]);
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x7F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]);
    }
    c.extend([0x48, 0x8D, 0x8C, 0x24, 0x88, 0, 0, 0]);
    c.extend([0x48, 0xB8]);
    c.extend((gate as u64).to_le_bytes());
    c.extend([0xFF, 0xD0]);
    for x in 0..6u8 {
        c.extend([0xF3, 0x0F, 0x6F, 0x44 | x << 3, 0x24, 0x20 + 0x10 * x]);
    }
    c.extend([0x48, 0x81, 0xC4, 0x88, 0, 0, 0]);
    c.extend([0x84, 0xC0]);
    c.extend([0x74, 0x0D]);
    c.extend([0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58, 0x9D, 0xC3]);
    c.extend([0x41, 0x5B, 0x41, 0x5A, 0x41, 0x59, 0x41, 0x58, 0x5A, 0x59, 0x58, 0x9D]);
    let prologue_dst = thunk_base + c.len();
    let relocated = match rel32_disp_offsets {
        Some(offs) => relocate_prologue(prologue, src_addr, prologue_dst, offs)?,
        None => relocate_prologue_auto(prologue, src_addr, prologue_dst)?,
    };
    c.extend_from_slice(&relocated);
    c.extend([0xFF, 0x25, 0, 0, 0, 0]);
    c.extend(((src_addr + prologue.len()) as u64).to_le_bytes());
    Ok(c)
}

/// Installs a register-preserving x64 entry detour whose `gate` callback may
/// cleanly skip the entire function (`return 1`, returning `(*regs).rax` to the
/// caller) or fall through to the relocated prologue (`return 0`).
///
/// # Safety
/// Same safety contract as [`install_entry_detour`].
pub unsafe fn install_skip_detour(
    slot: &'static HookSlot,
    entry: usize,
    prologue: &[u8],
    rel32_disp_offsets: Option<&[usize]>,
    gate: SkipGate,
) -> Result<usize> {
    if prologue.len() < 5 {
        bail!("prologue of {} bytes at {entry:#x} is shorter than 5-byte jmp", prologue.len());
    }
    // SAFETY: caller promises `entry` is mapped.
    let found = unsafe { std::slice::from_raw_parts(entry as *const u8, prologue.len()) };
    if found != prologue {
        bail!("bytes at {entry:#x} differ from expected prologue (got {found:02x?})");
    }
    let page = crate::tls::near(entry, 0)?;
    let thunk_addr = page as usize;
    let thunk_bytes = build_skip_detour_thunk(gate as usize, prologue, entry, thunk_addr, rel32_disp_offsets)?;
    if thunk_bytes.len() > 4096 {
        bail!("skip detour thunk exceeded 4096 bytes");
    }
    // SAFETY: fresh 4096-byte writable page from `tls::near`.
    unsafe {
        std::ptr::copy_nonoverlapping(thunk_bytes.as_ptr(), page, thunk_bytes.len());
        let mut old = 0u32;
        if VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old) == 0 {
            bail!("VirtualProtect(skip thunk RX) failed: {}", std::io::Error::last_os_error());
        }
    }
    let rel = i32::try_from(thunk_addr as i64 - (entry as i64 + 5))
        .map_err(|_| anyhow::anyhow!("skip detour thunk {thunk_addr:#x} out of rel32 reach of {entry:#x}"))?;
    let mut jmp = vec![0xE9];
    jmp.extend_from_slice(&rel.to_le_bytes());
    jmp.resize(prologue.len(), 0x90);
    // SAFETY: caller promises no thread executes `entry` yet; verified bounds above.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(entry as *const c_void, jmp.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            bail!("VirtualProtect(entry RWX) failed: {}", std::io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(jmp.as_ptr(), entry as *mut u8, jmp.len());
        VirtualProtect(entry as *const c_void, jmp.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), entry as *const c_void, jmp.len());
    }
    slot.set_backup(entry, prologue);
    register_slot(slot);
    Ok(thunk_addr)
}

// ---------------------------------------------------------------------------
// R1: Dynamic Hooks by RVA (`hook.add` / `hook.remove`) — 64 Naked x64 Slots
// ---------------------------------------------------------------------------

/// Operating mode of a dynamic RVA detour (`hook.add=<rva>:<name>:<entry|timing|count>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DynHookMode {
    Count = 0,
    Entry = 1,
    Timing = 2,
}

impl DynHookMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "count" => Some(Self::Count),
            "entry" => Some(Self::Entry),
            "timing" => Some(Self::Timing),
            _ => None,
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Entry,
            2 => Self::Timing,
            _ => Self::Count,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Count => "count",
            Self::Entry => "entry",
            Self::Timing => "timing",
        }
    }
}

#[derive(Debug, Clone)]
struct DynHookMeta {
    name: &'static str,
    rva: usize,
    prologue_len: usize,
}

static DYN_SLOT_ENABLED: [AtomicU8; MAX_DYN_HOOKS] = [const { AtomicU8::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_INSTALLED: [AtomicU8; MAX_DYN_HOOKS] = [const { AtomicU8::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_MODE: [AtomicU8; MAX_DYN_HOOKS] = [const { AtomicU8::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_TRAMPOLINE: [AtomicUsize; MAX_DYN_HOOKS] = [const { AtomicUsize::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_RVA: [AtomicUsize; MAX_DYN_HOOKS] = [const { AtomicUsize::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_CALLS: [AtomicU64; MAX_DYN_HOOKS] = [const { AtomicU64::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_ACTIVE_CALLS: [AtomicU64; MAX_DYN_HOOKS] = [const { AtomicU64::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_TIMED_CALLS: [AtomicU64; MAX_DYN_HOOKS] = [const { AtomicU64::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_TOTAL_NS: [AtomicU64; MAX_DYN_HOOKS] = [const { AtomicU64::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_MAX_NS: [AtomicU64; MAX_DYN_HOOKS] = [const { AtomicU64::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_ENTRY_LOGGED: [AtomicU64; MAX_DYN_HOOKS] = [const { AtomicU64::new(0) }; MAX_DYN_HOOKS];
static DYN_SLOT_META: Mutex<[Option<DynHookMeta>; MAX_DYN_HOOKS]> =
    Mutex::new([const { None }; MAX_DYN_HOOKS]);

const _: () = assert!(size_of::<[AtomicU8; MAX_DYN_HOOKS]>() == MAX_DYN_HOOKS);
const _: () = assert!(size_of::<[AtomicUsize; MAX_DYN_HOOKS]>() == MAX_DYN_HOOKS * 8);

struct DynRetFrame {
    slot_idx: usize,
    orig_ret: u64,
    entry_rsp: usize,
    started: Instant,
}

std::thread_local! {
    static DYN_RET_STACK: RefCell<Vec<DynRetFrame>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn dyn_hook_on_entry(slot_idx: usize, ret_slot: *mut u64) {
    if slot_idx >= MAX_DYN_HOOKS {
        return;
    }
    DYN_SLOT_CALLS[slot_idx].fetch_add(1, Ordering::Relaxed);
    if DYN_SLOT_ENABLED[slot_idx].load(Ordering::Relaxed) == 0 {
        return;
    }
    DYN_SLOT_ACTIVE_CALLS[slot_idx].fetch_add(1, Ordering::Relaxed);
    let mode = DynHookMode::from_u8(DYN_SLOT_MODE[slot_idx].load(Ordering::Relaxed));
    match mode {
        DynHookMode::Count => {}
        DynHookMode::Entry => {
            let n = DYN_SLOT_ENTRY_LOGGED[slot_idx].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || (n <= 4096 && n.is_power_of_two()) || n.is_multiple_of(10_000) {
                // SAFETY: `ret_slot` points to `[entry_rsp]` saved by `dyn_detour_slot`.
                let orig_ret = unsafe { *ret_slot };
                let caller_rva = return_addr_to_rva(orig_ret);
                let rva = DYN_SLOT_RVA[slot_idx].load(Ordering::Relaxed);
                tracing::info!(
                    slot = slot_idx,
                    rva = format_args!("{rva:#x}"),
                    hits = n,
                    tid = current_tid_fast(),
                    caller = format_args!("{caller_rva:#x}"),
                    "rage_hook: dynamic entry hit"
                );
            }
        }
        DynHookMode::Timing => {
            // SAFETY: `ret_slot` points to the caller return address on the stack (`entry_rsp`).
            let orig_ret = unsafe { *ret_slot };
            let entry_rsp = ret_slot as usize;
            DYN_RET_STACK.with(|stack| {
                let mut s = stack.borrow_mut();
                while s.last().is_some_and(|top| top.entry_rsp < entry_rsp) {
                    s.pop();
                }
                s.push(DynRetFrame {
                    slot_idx,
                    orig_ret,
                    entry_rsp,
                    started: Instant::now(),
                });
            });
            // SAFETY: redirecting `[entry_rsp]` to our return trampoline; restored in `dyn_hook_on_return`.
            unsafe {
                *ret_slot = dyn_detour_return_trampoline as *const () as usize as u64;
            }
        }
    }
}

unsafe extern "C" fn dyn_hook_on_return(ret_out: *mut u64) {
    let target_rsp = ret_out as usize;
    let frame = DYN_RET_STACK.with(|stack| {
        let mut s = stack.borrow_mut();
        while s.last().is_some_and(|top| top.entry_rsp < target_rsp) {
            s.pop();
        }
        s.pop()
    });
    if let Some(f) = frame {
        // SAFETY: `ret_out` is the reserved return-address slot on `dyn_detour_return_trampoline`'s stack.
        unsafe { *ret_out = f.orig_ret };
        let ns = f.started.elapsed().as_nanos().min(u64::MAX as u128) as u64;
        if f.slot_idx < MAX_DYN_HOOKS {
            DYN_SLOT_TIMED_CALLS[f.slot_idx].fetch_add(1, Ordering::Relaxed);
            DYN_SLOT_TOTAL_NS[f.slot_idx].fetch_add(ns, Ordering::Relaxed);
            DYN_SLOT_MAX_NS[f.slot_idx].fetch_max(ns, Ordering::Relaxed);
            record_profile_timing(NUM_FIXED_PROFILE_SLOTS + f.slot_idx, f.orig_ret, ns);
        }
    }
}

/// Naked x64 dynamic entry detour slot `SLOT` (`0..64`).
/// - Fast-path (`DYN_SLOT_ENABLED[SLOT] == 0`): 2 instructions (`cmp` + `jmp`) straight to the
///   relocated prologue trampoline without modifying registers or stack (`hook.remove`).
/// - Active path: preserves `rflags`, `rax`, `rcx`, `rdx`, `r8..r11`, and `xmm0..xmm5` with
///   16-byte stack alignment + 32-byte Win64 shadow space, calls [`dyn_hook_on_entry`],
///   restores the exact entry register/stack state (preserving 5th+ stack arguments!), and
///   jumps to the relocated prologue trampoline.
#[unsafe(naked)]
unsafe extern "C" fn dyn_detour_slot<const SLOT: usize>() {
    core::arch::naked_asm!(
        "cmp byte ptr [rip + {enabled} + {slot}], 0",
        "jne 2f",
        "jmp qword ptr [rip + {tramp} + {slot} * 8]",
        "2:",
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movdqu xmmword ptr [rsp + 0x20], xmm0",
        "movdqu xmmword ptr [rsp + 0x30], xmm1",
        "movdqu xmmword ptr [rsp + 0x40], xmm2",
        "movdqu xmmword ptr [rsp + 0x50], xmm3",
        "movdqu xmmword ptr [rsp + 0x60], xmm4",
        "movdqu xmmword ptr [rsp + 0x70], xmm5",
        "mov ecx, {slot}",
        "lea rdx, [rsp + 0xc8]",
        "call {on_entry}",
        "movdqu xmm0, xmmword ptr [rsp + 0x20]",
        "movdqu xmm1, xmmword ptr [rsp + 0x30]",
        "movdqu xmm2, xmmword ptr [rsp + 0x40]",
        "movdqu xmm3, xmmword ptr [rsp + 0x50]",
        "movdqu xmm4, xmmword ptr [rsp + 0x60]",
        "movdqu xmm5, xmmword ptr [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {tramp} + {slot} * 8]",
        enabled = sym DYN_SLOT_ENABLED,
        tramp = sym DYN_SLOT_TRAMPOLINE,
        on_entry = sym dyn_hook_on_entry,
        slot = const SLOT,
    )
}

/// Naked x64 return-intercept trampoline shared by dynamic `timing` hooks:
/// preserves integer (`rax`, `rdx`) and floating-point/vector (`xmm0`, `xmm1`) return values
/// on a 16-byte aligned frame with 32-byte shadow space, restores the caller's original return
/// address, and returns directly to the caller.
#[unsafe(naked)]
unsafe extern "C" fn dyn_detour_return_trampoline() {
    core::arch::naked_asm!(
        "sub rsp, 8",
        "push rax",
        "push rdx",
        "sub rsp, 0x48",
        "movdqu xmmword ptr [rsp + 0x20], xmm0",
        "movdqu xmmword ptr [rsp + 0x30], xmm1",
        "lea rcx, [rsp + 0x58]",
        "call {on_ret}",
        "movdqu xmm0, xmmword ptr [rsp + 0x20]",
        "movdqu xmm1, xmmword ptr [rsp + 0x30]",
        "add rsp, 0x48",
        "pop rdx",
        "pop rax",
        "ret",
        on_ret = sym dyn_hook_on_return,
    )
}

macro_rules! dyn_slot_table {
    ($($i:literal),* $(,)?) => {
        [$(dyn_detour_slot::<$i> as *const () as usize),*]
    };
}

fn dyn_slot_entry_addr(slot_idx: usize) -> usize {
    let table: [usize; MAX_DYN_HOOKS] = dyn_slot_table![
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31,
        32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
        48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63,
    ];
    table[slot_idx]
}

#[repr(C, align(16))]
struct AlignedContext(CONTEXT);

/// Enumerates all thread IDs in our process except the calling thread.
fn enumerate_other_thread_ids() -> Vec<u32> {
    // SAFETY: plain Win32 process/thread snapshot queries.
    let (me, pid, snap) = unsafe {
        (
            GetCurrentThreadId(),
            GetCurrentProcessId(),
            CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0),
        )
    };
    if snap == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    let mut ids = Vec::new();
    // SAFETY: zeroed is a valid `THREADENTRY32` once `dwSize` is initialized.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = size_of::<THREADENTRY32>() as u32;
    // SAFETY: valid snapshot handle and initialized `THREADENTRY32`.
    let mut more = unsafe { Thread32First(snap, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid && entry.th32ThreadID != me {
            ids.push(entry.th32ThreadID);
        }
        // SAFETY: valid snapshot handle and `THREADENTRY32`.
        more = unsafe { Thread32Next(snap, &mut entry) } != 0;
    }
    // SAFETY: closing snapshot handle opened above.
    unsafe { CloseHandle(snap) };
    ids
}

/// Suspends other threads in our process while verifying none has `Rip` inside the
/// 5-byte prologue patch window `(entry .. entry + patch_len)` (Detours-style safe publish).
struct QuiescedThreads {
    handles: Vec<HANDLE>,
}

impl QuiescedThreads {
    fn acquire_outside_range(entry: usize, patch_len: usize) -> Result<Self> {
        let hi = entry.saturating_add(patch_len);
        for _attempt in 0..25 {
            let tids = enumerate_other_thread_ids();
            let mut handles = Vec::with_capacity(tids.len());
            let mut conflict = false;
            for tid in tids {
                // SAFETY: opening a thread of our own process.
                let h = unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, 0, tid) };
                if h.is_null() {
                    continue;
                }
                // SAFETY: suspending a peer thread; resumed on drop or retry.
                if unsafe { SuspendThread(h) } == u32::MAX {
                    // SAFETY: closing handle that failed to suspend.
                    unsafe { CloseHandle(h) };
                    continue;
                }
                // SAFETY: zeroed 16-byte aligned `CONTEXT` is valid.
                let mut ctx = AlignedContext(unsafe { std::mem::zeroed() });
                ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                // SAFETY: reading control registers (`Rip`) of suspended peer thread.
                let ok = unsafe { GetThreadContext(h, &mut ctx.0) } != 0;
                handles.push(h);
                if ok {
                    let rip = ctx.0.Rip as usize;
                    if rip > entry && rip < hi {
                        conflict = true;
                        break;
                    }
                }
            }
            if !conflict {
                return Ok(Self { handles });
            }
            drop(Self { handles });
            std::thread::sleep(Duration::from_micros(50));
        }
        bail!("a live thread's RIP remained inside prologue range {entry:#x}..{hi:#x}")
    }
}

impl Drop for QuiescedThreads {
    fn drop(&mut self) {
        for &h in &self.handles {
            // SAFETY: resuming and closing threads suspended in `acquire_outside_range`.
            unsafe {
                ResumeThread(h);
                CloseHandle(h);
            }
        }
    }
}

fn valid_hook_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.eq_ignore_ascii_case("add")
        && !name.eq_ignore_ascii_case("remove")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Installs (or updates/re-enables) a `.pdata`-verified dynamic RVA hook (`R1`).
///
/// Validates:
/// 1. `is_rage_active()` and `rva` within mapped image bounds;
/// 2. `rva` equals an exact `.pdata` `BeginAddress` (`is_pdata_function_start`);
/// 3. `[rva, rva + 5)` lies inside executable `.text` (`is_executable_text_rva`);
/// 4. Prologue decodes cleanly (`>= 5` bytes, no short `rel8` branch or early terminator)
///    and relocates onto an RX trampoline page BEFORE `.text` is patched.
pub fn install_dynamic_hook(
    rva: usize,
    name: &str,
    mode: DynHookMode,
    quiesce_threads: bool,
) -> Result<usize> {
    let clean_name = name.trim();
    if !valid_hook_identifier(clean_name) {
        bail!("invalid dynamic hook name '{clean_name}'");
    }
    let Some((base, size)) = image_bounds() else {
        bail!("rage_hook is not active");
    };
    let Ok(rva_u32) = u32::try_from(rva) else {
        bail!("RVA {rva:#x} overflows u32");
    };

    // Check against built-in hooks first.
    {
        let reg = registry().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = reg.iter().find(|s| s.name.eq_ignore_ascii_case(clean_name)) {
            bail!(
                "name '{clean_name}' conflicts with built-in hook at {:#x}",
                existing.rva
            );
        }
        if let Some(existing) = reg.iter().find(|s| s.rva == rva && s.installed.load(Ordering::Relaxed)) {
            bail!(
                "RVA {rva:#x} is already hooked by built-in '{}'",
                existing.name
            );
        }
    }

    // Check existing dynamic slots: idempotent mode/re-enable if `(name, rva)` matches!
    let alloc_slot = {
        let meta = DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner());
        for (idx, item) in meta.iter().enumerate() {
            if let Some(m) = item {
                let same_name = m.name.eq_ignore_ascii_case(clean_name);
                let same_rva = m.rva == rva;
                if same_name && same_rva {
                    DYN_SLOT_MODE[idx].store(mode as u8, Ordering::Release);
                    DYN_SLOT_ENABLED[idx].store(1, Ordering::Release);
                    return Ok(idx);
                }
                if same_name {
                    bail!(
                        "dynamic hook '{clean_name}' already exists at different RVA {:#x}",
                        m.rva
                    );
                }
                if same_rva {
                    bail!(
                        "RVA {rva:#x} is already hooked by dynamic hook '{}'",
                        m.name
                    );
                }
            }
        }
        meta.iter()
            .position(Option::is_none)
            .ok_or_else(|| anyhow::anyhow!("all {MAX_DYN_HOOKS} dynamic hook slots are full"))?
    };

    let fn_entry = {
        let pdata = PDATA_TABLE.lock().unwrap_or_else(|e| e.into_inner());
        is_pdata_function_start(&pdata, rva_u32).ok_or_else(|| {
            anyhow::anyhow!("RVA {rva:#x} is not an exact .pdata function BeginAddress")
        })?
    };
    let func_len = (fn_entry.end_rva - fn_entry.begin_rva) as usize;
    if func_len < 5 {
        bail!("function at {rva:#x} is only {func_len} bytes (< 5 bytes)");
    }
    if !is_executable_text_rva(rva, 5) {
        bail!("RVA {rva:#x} lies outside executable .text section");
    }

    let entry_addr = base.checked_add(rva).ok_or_else(|| anyhow::anyhow!("entry address overflow"))?;
    let probe_len = func_len.min(32).min(size.saturating_sub(rva));
    let probe_bytes = read_safe_bytes(entry_addr, probe_len)
        .ok_or_else(|| anyhow::anyhow!("code at {rva:#x} is unreadable"))?;
    let (prologue_len, rel32_offs) = measure_prologue(&probe_bytes, 5)
        .with_context(|| format!("prologue at {rva:#x} cannot be relocated"))?;
    if !is_executable_text_rva(rva, prologue_len) {
        bail!("prologue {rva:#x}..{:#x} crosses out of .text", rva + prologue_len);
    }

    // Build RX trampoline page BEFORE touching `.text`:
    //   `page + 0x00`: `jmp qword ptr [rip + 0]; dq dyn_detour_slot::<alloc_slot>` (16B padded)
    //   `page + 0x10`: `<relocated prologue>` + `jmp qword ptr [rip + 0]; dq (entry + prologue_len)`
    let page = crate::tls::near(entry_addr, 0)?;
    let page_addr = page as usize;
    let rel_jmp = i32::try_from(page_addr as i64 - (entry_addr as i64 + 5))
        .map_err(|_| anyhow::anyhow!("trampoline {page_addr:#x} out of rel32 reach of {entry_addr:#x}"))?;

    let orig_tramp_addr = page_addr + 0x10;
    let relocated = relocate_prologue(
        &probe_bytes[..prologue_len],
        entry_addr,
        orig_tramp_addr,
        &rel32_offs,
    )?;
    let mut page_bytes = Vec::with_capacity(0x10 + relocated.len() + 14);
    page_bytes.extend([0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]);
    page_bytes.extend((dyn_slot_entry_addr(alloc_slot) as u64).to_le_bytes());
    page_bytes.extend([0xCC, 0xCC]); // pad landing stub to 0x10
    debug_assert_eq!(page_bytes.len(), 0x10);
    page_bytes.extend_from_slice(&relocated);
    page_bytes.extend([0xFF, 0x25, 0x00, 0x00, 0x00, 0x00]);
    page_bytes.extend(((entry_addr + prologue_len) as u64).to_le_bytes());
    if page_bytes.len() > 4096 {
        bail!("dynamic trampoline exceeded 4096 bytes");
    }

    // SAFETY: `page` is a fresh 4096-byte RW page allocated by `tls::near`.
    unsafe {
        std::ptr::copy_nonoverlapping(page_bytes.as_ptr(), page, page_bytes.len());
        let mut old = 0u32;
        if VirtualProtect(page.cast(), 4096, PAGE_EXECUTE_READ, &mut old) == 0 {
            bail!(
                "VirtualProtect(dyn trampoline RX) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        FlushInstructionCache(GetCurrentProcess(), page.cast(), page_bytes.len());
    }

    // Publish slot state BEFORE patching `.text` so any thread entering the detour immediately
    // sees valid `DYN_SLOT_TRAMPOLINE`, `DYN_SLOT_MODE`, and `DYN_SLOT_ENABLED`.
    let leaked_name: &'static str = Box::leak(clean_name.to_owned().into_boxed_str());
    {
        let mut meta = DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner());
        if meta[alloc_slot].is_some() {
            bail!("dynamic hook slot race on slot {alloc_slot}");
        }
        DYN_SLOT_RVA[alloc_slot].store(rva, Ordering::Relaxed);
        DYN_SLOT_TRAMPOLINE[alloc_slot].store(orig_tramp_addr, Ordering::Release);
        DYN_SLOT_MODE[alloc_slot].store(mode as u8, Ordering::Release);
        DYN_SLOT_ENABLED[alloc_slot].store(1, Ordering::Release);
        DYN_SLOT_INSTALLED[alloc_slot].store(1, Ordering::Release);
        meta[alloc_slot] = Some(DynHookMeta {
            name: leaked_name,
            rva,
            prologue_len,
        });
    }

    // Patch 5-byte `E9 <rel32>` at `entry_addr` safely (with thread quiescence when live).
    let _quiesced = if quiesce_threads {
        Some(QuiescedThreads::acquire_outside_range(entry_addr, 5)?)
    } else {
        None
    };

    let mut jmp5 = [0u8; 5];
    jmp5[0] = 0xE9;
    jmp5[1..5].copy_from_slice(&rel_jmp.to_le_bytes());

    // SAFETY: verified `.text` prologue, trampoline published, and peer threads quiesced outside `entry..entry+5`.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(entry_addr as *const c_void, 8, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            DYN_SLOT_ENABLED[alloc_slot].store(0, Ordering::Release);
            DYN_SLOT_INSTALLED[alloc_slot].store(0, Ordering::Release);
            DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner())[alloc_slot] = None;
            bail!(
                "VirtualProtect(dyn entry RWX) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        if entry_addr.is_multiple_of(8) && rva.saturating_add(8) <= size {
            let orig8 = std::ptr::read_unaligned(entry_addr as *const [u8; 8]);
            let mut patched8 = orig8;
            patched8[0..5].copy_from_slice(&jmp5);
            AtomicU64::from_ptr(entry_addr as *mut u64)
                .store(u64::from_le_bytes(patched8), Ordering::Release);
        } else {
            std::ptr::copy_nonoverlapping(jmp5.as_ptr(), entry_addr as *mut u8, 5);
        }
        VirtualProtect(entry_addr as *const c_void, 8, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), entry_addr as *const c_void, 8);
    }

    tracing::info!(
        slot = alloc_slot,
        name = leaked_name,
        rva = format_args!("{rva:#x}"),
        mode = mode.as_str(),
        prologue_len,
        trampoline = format_args!("{orig_tramp_addr:#x}"),
        "rage_hook: installed dynamic RVA hook"
    );
    Ok(alloc_slot)
}

/// Disables a dynamic (or built-in) hook atomically (`hook.remove=<name>`) so its detour
/// immediately takes the 2-instruction fast-path jump to the relocated prologue WITHOUT
/// re-patching `.text` while threads execute (`П9`).
pub fn remove_dynamic_hook(name: &str) -> bool {
    let clean = name.trim();
    let meta = DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner());
    for (idx, item) in meta.iter().enumerate() {
        if let Some(m) = item
            && m.name.eq_ignore_ascii_case(clean)
        {
            DYN_SLOT_ENABLED[idx].store(0, Ordering::Release);
            tracing::info!(
                slot = idx,
                name = m.name,
                rva = format_args!("{:#x}", m.rva),
                prologue_len = m.prologue_len,
                "rage_hook: atomically disabled dynamic hook (fast-path trampoline bypass, zero .text unpatch)"
            );
            return true;
        }
    }
    drop(meta);
    if toggle_hook(clean, false) {
        tracing::info!(hook = clean, "rage_hook: disabled built-in hook via hook.remove");
        return true;
    }
    false
}

fn parse_hook_add_spec(spec: &str) -> Result<(usize, String, DynHookMode)> {
    let parts: Vec<&str> = spec.split(':').map(str::trim).collect();
    if parts.len() != 3 {
        bail!("expected '<rva_hex>:<name>:<entry|timing|count>', got '{spec}'");
    }
    let rva = parse_rva_hex(parts[0]).ok_or_else(|| anyhow::anyhow!("invalid RVA '{}'", parts[0]))?;
    let name = parts[1].to_owned();
    if !valid_hook_identifier(&name) {
        bail!("invalid hook name '{name}'");
    }
    let mode = DynHookMode::parse(parts[2])
        .ok_or_else(|| anyhow::anyhow!("invalid hook mode '{}' (expected entry|timing|count)", parts[2]))?;
    Ok((rva, name, mode))
}

// ---------------------------------------------------------------------------
// R3: Sampling Profiler of Title Threads (`profile.sample=1` -> `ENGINE_SAMPLE`)
// ---------------------------------------------------------------------------

static SAMPLE_ENABLED: AtomicBool = AtomicBool::new(false);
static SAMPLE_INTERVAL_US: AtomicU64 = AtomicU64::new(1000);
static SAMPLE_SUSPEND_NS_THIS_FRAME: AtomicU64 = AtomicU64::new(0);
static SAMPLE_WAKE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
static LIVE_THREADS_STARTED: AtomicBool = AtomicBool::new(false);

const MIN_SAMPLE_INTERVAL_US: u64 = 250;
const MAX_SAMPLE_INTERVAL_US: u64 = 50_000;
/// Per-frame suspend wall-time budget (`0.30 ms/frame`) so `R3` never stalls gameplay.
const MAX_SUSPEND_NS_PER_FRAME: u64 = 300_000;
const MAX_SAMPLED_ACTIVE_THREADS: usize = 10;

/// Returns `true` for VIctory host/runtime/driver helper threads that `R3` must skip.
pub fn is_non_title_thread_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    lower.starts_with("victory")
        || lower.starts_with("tokio")
        || lower.starts_with("rayon")
        || lower.starts_with("dstorage ")
        || lower.starts_with("mapping ")
        || lower.starts_with("sl.")
        || lower.starts_with("nv")
        || lower.starts_with("dxgi")
        || matches!(
            lower.as_str(),
            "frame saver" | "slot check" | "pop watch" | "card accounting" | "package size"
        )
}

/// Pure formatter for `ENGINE_SAMPLE` (`R3` / `R9`): formats top-`top_n` (30 in production)
/// `(thread_label, func_rva)` hit counts plus exact `suspend_overhead_ms/frame`.
pub fn format_engine_sample(
    hits: &[((String, u32), u64)],
    rounds: u64,
    total_hits: u64,
    frames: u64,
    sample_suspend_ns: u64,
    top_n: usize,
) -> String {
    let eff_frames = frames.max(1) as f64;
    let suspend_ms_pf = (sample_suspend_ns as f64 / 1_000_000.0) / eff_frames;
    let mut sorted: Vec<&((String, u32), u64)> = hits.iter().filter(|(_, c)| *c > 0).collect();
    sorted.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.0.cmp(&b.0.0))
            .then_with(|| a.0.1.cmp(&b.0.1))
    });
    let items: Vec<String> = sorted
        .into_iter()
        .take(top_n)
        .map(|((thr, rva), count)| {
            let pct = if total_hits > 0 {
                (*count as f64 * 100.0) / (total_hits as f64)
            } else {
                0.0
            };
            format!("{thr}@+{rva:#x}={count}({pct:.1}%)")
        })
        .collect();
    let body = if items.is_empty() {
        "no_title_rip_hits".to_owned()
    } else {
        items.join(" | ")
    };
    format!(
        "rounds={rounds} | title_hits={total_hits} | frames={frames} | suspend_overhead_ms/frame={suspend_ms_pf:.3} | {body}"
    )
}

fn set_sampling_enabled(enabled: bool) {
    SAMPLE_ENABLED.store(enabled, Ordering::Release);
    if enabled && is_rage_active() {
        ensure_sampler_thread_spawned();
    }
    if let Some((lock, cvar)) = SAMPLE_WAKE.get() {
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        *g = enabled;
        cvar.notify_all();
    }
}

fn thread_cpu_100ns(handle: HANDLE) -> u64 {
    // SAFETY: zeroed is a valid `FILETIME`.
    let mut times: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    let [c, e, k, u] = &mut times;
    // SAFETY: valid thread handle and output `FILETIME` pointers.
    if unsafe { GetThreadTimes(handle, c, e, k, u) } == 0 {
        return 0;
    }
    let to_u64 = |f: &FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    to_u64(&times[2]).saturating_add(to_u64(&times[3]))
}

struct TrackedTitleThread {
    handle: HANDLE,
    label: String,
    skip: bool,
    last_cpu: u64,
}

impl Drop for TrackedTitleThread {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: handle opened by `refresh_sampled_threads`.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

fn refresh_sampled_threads(
    tracked: &mut HashMap<u32, TrackedTitleThread>,
    active_out: &mut Vec<u32>,
) {
    let current_ids = enumerate_other_thread_ids();
    tracked.retain(|tid, _| current_ids.contains(tid));

    let mut deltas: Vec<(u64, u32)> = Vec::new();
    for tid in current_ids {
        let entry = tracked.entry(tid).or_insert_with(|| {
            // SAFETY: opening peer thread in our own process.
            let h = unsafe {
                OpenThread(
                    THREAD_SUSPEND_RESUME
                        | THREAD_GET_CONTEXT
                        | THREAD_QUERY_INFORMATION
                        | THREAD_QUERY_LIMITED_INFORMATION,
                    0,
                    tid,
                )
            };
            if h.is_null() {
                return TrackedTitleThread {
                    handle: std::ptr::null_mut(),
                    label: String::new(),
                    skip: true,
                    last_cpu: 0,
                };
            }
            let raw_name = query_thread_description_by_handle(h);
            let skip = is_non_title_thread_name(&raw_name);
            let label = if raw_name.trim().is_empty() {
                format!("tid#{tid}")
            } else {
                let clean: String = raw_name
                    .trim()
                    .chars()
                    .take(18)
                    .map(|c| if c.is_ascii_whitespace() { '_' } else { c })
                    .collect();
                format!("{clean}#{tid}")
            };
            let cpu = thread_cpu_100ns(h);
            TrackedTitleThread {
                handle: h,
                label,
                skip,
                last_cpu: cpu,
            }
        });
        if entry.skip || entry.handle.is_null() {
            continue;
        }
        let now_cpu = thread_cpu_100ns(entry.handle);
        let delta = now_cpu.saturating_sub(entry.last_cpu);
        entry.last_cpu = now_cpu;
        // Include threads that used >= 0.5 ms CPU in the last 500 ms (or any CPU if none exceed).
        if delta >= 5_000 {
            deltas.push((delta, tid));
        }
    }
    deltas.sort_unstable_by(|a, b| b.cmp(a));
    *active_out = deltas
        .into_iter()
        .take(MAX_SAMPLED_ACTIVE_THREADS)
        .map(|(_, tid)| tid)
        .collect();
}

fn ensure_sampler_thread_spawned() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let wake = SAMPLE_WAKE.get_or_init(|| (Mutex::new(SAMPLE_ENABLED.load(Ordering::Acquire)), Condvar::new()));
    let _ = std::thread::Builder::new()
        .name("victory-rage-sample".into())
        .spawn(move || sampler_loop(wake));
}

fn sampler_loop(wake: &'static (Mutex<bool>, Condvar)) {
    let mut tracked: HashMap<u32, TrackedTitleThread> = HashMap::new();
    let mut active_tids: Vec<u32> = Vec::new();
    let mut hits: HashMap<(String, u32), u64> = HashMap::new();
    let mut last_refresh = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut last_report = Instant::now();
    let mut last_budget_reset = Instant::now();
    let mut window_rounds = 0u64;
    let mut window_hits = 0u64;
    let mut window_suspend_ns = 0u64;
    let mut window_start_frame = CURRENT_FRAME.load(Ordering::Relaxed);
    let mut rr_cursor = 0usize;
    // SAFETY: zeroed 16-byte aligned `CONTEXT` reused across samples with zero heap traffic.
    let mut ctx = AlignedContext(unsafe { std::mem::zeroed() });

    loop {
        if !SAMPLE_ENABLED.load(Ordering::Acquire) {
            tracked.clear();
            active_tids.clear();
            hits.clear();
            let (lock, cvar) = wake;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*g && !SAMPLE_ENABLED.load(Ordering::Acquire) {
                g = cvar.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            last_report = Instant::now();
            window_rounds = 0;
            window_hits = 0;
            window_suspend_ns = 0;
            window_start_frame = CURRENT_FRAME.load(Ordering::Relaxed);
            continue;
        }

        let tick_start = Instant::now();
        if last_budget_reset.elapsed() >= Duration::from_millis(34) {
            SAMPLE_SUSPEND_NS_THIS_FRAME.store(0, Ordering::Relaxed);
            last_budget_reset = tick_start;
        }
        if last_refresh.elapsed() >= Duration::from_millis(500) {
            refresh_sampled_threads(&mut tracked, &mut active_tids);
            last_refresh = Instant::now();
        }

        if let Some((base, size)) = image_bounds()
            && !active_tids.is_empty()
        {
            window_rounds += 1;
            let n_thr = active_tids.len();
            let mut sampled_rips: [(usize, u64); MAX_SAMPLED_ACTIVE_THREADS] =
                [(0, 0); MAX_SAMPLED_ACTIVE_THREADS];
            let mut n_sampled = 0usize;

            for k in 0..n_thr {
                if SAMPLE_SUSPEND_NS_THIS_FRAME.load(Ordering::Relaxed) >= MAX_SUSPEND_NS_PER_FRAME {
                    break;
                }
                let idx = (rr_cursor + k) % n_thr;
                let tid = active_tids[idx];
                let Some(t) = tracked.get(&tid) else {
                    continue;
                };
                if t.handle.is_null() {
                    continue;
                }
                // Zero allocations and zero locks between `SuspendThread` and `ResumeThread`!
                let t_susp = Instant::now();
                // SAFETY: suspending a verified non-self title thread handle.
                if unsafe { SuspendThread(t.handle) } == u32::MAX {
                    continue;
                }
                ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64;
                // SAFETY: reading minimal control context (`Rip`, `Rsp`) into 16B-aligned struct.
                let ok = unsafe { GetThreadContext(t.handle, &mut ctx.0) } != 0;
                let rip = if ok { ctx.0.Rip } else { 0 };
                // SAFETY: immediately resuming thread suspended above.
                unsafe { ResumeThread(t.handle) };
                let susp_ns = t_susp.elapsed().as_nanos().min(u64::MAX as u128) as u64;

                window_suspend_ns = window_suspend_ns.saturating_add(susp_ns);
                SAMPLE_SUSPEND_NS_THIS_FRAME.fetch_add(susp_ns, Ordering::Relaxed);
                if ok && n_sampled < MAX_SAMPLED_ACTIVE_THREADS {
                    sampled_rips[n_sampled] = (idx, rip);
                    n_sampled += 1;
                }
            }
            rr_cursor = rr_cursor.wrapping_add(1);

            let base_u64 = base as u64;
            let end_u64 = (base + size) as u64;
            if n_sampled > 0 {
                let pdata = PDATA_TABLE.lock().unwrap_or_else(|e| e.into_inner());
                for &(idx, rip) in &sampled_rips[..n_sampled] {
                    if rip >= base_u64 && rip < end_u64 {
                        let rva = (rip - base_u64) as u32;
                        let fn_rva = lookup_pdata_function(&pdata, rva)
                            .map_or(rva, |entry| entry.begin_rva);
                        if let Some(tid) = active_tids.get(idx)
                            && let Some(t) = tracked.get(tid)
                        {
                            *hits.entry((t.label.clone(), fn_rva)).or_insert(0) += 1;
                            window_hits += 1;
                        }
                    }
                }
            }
        }

        if last_report.elapsed() >= Duration::from_secs(5) {
            let now_frame = CURRENT_FRAME.load(Ordering::Relaxed);
            let elapsed_frames = now_frame.saturating_sub(window_start_frame).max(1);
            let vec_hits: Vec<((String, u32), u64)> = hits.drain().collect();
            let line = format_engine_sample(
                &vec_hits,
                window_rounds,
                window_hits,
                elapsed_frames,
                window_suspend_ns,
                30,
            );
            tracing::info!("ENGINE_SAMPLE: {line}");
            emit_diag_line("ENGINE_SAMPLE", line);
            last_report = Instant::now();
            window_rounds = 0;
            window_hits = 0;
            window_suspend_ns = 0;
            window_start_frame = now_frame;
        }

        let interval = Duration::from_micros(
            SAMPLE_INTERVAL_US
                .load(Ordering::Relaxed)
                .clamp(MIN_SAMPLE_INTERVAL_US, MAX_SAMPLE_INTERVAL_US),
        );
        std::thread::sleep(interval.saturating_sub(tick_start.elapsed()));
    }
}

// ---------------------------------------------------------------------------
// R5: Unlimited Named Watches + F3 Overlay Hook
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct NamedWatch {
    name: String,
    rva: usize,
    ty: ScalarType,
}

static ACTIVE_WATCHES: Mutex<Vec<NamedWatch>> = Mutex::new(Vec::new());
static HAS_ACTIVE_WATCHES: AtomicBool = AtomicBool::new(false);
static WATCH_EVERY_FRAMES: AtomicU64 = AtomicU64::new(120);
static CACHED_PANEL_WATCHES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn evaluate_watches_now() -> Vec<(String, usize, ScalarType, Option<ScalarValue>)> {
    let watches = ACTIVE_WATCHES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    watches
        .into_iter()
        .map(|w| {
            let val = read_scalar_at_rva(w.rva, w.ty);
            (w.name, w.rva, w.ty, val)
        })
        .collect()
}

fn format_watch_panel_lines(evaluated: &[(String, usize, ScalarType, Option<ScalarValue>)]) -> Vec<String> {
    evaluated
        .iter()
        .take(16)
        .map(|(name, _rva, _ty, val)| {
            let v_str = val.map_or_else(|| "NA".to_owned(), ScalarValue::format_panel);
            format!("W {name}={v_str}")
        })
        .collect()
}

fn tick_watches_on_frame_boundary(frame: u64) {
    if !HAS_ACTIVE_WATCHES.load(Ordering::Relaxed) {
        return;
    }
    let every = WATCH_EVERY_FRAMES.load(Ordering::Relaxed).max(1);
    let log_due = frame.is_multiple_of(every);
    let panel_due = frame.is_multiple_of(15) || log_due;
    if !panel_due {
        return;
    }
    let evaluated = evaluate_watches_now();
    *CACHED_PANEL_WATCHES.lock().unwrap_or_else(|e| e.into_inner()) =
        format_watch_panel_lines(&evaluated);
    if log_due && !evaluated.is_empty() {
        let summary: Vec<String> = evaluated
            .iter()
            .map(|(name, rva, ty, val)| {
                let v = val.map_or_else(|| "<unreadable>".to_owned(), ScalarValue::format_log);
                format!("{name}@{rva:#x}:{}={v}", ty.as_str())
            })
            .collect();
        tracing::info!(
            frame,
            every,
            watches = %summary.join(" | "),
            "rage_hook: periodic watch snapshot"
        );
    }
}

/// Lightweight callback wired into `victory_gpu::use_rage_watches_hook` for the F3 panel.
/// Returns immediately with an empty `Vec` when no watches are active.
pub fn active_watch_lines() -> Vec<String> {
    if !HAS_ACTIVE_WATCHES.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let cached = CACHED_PANEL_WATCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if !cached.is_empty() || !is_rage_active() {
        return cached;
    }
    let evaluated = evaluate_watches_now();
    let lines = format_watch_panel_lines(&evaluated);
    *CACHED_PANEL_WATCHES.lock().unwrap_or_else(|e| e.into_inner()) = lines.clone();
    lines
}

// ---------------------------------------------------------------------------
// R6: Pointer Chains (`follow.<name>`) & External `structs.txt` Decoder
// ---------------------------------------------------------------------------

/// Field type inside an external `structs.txt` struct definition (`R6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructFieldType {
    Scalar(ScalarType),
    Ptr,
    Hex(usize),
}

impl StructFieldType {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.eq_ignore_ascii_case("ptr") || s.eq_ignore_ascii_case("usize") {
            return Some(Self::Ptr);
        }
        if let Some(len_s) = s.strip_prefix("hex:").or_else(|| s.strip_prefix("HEX:")) {
            let len = parse_u64_auto(len_s).and_then(|n| usize::try_from(n).ok())?;
            return (1..=4096).contains(&len).then_some(Self::Hex(len));
        }
        ScalarType::parse(s).map(Self::Scalar)
    }
}

/// Single field in a [`StructDef`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructField {
    pub offset: usize,
    pub name: String,
    pub ty: StructFieldType,
}

/// Parsed struct layout from `structs.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<StructField>,
}

/// Ensures `path` is strictly outside any VIctory repository / worktree (`.victory-root`).
pub fn ensure_research_path_safe(path: &Path) -> Result<()> {
    victory_core::ensure_outside_repo(path)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    for anc in path.ancestors() {
        if anc.join(victory_core::policy::ROOT_MARKER).exists() {
            bail!(
                "refusing research path {} inside repository root {}",
                path.display(),
                anc.display()
            );
        }
    }
    Ok(())
}

fn structs_file_path() -> PathBuf {
    if let Ok(p) = std::env::var("VICTORY_RAGE_STRUCTS_FILE")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p.trim());
    }
    Path::new(DEFAULT_RESEARCH_DIR).join("structs.txt")
}

/// Pure parser for `structs.txt` (`R6` / `R9`), supporting both `struct Foo { +0x00 bar: f32, ... }`
/// and `<StructName> <+0xOff> <field_name> <type>`.
pub fn parse_structs_text(contents: &str) -> Result<HashMap<String, StructDef>> {
    let mut map: HashMap<String, StructDef> = HashMap::new();
    let mut current_block: Option<String> = None;

    for (line_idx, raw_line) in contents.lines().enumerate() {
        let line_no = line_idx + 1;
        let without_comment = raw_line
            .split('#')
            .next()
            .unwrap_or("")
            .split("//")
            .next()
            .unwrap_or("")
            .trim();
        if without_comment.is_empty() {
            continue;
        }

        if let Some(ref struct_name) = current_block.clone() {
            let mut rest = without_comment;
            if let Some(before_close) = rest.strip_suffix('}') {
                rest = before_close.trim();
                current_block = None;
            }
            if !rest.is_empty() {
                parse_block_fields_segment(struct_name, rest, line_no, &mut map)?;
            }
            continue;
        }

        if let Some(after_kw) = without_comment.strip_prefix("struct ") {
            let after_kw = after_kw.trim();
            let Some((name_part, body_part)) = after_kw.split_once('{') else {
                bail!("line {line_no}: expected '{{' after struct name");
            };
            let sname = name_part.trim().to_owned();
            if sname.is_empty() {
                bail!("line {line_no}: empty struct name");
            }
            map.entry(sname.clone()).or_insert_with(|| StructDef {
                name: sname.clone(),
                fields: Vec::new(),
            });
            let body = body_part.trim();
            if let Some(inline_body) = body.strip_suffix('}') {
                if !inline_body.trim().is_empty() {
                    parse_block_fields_segment(&sname, inline_body.trim(), line_no, &mut map)?;
                }
            } else {
                if !body.is_empty() {
                    parse_block_fields_segment(&sname, body, line_no, &mut map)?;
                }
                current_block = Some(sname);
            }
            continue;
        }

        // Line format: `<StructName> <+0xOff> <field_name> <type>`
        let cols: Vec<&str> = without_comment.split_whitespace().collect();
        if cols.len() == 4 {
            let sname = cols[0].to_owned();
            let off_i = parse_signed_offset(cols[1])
                .ok_or_else(|| anyhow::anyhow!("line {line_no}: invalid field offset '{}'", cols[1]))?;
            let offset = usize::try_from(off_i)
                .map_err(|_| anyhow::anyhow!("line {line_no}: negative struct field offset"))?;
            let fname = cols[2].trim_end_matches(':').to_owned();
            let ftype = StructFieldType::parse(cols[3].trim_end_matches(','))
                .ok_or_else(|| anyhow::anyhow!("line {line_no}: invalid field type '{}'", cols[3]))?;
            let def = map.entry(sname.clone()).or_insert_with(|| StructDef {
                name: sname,
                fields: Vec::new(),
            });
            def.fields.push(StructField {
                offset,
                name: fname,
                ty: ftype,
            });
            continue;
        }

        bail!("line {line_no}: unrecognized structs.txt syntax '{without_comment}'");
    }

    if let Some(unclosed) = current_block {
        bail!("unclosed struct block '{unclosed}'");
    }
    for def in map.values_mut() {
        def.fields.sort_by_key(|f| f.offset);
    }
    Ok(map)
}

fn parse_block_fields_segment(
    struct_name: &str,
    segment: &str,
    line_no: usize,
    map: &mut HashMap<String, StructDef>,
) -> Result<()> {
    for item in segment.split([',', ';']) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        // Expected: `+0x00 bar: f32` or `+0x00 bar f32`
        let (off_tok, rest) = item
            .split_once(char::is_whitespace)
            .ok_or_else(|| anyhow::anyhow!("line {line_no}: malformed struct field '{item}'"))?;
        let off_i = parse_signed_offset(off_tok)
            .ok_or_else(|| anyhow::anyhow!("line {line_no}: invalid field offset '{off_tok}'"))?;
        let offset = usize::try_from(off_i)
            .map_err(|_| anyhow::anyhow!("line {line_no}: negative field offset"))?;
        let (fname, ftype_s) = if let Some((n, t)) = rest.split_once(':') {
            let n_trim = n.trim();
            if n_trim.contains(char::is_whitespace) {
                // e.g. `raw_tag hex:16` where `:` belongs to `hex:16`
                let (n2, t2) = rest
                    .trim()
                    .split_once(char::is_whitespace)
                    .ok_or_else(|| anyhow::anyhow!("line {line_no}: malformed field '{rest}'"))?;
                (n2.trim(), t2.trim())
            } else {
                (n_trim, t.trim())
            }
        } else {
            rest.trim()
                .split_once(char::is_whitespace)
                .map(|(n, t)| (n.trim(), t.trim()))
                .ok_or_else(|| anyhow::anyhow!("line {line_no}: expected '<field>: <type>' in '{item}'"))?
        };
        let ty = StructFieldType::parse(ftype_s)
            .ok_or_else(|| anyhow::anyhow!("line {line_no}: invalid field type '{ftype_s}'"))?;
        let def = map.entry(struct_name.to_owned()).or_insert_with(|| StructDef {
            name: struct_name.to_owned(),
            fields: Vec::new(),
        });
        def.fields.push(StructField {
            offset,
            name: fname.to_owned(),
            ty,
        });
    }
    Ok(())
}

fn load_external_structs() -> Result<HashMap<String, StructDef>> {
    let path = structs_file_path();
    ensure_research_path_safe(&path)?;
    if !path.exists() {
        return Ok(HashMap::new());
    }
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("reading {}", path.display()))?;
    parse_structs_text(&text)
}

/// Terminal readout mode at the end of a `follow.<name>` pointer chain (`R6`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowTerminal {
    Scalar(ScalarType),
    Ptr,
    Hex(usize),
    Struct(String),
}

/// Parsed `follow.<name>=<rva>:+0xOff1:+0xOff2:...:<terminal>` specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowSpec {
    pub rva: usize,
    pub offsets: Vec<isize>,
    pub terminal: FollowTerminal,
}

fn parse_signed_offset(s: &str) -> Option<isize> {
    let t = s.trim();
    if let Some(pos) = t.strip_prefix('+') {
        let mag = parse_u64_auto(pos)?;
        isize::try_from(mag).ok()
    } else if let Some(neg) = t.strip_prefix('-') {
        let mag = parse_u64_auto(neg)?;
        let i = i64::try_from(mag).ok()?.checked_neg()?;
        isize::try_from(i).ok()
    } else {
        let mag = parse_u64_auto(t)?;
        isize::try_from(mag).ok()
    }
}

/// Parses `<rva>:+0xOff1:+0xOff2:...:<type|hex:len|struct:StructName>`.
pub fn parse_follow_spec(spec: &str) -> Result<FollowSpec> {
    let parts: Vec<&str> = spec.split(':').map(str::trim).collect();
    if parts.len() < 2 {
        bail!("follow spec '{spec}' needs at least '<rva>:<type>'");
    }
    let rva = parse_rva_hex(parts[0])
        .ok_or_else(|| anyhow::anyhow!("invalid RVA '{}' in follow spec", parts[0]))?;

    let (mid_end, terminal) = if parts.len() >= 3 && parts[parts.len() - 2].eq_ignore_ascii_case("hex") {
        let len = parse_u64_auto(parts[parts.len() - 1])
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| (1..=4096).contains(&n))
            .ok_or_else(|| anyhow::anyhow!("invalid hex length '{}'", parts[parts.len() - 1]))?;
        (parts.len() - 2, FollowTerminal::Hex(len))
    } else if parts.len() >= 3 && parts[parts.len() - 2].eq_ignore_ascii_case("struct") {
        let sname = parts[parts.len() - 1];
        if sname.is_empty() {
            bail!("empty struct name in follow spec '{spec}'");
        }
        (parts.len() - 2, FollowTerminal::Struct(sname.to_owned()))
    } else {
        let last = parts[parts.len() - 1];
        let term = if last.eq_ignore_ascii_case("ptr") {
            FollowTerminal::Ptr
        } else if let Some(ty) = ScalarType::parse(last) {
            FollowTerminal::Scalar(ty)
        } else {
            bail!("unrecognized terminal '{last}' in follow spec '{spec}'");
        };
        (parts.len() - 1, term)
    };

    let mut offsets = Vec::with_capacity(mid_end.saturating_sub(1));
    for tok in &parts[1..mid_end] {
        let off = parse_signed_offset(tok)
            .ok_or_else(|| anyhow::anyhow!("invalid pointer offset '{tok}' in '{spec}'"))?;
        offsets.push(off);
    }
    Ok(FollowSpec {
        rva,
        offsets,
        terminal,
    })
}

fn read_safe_u64_ptr(addr: usize) -> Result<usize> {
    let bytes = read_safe_bytes(addr, 8)
        .ok_or_else(|| anyhow::anyhow!("unreadable pointer slot at {addr:#x} (VirtualQuery rejected)"))?;
    let val = u64::from_le_bytes(bytes.try_into().unwrap()) as usize;
    if val == 0 {
        bail!("null pointer (0x0) dereferenced at {addr:#x}");
    }
    if val < 0x10000 {
        bail!("invalid low pointer ({val:#x}) dereferenced at {addr:#x}");
    }
    Ok(val)
}

/// Evaluates a multi-level pointer chain starting at `root_ptr_addr` (`image_base + rva`),
/// validating every pointer dereference and terminal field read with `VirtualQuery` (`R6` / `R9`).
pub fn evaluate_follow_chain(
    root_ptr_addr: usize,
    offsets: &[isize],
    terminal: &FollowTerminal,
    structs: &HashMap<String, StructDef>,
) -> Result<String> {
    let mut cur = read_safe_u64_ptr(root_ptr_addr)
        .with_context(|| format!("step 0 @ root {root_ptr_addr:#x}"))?;

    if !offsets.is_empty() {
        for (step, &off) in offsets[..offsets.len() - 1].iter().enumerate() {
            let next_slot = cur
                .checked_add_signed(off)
                .ok_or_else(|| anyhow::anyhow!("pointer arithmetic overflow at step {}", step + 1))?;
            cur = read_safe_u64_ptr(next_slot)
                .with_context(|| format!("step {} @ ({cur:#x} + {off:#x})", step + 1))?;
        }
        let last_off = *offsets.last().unwrap();
        cur = cur
            .checked_add_signed(last_off)
            .ok_or_else(|| anyhow::anyhow!("final offset overflow ({cur:#x} + {last_off:#x})"))?;
    }

    match terminal {
        FollowTerminal::Scalar(ty) => {
            let bytes = read_safe_bytes(cur, ty.size())
                .ok_or_else(|| anyhow::anyhow!("terminal {} at {cur:#x} unreadable", ty.as_str()))?;
            let val = ScalarValue::from_le_slice(*ty, &bytes)
                .ok_or_else(|| anyhow::anyhow!("failed decoding {}", ty.as_str()))?;
            Ok(format!("@{cur:#x} ({}) = {}", ty.as_str(), val.format_log()))
        }
        FollowTerminal::Ptr => {
            let bytes = read_safe_bytes(cur, 8)
                .ok_or_else(|| anyhow::anyhow!("terminal ptr at {cur:#x} unreadable"))?;
            let p = u64::from_le_bytes(bytes.try_into().unwrap());
            Ok(format!("@{cur:#x} (ptr) = {p:#x}"))
        }
        FollowTerminal::Hex(len) => {
            let bytes = read_safe_bytes(cur, *len)
                .ok_or_else(|| anyhow::anyhow!("terminal hex:{len} at {cur:#x} unreadable"))?;
            Ok(format!("@{cur:#x} [hex:{len}] {}", format_hex_ascii(&bytes)))
        }
        FollowTerminal::Struct(sname) => {
            let def = structs
                .get(sname)
                .or_else(|| {
                    structs
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(sname))
                        .map(|(_, v)| v)
                })
                .ok_or_else(|| anyhow::anyhow!("struct '{sname}' not found in structs.txt"))?;
            let mut rendered = Vec::with_capacity(def.fields.len());
            for f in &def.fields {
                let faddr = cur
                    .checked_add(f.offset)
                    .ok_or_else(|| anyhow::anyhow!("field '{}' offset overflow", f.name))?;
                let val_str = match f.ty {
                    StructFieldType::Scalar(ty) => match read_safe_bytes(faddr, ty.size())
                        .and_then(|b| ScalarValue::from_le_slice(ty, &b))
                    {
                        Some(v) => v.format_log(),
                        None => "<unreadable>".to_owned(),
                    },
                    StructFieldType::Ptr => match read_safe_bytes(faddr, 8) {
                        Some(b) => format!("{:#x}", u64::from_le_bytes(b.try_into().unwrap())),
                        None => "<unreadable>".to_owned(),
                    },
                    StructFieldType::Hex(len) => match read_safe_bytes(faddr, len) {
                        Some(b) => format_hex_ascii(&b),
                        None => "<unreadable>".to_owned(),
                    },
                };
                rendered.push(format!("{} (+{:#x}): {}", f.name, f.offset, val_str));
            }
            Ok(format!(
                "@{cur:#x} struct {} {{ {} }}",
                def.name,
                rendered.join(", ")
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// R7: `.data` / `.bss` Memory Snapshots & Diffs (`snapshot=<name>`, `diff=<a>:<b>`)
// ---------------------------------------------------------------------------

const SNAPSHOT_MAGIC: &[u8; 4] = b"RGS1";
const SNAPSHOT_VERSION: u32 = 1;
const MAX_DIFF_REPORT_LINES: usize = 200;

/// Decoded `.data` + `.bss` snapshot (`R7` / `R9`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotData {
    pub image_size: usize,
    pub segments: Vec<(usize, Vec<u8>)>,
}

/// One changed 4-byte RVA slot between two snapshots (`R7`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiffEntry {
    pub rva: usize,
    pub old_u32: u32,
    pub new_u32: u32,
    pub old_f32: f32,
    pub new_f32: f32,
}

/// Summary and bounded entry list produced by [`diff_snapshots`].
#[derive(Debug, Clone)]
pub struct SnapshotDiffReport {
    pub total_changed: usize,
    pub entries: Vec<DiffEntry>,
}

/// Encodes `.data`/`.bss` `(start_rva, bytes)` segments into a self-describing `RGS1` blob.
pub fn encode_snapshot(image_size: usize, segments: &[(usize, &[u8])]) -> Vec<u8> {
    let payload_bytes: usize = segments.iter().map(|(_, b)| 16 + b.len()).sum();
    let mut out = Vec::with_capacity(24 + payload_bytes);
    out.extend_from_slice(SNAPSHOT_MAGIC);
    out.extend_from_slice(&SNAPSHOT_VERSION.to_le_bytes());
    out.extend_from_slice(&(image_size as u64).to_le_bytes());
    out.extend_from_slice(&(segments.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for &(start_rva, bytes) in segments {
        out.extend_from_slice(&(start_rva as u64).to_le_bytes());
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    }
    out
}

/// Decodes a saved `RGS1` snapshot blob.
pub fn decode_snapshot(blob: &[u8]) -> Result<SnapshotData> {
    if blob.len() < 24 || &blob[0..4] != SNAPSHOT_MAGIC {
        bail!("invalid snapshot magic (expected RGS1)");
    }
    let version = u32::from_le_bytes(blob[4..8].try_into().unwrap());
    if version != SNAPSHOT_VERSION {
        bail!("unsupported snapshot version {version}");
    }
    let image_size = u64::from_le_bytes(blob[8..16].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(blob[16..20].try_into().unwrap()) as usize;
    if count > 64 {
        bail!("excessive snapshot segment count {count}");
    }
    let mut pos = 24usize;
    let mut segments = Vec::with_capacity(count);
    for _ in 0..count {
        if pos.saturating_add(16) > blob.len() {
            bail!("truncated snapshot segment header");
        }
        let start_rva = u64::from_le_bytes(blob[pos..pos + 8].try_into().unwrap()) as usize;
        let len = u64::from_le_bytes(blob[pos + 8..pos + 16].try_into().unwrap()) as usize;
        pos += 16;
        let end = pos
            .checked_add(len)
            .ok_or_else(|| anyhow::anyhow!("snapshot segment overflow"))?;
        if end > blob.len() {
            bail!("truncated snapshot segment data");
        }
        segments.push((start_rva, blob[pos..end].to_vec()));
        pos = end;
    }
    Ok(SnapshotData {
        image_size,
        segments,
    })
}

/// Compares two decoded snapshots across matching `(start_rva, len)` segments in 4-byte steps,
/// returning total changed RVAs and up to `max_entries` detailed `u32`/`f32` transitions.
pub fn diff_snapshots(
    a: &SnapshotData,
    b: &SnapshotData,
    max_entries: usize,
) -> Result<SnapshotDiffReport> {
    if a.image_size != b.image_size || a.segments.len() != b.segments.len() {
        bail!(
            "snapshot layout mismatch (image_size {:#x} vs {:#x}, segments {} vs {})",
            a.image_size,
            b.image_size,
            a.segments.len(),
            b.segments.len()
        );
    }
    let mut total_changed = 0usize;
    let mut entries = Vec::with_capacity(max_entries.min(256));

    for ((rva_a, bytes_a), (rva_b, bytes_b)) in a.segments.iter().zip(&b.segments) {
        if rva_a != rva_b || bytes_a.len() != bytes_b.len() {
            bail!("snapshot segment mismatch at {rva_a:#x} vs {rva_b:#x}");
        }
        let words = bytes_a.len() / 4;
        for w in 0..words {
            let off = w * 4;
            let ua = u32::from_le_bytes(bytes_a[off..off + 4].try_into().unwrap());
            let ub = u32::from_le_bytes(bytes_b[off..off + 4].try_into().unwrap());
            if ua != ub {
                total_changed += 1;
                if entries.len() < max_entries {
                    entries.push(DiffEntry {
                        rva: rva_a + off,
                        old_u32: ua,
                        new_u32: ub,
                        old_f32: f32::from_bits(ua),
                        new_f32: f32::from_bits(ub),
                    });
                }
            }
        }
        let rem_off = words * 4;
        if rem_off < bytes_a.len() && bytes_a[rem_off..] != bytes_b[rem_off..] {
            total_changed += 1;
            if entries.len() < max_entries {
                let mut pad_a = [0u8; 4];
                let mut pad_b = [0u8; 4];
                let rem = bytes_a.len() - rem_off;
                pad_a[..rem].copy_from_slice(&bytes_a[rem_off..]);
                pad_b[..rem].copy_from_slice(&bytes_b[rem_off..]);
                let ua = u32::from_le_bytes(pad_a);
                let ub = u32::from_le_bytes(pad_b);
                entries.push(DiffEntry {
                    rva: rva_a + rem_off,
                    old_u32: ua,
                    new_u32: ub,
                    old_f32: f32::from_bits(ua),
                    new_f32: f32::from_bits(ub),
                });
            }
        }
    }

    Ok(SnapshotDiffReport {
        total_changed,
        entries,
    })
}

fn snapshots_dir_path() -> PathBuf {
    if let Ok(p) = std::env::var("VICTORY_RAGE_SNAPSHOT_DIR")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p.trim());
    }
    Path::new(DEFAULT_RESEARCH_DIR).join("snapshots")
}

fn validate_snapshot_name(name: &str) -> Result<&str> {
    let s = name.trim();
    if s.is_empty() || s.len() > 64 {
        bail!("invalid snapshot name '{s}'");
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        bail!("snapshot name '{s}' must contain only [a-zA-Z0-9_-]");
    }
    Ok(s)
}

/// Saves a `.data` + `.bss` snapshot to `<dir>\<name>.bin` after verifying `<dir>` lies
/// strictly outside `.victory-root` (`П1`).
pub fn save_snapshot_to_dir(
    dir: &Path,
    name: &str,
    image_size: usize,
    segments: &[(usize, &[u8])],
) -> Result<PathBuf> {
    let clean = validate_snapshot_name(name)?;
    let path = dir.join(format!("{clean}.bin"));
    ensure_research_path_safe(&path)?;
    std::fs::create_dir_all(dir)
        .with_context(|| format!("creating snapshot dir {}", dir.display()))?;
    let encoded = encode_snapshot(image_size, segments);
    std::fs::write(&path, &encoded)
        .with_context(|| format!("writing snapshot {}", path.display()))?;
    Ok(path)
}

/// Compares `<dir>\<a>.bin` and `<dir>\<b>.bin` after verifying both lie outside `.victory-root`.
pub fn diff_snapshots_in_dir(
    dir: &Path,
    a_name: &str,
    b_name: &str,
    max_entries: usize,
) -> Result<SnapshotDiffReport> {
    let ca = validate_snapshot_name(a_name)?;
    let cb = validate_snapshot_name(b_name)?;
    let path_a = dir.join(format!("{ca}.bin"));
    let path_b = dir.join(format!("{cb}.bin"));
    ensure_research_path_safe(&path_a)?;
    ensure_research_path_safe(&path_b)?;
    let raw_a = std::fs::read(&path_a)
        .with_context(|| format!("reading snapshot {}", path_a.display()))?;
    let raw_b = std::fs::read(&path_b)
        .with_context(|| format!("reading snapshot {}", path_b.display()))?;
    let snap_a = decode_snapshot(&raw_a)?;
    let snap_b = decode_snapshot(&raw_b)?;
    diff_snapshots(&snap_a, &snap_b, max_entries)
}

fn capture_live_snapshot(name: &str) -> Result<PathBuf> {
    let (base, size) = image_bounds().ok_or_else(|| anyhow::anyhow!("rage_hook is not active"))?;
    let ranges = WRITABLE_DATA_RANGES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if ranges.is_empty() {
        bail!("no writable .data/.bss ranges registered");
    }
    let mut owned_segments: Vec<(usize, Vec<u8>)> = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        let len = hi.saturating_sub(lo);
        let bytes = read_safe_region(base + lo, len)
            .ok_or_else(|| anyhow::anyhow!(".data/.bss range {lo:#x}..{hi:#x} unreadable"))?;
        owned_segments.push((lo, bytes));
    }
    let refs: Vec<(usize, &[u8])> = owned_segments.iter().map(|(lo, b)| (*lo, b.as_slice())).collect();
    save_snapshot_to_dir(&snapshots_dir_path(), name, size, &refs)
}

// ---------------------------------------------------------------------------
// Built-in Hook #1: `world_lod_tick` (`sub_144FD0680`, sampled <3 ns overhead)
// ---------------------------------------------------------------------------

static WORLD_LOD_HOOK: HookSlot =
    HookSlot::new("world_lod_tick", sdk::FN_WORLD_LOD_UPDATE, HookKind::Entry, true);

/// Stock `[LOD0, LOD1, LOD2, cat1]` captured before any live scaling.
static STOCK_WORLD_LOD_TABLE: OnceLock<[f32; 4]> = OnceLock::new();
/// Desired live multiplier (`1.0` = stock; bit-cast f32).
static WORLD_LOD_MULT_BITS: AtomicU64 = AtomicU64::new(0x3f80_0000);
/// Last applied multiplier bits so we only write at `Present` when the value changes.
static WORLD_LOD_APPLIED_BITS: AtomicU64 = AtomicU64::new(0x3f80_0000);

fn apply_world_lod_mult_on_boundary(frame: u64) {
    let want_bits = WORLD_LOD_MULT_BITS.load(Ordering::Relaxed);
    if want_bits == WORLD_LOD_APPLIED_BITS.load(Ordering::Relaxed) {
        return;
    }
    if let Some(stock) = STOCK_WORLD_LOD_TABLE.get() {
        let mult = f32::from_bits(want_bits as u32).clamp(0.25, 2.0);
        let scaled = [stock[0] * mult, stock[1] * mult, stock[2] * mult, stock[3]];
        // SAFETY: `WORLD_LOD_TABLE` is verified `[f32; 4]` in `.data` of RAGE 9 `1.0.2.1`.
        let old = unsafe { read_global::<[f32; 4]>(sdk::WORLD_LOD_TABLE) };
        // SAFETY: atomic 4-lane `AtomicU32` store inside `.data` on the frame boundary.
        if unsafe { write_f32x4_atomic(sdk::WORLD_LOD_TABLE, scaled) } {
            WORLD_LOD_APPLIED_BITS.store(want_bits, Ordering::Relaxed);
            tracing::info!(
                frame,
                rva = format_args!("{:#x}", sdk::WORLD_LOD_TABLE),
                mult,
                old = ?old,
                new = ?scaled,
                "rage_hook: frame-boundary updated live WORLD_LOD_TABLE"
            );
        }
    }
}

unsafe extern "C" fn on_world_lod_tick(regs: *mut Regs) {
    if trace_stream_enabled() {
        // SAFETY: plain TEB read on current thread.
        let tid = unsafe { GetCurrentThreadId() };
        MAIN_WORLD_TID.store(tid, Ordering::Relaxed);
        LAST_FROZEN_NOW_BUCKET.store(0, Ordering::Relaxed);
        let now_ms = trace_mono_ms();
        let prev_ms = LAST_WORLD_LOD_TICK_MS.swap(now_ms, Ordering::AcqRel);
        let presents = PRESENT_FRAMES_DURING_GAP.swap(0, Ordering::AcqRel);
        if prev_ms != 0 {
            let gap_ms = now_ms.saturating_sub(prev_ms);
            if gap_ms >= 200 && presents >= 2 {
                // SAFETY: valid saved register frame from thunk.
                let ret_va = unsafe { (*regs).ret };
                let (fn_rva, caller_rva) = resolve_va_to_rvas(ret_va);
                emit_stream_freeze(StreamFreezeEvent {
                    kind: "WORLD_SIM_FREEZE",
                    wait_ms: gap_ms as f64,
                    tid,
                    fn_rva: if fn_rva != 0 {
                        fn_rva
                    } else {
                        sdk::FN_WORLD_LOD_UPDATE as u32
                    },
                    caller_rva,
                    present_frames: presents,
                });
            }
        }
    }
    let active = WORLD_LOD_HOOK.is_enabled();
    if !active {
        WORLD_LOD_HOOK.record_call(false, None);
        return;
    }
    let prev = WORLD_LOD_HOOK.calls.load(Ordering::Relaxed);
    let sample = (prev & 63) == 0;
    let t0 = sample.then(Instant::now);
    let elapsed_ns = t0.map(|t| t.elapsed().as_nanos().min(u64::MAX as u128) as u64);
    if let Some(ns) = elapsed_ns {
        // SAFETY: valid saved register frame from thunk.
        let ret_va = unsafe { (*regs).ret };
        record_profile_timing(0, ret_va, ns);
    }
    WORLD_LOD_HOOK.record_call(true, elapsed_ns);
}

// ---------------------------------------------------------------------------
// Built-in Hook #2: `shadow_res_query` (`sub_141CE8BB0`, Entry + ReturnAfter)
// ---------------------------------------------------------------------------

static SHADOW_RES_HOOK: HookSlot =
    HookSlot::new("shadow_res_query", sdk::FN_GET_SHADOW_RES, HookKind::EntryWithReturn, true);
static SHADOW_RES_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static SHADOW_RES_OVERRIDE: AtomicU32 = AtomicU32::new(0);
static LAST_SHADOW_RES: AtomicU32 = AtomicU32::new(0);
static LAST_SECONDARY_SHADOW_RES: AtomicU32 = AtomicU32::new(0);

std::thread_local! {
    static SHADOW_RET_STACK: RefCell<Vec<(u64, usize, bool, Instant)>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "C" fn on_shadow_res_before(regs: *mut Regs) {
    if !SHADOW_RES_HOOK.is_enabled() {
        SHADOW_RES_HOOK.record_call(false, None);
        return;
    }
    let stub = SHADOW_RES_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        SHADOW_RES_HOOK.record_call(true, None);
        return;
    }
    // SAFETY: valid saved register frame from thunk; `rcx` is `u32[2]* out_dims`, `r8b` is `half_flag`.
    let r = unsafe { &mut *regs };
    let half_flag = (r.r8 & 0xff) != 0;
    SHADOW_RET_STACK.with(|s| {
        s.borrow_mut()
            .push((r.ret, r.rcx as usize, half_flag, Instant::now()))
    });
    r.ret = stub as u64;
}

unsafe extern "C" fn on_shadow_res_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    let popped = SHADOW_RET_STACK.with(|s| s.borrow_mut().pop());
    let (orig_ret, out_ptr, half_flag, elapsed_ns) = match popped {
        Some((ret, out_rcx, half, t0)) => (ret, out_rcx, half, Some(t0.elapsed().as_nanos() as u64)),
        None => (0, 0, false, None),
    };
    // SAFETY: valid stack slots prepared by `build_return_stub`, and `out_ptr` (`rcx`)
    // was just written by `sub_141CE8BB0` (`mov [rcx], esi; shl esi, 2; mov [rcx+4], esi`).
    unsafe {
        *ret_slot = orig_ret;
        let orig_res = if out_ptr > 0x10000 && (out_ptr & 0x3) == 0 {
            *(out_ptr as *const u32)
        } else {
            (*rax_ptr) as u32
        };
        if half_flag {
            LAST_SECONDARY_SHADOW_RES.store(orig_res, Ordering::Relaxed);
        } else {
            LAST_SHADOW_RES.store(orig_res, Ordering::Relaxed);
        }
        let ov = SHADOW_RES_OVERRIDE.load(Ordering::Relaxed);
        if ov != 0 && SHADOW_RES_HOOK.is_enabled() {
            let eff_ov = shadow_override_for_call(ov, half_flag);
            if out_ptr > 0x10000 && (out_ptr & 0x3) == 0 {
                *(out_ptr as *mut u32) = eff_ov;
                *((out_ptr + 4) as *mut u32) = eff_ov.saturating_mul(4);
            } else {
                *rax_ptr = u64::from(eff_ov);
            }
        }
    }
    SHADOW_RES_HOOK.record_call(true, elapsed_ns);
    if let Some(ns) = elapsed_ns {
        record_profile_timing(1, orig_ret, ns);
    }
}

// ---------------------------------------------------------------------------
// Hot-Control Configuration Parser (`rage-hooks.txt`, R1–R7)
// ---------------------------------------------------------------------------

fn hot_file_path() -> PathBuf {
    if let Ok(p) = std::env::var("VICTORY_RAGE_HOOKS_FILE")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p.trim());
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("rage-hooks.txt")))
        .unwrap_or_else(|| PathBuf::from("rage-hooks.txt"))
}

/// Per-setting hot-config override flags so diagnostic directives (`peek`, `hexdump`,
/// `follow`, `watch`, `snapshot`, `diff`, `hook.*`, `profile.*`) never lock out env/F1
/// globals, and removing a key from `rage-hooks.txt` restores env/F1 enforcement.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotOverrides {
    pub lod_scale: bool,
    pub small_cull: bool,
    pub vehicle_lod_bias: bool,
    pub shadow_cascades: bool,
    pub sr_fallback: bool,
}

fn strip_optional_tag<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(prefix)?;
    Some(rest.split_once('.').map_or(rest, |(head, _)| head))
}

fn matches_key_or_tagged(key: &str, base: &str) -> bool {
    key == base || key.strip_prefix(base).is_some_and(|r| r.starts_with('.'))
}

fn apply_hot_config_inner(contents: &str, quiesce_threads: bool) -> (usize, HotOverrides) {
    let mut entries: Vec<(String, String)> = Vec::new();
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            entries.push((k.trim().to_ascii_lowercase(), v.trim().to_owned()));
        }
    }
    let mut applied = 0usize;
    let mut overrides = HotOverrides::default();
    let builder_on = rt_structures_needed();

    let mut new_watches: Vec<NamedWatch> = Vec::new();
    let mut new_watch_every: u64 = 120;
    let mut structs_cache: Option<HashMap<String, StructDef>> = None;

    for (k, v) in &entries {
        // R1: `hook.add=<rva_hex>:<name>:<entry|timing|count>` (multiple allowed!)
        if matches_key_or_tagged(k, "hook.add") {
            match parse_hook_add_spec(v)
                .and_then(|(rva, name, mode)| install_dynamic_hook(rva, &name, mode, quiesce_threads))
            {
                Ok(_) => applied += 1,
                Err(e) => tracing::warn!(spec = %v, error = %e, "rage_hook: refused hook.add"),
            }
            continue;
        }
        // R1: `hook.remove=<name>` (atomic fast-path bypass, zero live `.text` unpatching!)
        if matches_key_or_tagged(k, "hook.remove") {
            if remove_dynamic_hook(v) {
                applied += 1;
            } else {
                tracing::warn!(name = %v, "rage_hook: hook.remove found no installed hook with that name");
            }
            continue;
        }
        if let Some(hook_name) = k.strip_prefix("hook.") {
            let on = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes");
            if toggle_hook(hook_name, on) {
                applied += 1;
                tracing::info!(hook = hook_name, enabled = on, "rage_hook: live toggled hook");
            }
            continue;
        }

        // R3: `profile.sample=0|1` & `profile.interval_us=<250..50000>`
        if k == "profile.sample" {
            let on = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on" | "yes");
            set_sampling_enabled(on);
            applied += 1;
            tracing::info!(sample = on, "rage_hook: updated profile.sample");
            continue;
        }
        if k == "profile.interval_us" {
            if let Some(us) = parse_u64_auto(v)
                && (MIN_SAMPLE_INTERVAL_US..=MAX_SAMPLE_INTERVAL_US).contains(&us)
            {
                SAMPLE_INTERVAL_US.store(us, Ordering::Relaxed);
                applied += 1;
                tracing::info!(interval_us = us, "rage_hook: updated profile.interval_us");
            } else {
                tracing::warn!(
                    value = %v,
                    min = MIN_SAMPLE_INTERVAL_US,
                    max = MAX_SAMPLE_INTERVAL_US,
                    "rage_hook: invalid profile.interval_us"
                );
            }
            continue;
        }

        // R5: `watch.every=<N>` & `watch.<name>=<rva>:<u8|u16|u32|u64|i32|f32|f64>`
        if k == "watch.every" {
            if let Some(n) = parse_u64_auto(v).filter(|&n| n >= 1) {
                new_watch_every = n;
                applied += 1;
            } else {
                tracing::warn!(value = %v, "rage_hook: invalid watch.every (expected >= 1)");
            }
            continue;
        }
        if let Some(watch_name) = k.strip_prefix("watch.") {
            let watch_name = watch_name.trim();
            if !watch_name.is_empty()
                && let Some((rva_s, ty_s)) = v.split_once(':')
                && let Some(rva) = parse_rva_hex(rva_s)
                && let Some(ty) = ScalarType::parse(ty_s)
            {
                if let Some(existing) = new_watches.iter_mut().find(|w| w.name == watch_name) {
                    existing.rva = rva;
                    existing.ty = ty;
                } else {
                    new_watches.push(NamedWatch {
                        name: watch_name.to_owned(),
                        rva,
                        ty,
                    });
                }
                applied += 1;
            } else {
                tracing::warn!(key = %k, value = %v, "rage_hook: invalid watch.<name>=<rva>:<type>");
            }
            continue;
        }

        if k == "perf_profile" {
            let preset = match v.as_str() {
                "30fps" | "perf" | "performance" => Some((0.60f32, 2.5f32, 0.0f32, 2u32, 0.75f32)),
                "balanced" => Some((0.80f32, 1.5f32, 0.0f32, 3u32, 0.90f32)),
                "quality" | "stock" => Some((1.0f32, 1.0f32, 0.0f32, 4u32, 1.0f32)),
                _ => None,
            };
            if let Some((lod, cull, vbias, casc, wmult)) = preset {
                let _ = enqueue_scalar_write(sdk::LOD_SCALE_GLOBAL, ScalarValue::F32(lod), "perf_profile.lod_scale");
                let _ = enqueue_scalar_write(
                    sdk::LOD_SCALE_DERIVED_GLOBAL,
                    ScalarValue::F32(lod.clamp(0.0, 1.0) * 950.0 + 50.0),
                    "perf_profile.lod_derived",
                );
                let _ = enqueue_scalar_write(sdk::SMALL_CULL_GLOBAL, ScalarValue::F32(cull), "perf_profile.small_cull");
                let _ = enqueue_scalar_write(sdk::VEHICLE_LOD_BIAS_GLOBAL, ScalarValue::F32(vbias), "perf_profile.vehicle_lod_bias");
                let _ = enqueue_scalar_write(sdk::SHADOW_CASCADE_COUNT_GLOBAL, ScalarValue::U32(casc), "perf_profile.shadow_cascades");
                WORLD_LOD_MULT_BITS.store(u64::from(wmult.to_bits()), Ordering::Relaxed);
                overrides.lod_scale = true;
                overrides.small_cull = true;
                overrides.vehicle_lod_bias = true;
                overrides.shadow_cascades = true;
                applied += 1;
                tracing::info!(profile = v, lod, cull, vbias, casc, wmult, "Rage Instrument: queued live perf_profile");
            }
            continue;
        }
        if k == "lod_scale" {
            if let Ok(s) = v.parse::<f32>()
                && (0.05..=1.0).contains(&s)
            {
                let derived = s.clamp(0.0, 1.0) * 950.0 + 50.0;
                if enqueue_scalar_write(sdk::LOD_SCALE_GLOBAL, ScalarValue::F32(s), "lod_scale") {
                    let _ = enqueue_scalar_write(sdk::LOD_SCALE_DERIVED_GLOBAL, ScalarValue::F32(derived), "lod_scale_derived");
                    overrides.lod_scale = true;
                    applied += 1;
                }
            }
            continue;
        }
        if k == "small_cull" {
            if let Ok(s) = v.parse::<f32>()
                && (0.05..=10.0).contains(&s)
                && enqueue_scalar_write(sdk::SMALL_CULL_GLOBAL, ScalarValue::F32(s), "small_cull")
            {
                overrides.small_cull = true;
                applied += 1;
            }
            continue;
        }
        if k == "vehicle_lod_bias" {
            if let Ok(b) = v.parse::<f32>()
                && (-2.0..=4.0).contains(&b)
                && enqueue_scalar_write(sdk::VEHICLE_LOD_BIAS_GLOBAL, ScalarValue::F32(b), "vehicle_lod_bias")
            {
                overrides.vehicle_lod_bias = true;
                applied += 1;
            }
            continue;
        }
        if k == "shadow_cascades" {
            if let Ok(c) = v.parse::<u32>()
                && (1..=4).contains(&c)
                && enqueue_scalar_write(sdk::SHADOW_CASCADE_COUNT_GLOBAL, ScalarValue::U32(c), "shadow_cascades")
            {
                overrides.shadow_cascades = true;
                applied += 1;
            }
            continue;
        }
        if k == "volumetric_res" {
            if let Ok(vres) = v.parse::<u32>()
                && matches!(vres, 128 | 256)
            {
                let mips: u32 = if vres == 256 { 8 } else { 7 };
                if enqueue_scalar_write(sdk::VOLUMETRIC_RES_GLOBAL, ScalarValue::U32(vres), "volumetric_res")
                    && enqueue_scalar_write(sdk::VOLUMETRIC_MIPS_GLOBAL, ScalarValue::U32(mips), "volumetric_mips")
                    && enqueue_scalar_write(sdk::VOLUMETRIC_DIRTY_GLOBAL, ScalarValue::U8(1), "volumetric_dirty")
                {
                    applied += 1;
                }
            }
            continue;
        }
        if k == "shadow_res_override" {
            if let Ok(res) = v.parse::<u32>()
                && (res == 0 || (res.is_power_of_two() && (512..=4096).contains(&res)))
            {
                SHADOW_RES_OVERRIDE.store(res, Ordering::Relaxed);
                applied += 1;
                tracing::info!(shadow_res_override = res, "rage_hook: live updated shadow_res_override");
            }
            continue;
        }
        if k == "world_lod_mult" {
            if let Ok(m) = v.parse::<f32>()
                && (0.25..=2.0).contains(&m)
            {
                WORLD_LOD_MULT_BITS.store(u64::from(m.to_bits()), Ordering::Relaxed);
                applied += 1;
            }
            continue;
        }
        if k == "bvh_early_exit" {
            let on = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on");
            let eff = on && !builder_on;
            BVH_EARLY_EXIT.store(eff, Ordering::Release);
            applied += 1;
            tracing::info!(bvh_early_exit = eff, "rage_hook: live updated bvh_early_exit");
            continue;
        }
        if k == "bvh_job_skip" {
            let on = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on");
            let eff = on && !builder_on;
            BVH_JOB_SKIP.store(eff, Ordering::Release);
            applied += 1;
            tracing::info!(bvh_job_skip = eff, "rage_hook: live updated bvh_job_skip");
            continue;
        }
        if k == "sr_fallback" {
            let on = matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on");
            let eff = on && !builder_on;
            SR_NON_RT_FALLBACK.store(eff, Ordering::Release);
            let val: u8 = u8::from(eff);
            if enqueue_scalar_write(sdk::SR_NON_RT_FALLBACK_GLOBAL, ScalarValue::U8(val), "sr_fallback") {
                overrides.sr_fallback = true;
                applied += 1;
            }
            continue;
        }
        if k == "w2_fence_wait" {
            let mode = parse_w2_fence_wait_mode(Some(v));
            if mode >= 1 {
                W2_FENCE_WAIT_ON_MODE.store(mode, Ordering::Relaxed);
            }
            W2_FENCE_WAIT_MODE.store(mode, Ordering::Release);
            applied += 1;
            tracing::info!(w2_fence_wait = mode, "rage_hook: live updated w2_fence_wait");
            continue;
        }
        if k == "w5_worker_wait" {
            let mode = parse_w5_worker_wait_mode(Some(v));
            if mode >= 1 {
                W5_WORKER_WAIT_ON_MODE.store(mode, Ordering::Relaxed);
            }
            W5_WORKER_WAIT_MODE.store(mode, Ordering::Release);
            applied += 1;
            tracing::info!(w5_worker_wait = mode, "rage_hook: live updated w5_worker_wait");
            continue;
        }
        if k == "w5_audio_ntclear" {
            let mode = parse_w5_audio_ntclear_mode(Some(v));
            W5_AUDIO_NTCLEAR_MODE.store(mode, Ordering::Release);
            applied += 1;
            tracing::info!(w5_audio_ntclear = mode, "rage_hook: live updated w5_audio_ntclear");
            continue;
        }

        // R5: `peek.<id>=<rva>:<type>` (and legacy W0 `peek.<type>[.<tag>]=<rva>`) in file order
        if k.starts_with("peek.") {
            let parsed_peek = if let Some((rva_s, ty_s)) = v.split_once(':') {
                parse_rva_hex(rva_s).zip(ScalarType::parse(ty_s))
            } else {
                strip_optional_tag(k, "peek.")
                    .and_then(ScalarType::parse)
                    .and_then(|ty| parse_rva_hex(v).map(|rva| (rva, ty)))
            };
            if let Some((rva, ty)) = parsed_peek {
                let val = read_scalar_at_rva(rva, ty).map(ScalarValue::format_log);
                tracing::info!(
                    key = %k,
                    ty = ty.as_str(),
                    rva = format_args!("{rva:#x}"),
                    val = ?val,
                    "rage_hook: live peek"
                );
                applied += 1;
            }
            continue;
        }

        // R5: `poke.<id>=<rva>:<type>:<value>` (and legacy W0 `poke.<type>[.<tag>]=<rva>:<value>`) in file order
        if k.starts_with("poke.") {
            let parts: Vec<&str> = v.split(':').map(str::trim).collect();
            let parsed_poke = if parts.len() == 3 {
                parse_rva_hex(parts[0])
                    .zip(ScalarType::parse(parts[1]))
                    .and_then(|(rva, ty)| ScalarValue::parse(ty, parts[2]).map(|val| (rva, val)))
            } else if parts.len() == 2 {
                strip_optional_tag(k, "poke.")
                    .and_then(ScalarType::parse)
                    .and_then(|ty| {
                        let rva = parse_rva_hex(parts[0])?;
                        let val = ScalarValue::parse(ty, parts[1])?;
                        Some((rva, val))
                    })
            } else {
                None
            };
            if let Some((rva, val)) = parsed_poke
                && enqueue_scalar_write(rva, val, k.clone())
            {
                applied += 1;
            }
            continue;
        }

        if matches_key_or_tagged(k, "hexdump")
            && let Some((rva_s, len_s)) = v.split_once(':')
            && let Some(rva) = parse_rva_hex(rva_s)
            && let Some(len) = len_s.trim().parse::<usize>().ok().map(|n| n.clamp(1, 256))
        {
            if let Some((base, size)) = image_bounds()
                && rva.checked_add(len).is_some_and(|end| end <= size)
                && let Some(bytes) = read_safe_bytes(base + rva, len)
            {
                tracing::info!(key = k, rva = format_args!("{rva:#x}"), len, dump = %format_hex_ascii(&bytes), "rage_hook: live hexdump");
            }
            applied += 1;
            continue;
        }

        // R6: `follow.<name>=<rva>:+0xOff1:+0xOff2:...:<type|hex:len|struct:StructName>`
        if matches_key_or_tagged(k, "follow") {
            match parse_follow_spec(v) {
                Ok(spec) => {
                    if let Some((base, size)) = image_bounds() {
                        if spec.rva.checked_add(8).is_some_and(|end| end <= size) {
                            let need_structs = matches!(spec.terminal, FollowTerminal::Struct(_));
                            if need_structs && structs_cache.is_none() {
                                match load_external_structs() {
                                    Ok(s) => structs_cache = Some(s),
                                    Err(e) => {
                                        tracing::warn!(error = %e, "rage_hook: failed loading structs.txt");
                                        structs_cache = Some(HashMap::new());
                                    }
                                }
                            }
                            let empty_map = HashMap::new();
                            let structs_ref = structs_cache.as_ref().unwrap_or(&empty_map);
                            match evaluate_follow_chain(
                                base + spec.rva,
                                &spec.offsets,
                                &spec.terminal,
                                structs_ref,
                            ) {
                                Ok(out) => tracing::info!(
                                    key = %k,
                                    rva = format_args!("{:#x}", spec.rva),
                                    result = %out,
                                    "rage_hook: live follow"
                                ),
                                Err(e) => tracing::warn!(
                                    key = %k,
                                    rva = format_args!("{:#x}", spec.rva),
                                    error = %format!("{e:#}"),
                                    "rage_hook: follow dereference rejected"
                                ),
                            }
                        } else {
                            tracing::warn!(key = %k, rva = format_args!("{:#x}", spec.rva), "rage_hook: follow root RVA out of image bounds");
                        }
                    }
                    applied += 1;
                }
                Err(e) => tracing::warn!(key = %k, spec = %v, error = %e, "rage_hook: invalid follow spec"),
            }
            continue;
        }

        // Legacy single-hop `follow_ptr` preserved for backward compatibility
        if matches_key_or_tagged(k, "follow_ptr") {
            let parts: Vec<&str> = v.split(':').collect();
            if parts.len() == 3
                && let Some(rva) = parse_rva_hex(parts[0])
                && let Some(off) = parse_u64_auto(parts[1]).map(|x| x as usize)
                && let Some(len) = parts[2].trim().parse::<usize>().ok().map(|n| n.clamp(1, 256))
            {
                // SAFETY: `read_global::<u64>` checks image bounds and `VirtualQuery`.
                if let Some(ptr) = unsafe { read_global::<u64>(rva) }
                    && let Some(addr) = (ptr as usize).checked_add(off)
                {
                    match read_safe_bytes(addr, len) {
                        Some(bytes) => {
                            tracing::info!(
                                key = k,
                                rva = format_args!("{rva:#x}"),
                                ptr = format_args!("{ptr:#x}"),
                                off = format_args!("{off:#x}"),
                                len,
                                dump = %format_hex_ascii(&bytes),
                                "rage_hook: live follow_ptr"
                            );
                        }
                        None => {
                            tracing::warn!(
                                key = k,
                                rva = format_args!("{rva:#x}"),
                                ptr = format_args!("{ptr:#x}"),
                                off = format_args!("{off:#x}"),
                                len,
                                "rage_hook: live follow_ptr target unreadable"
                            );
                        }
                    }
                }
                applied += 1;
            }
            continue;
        }

        // R7: `snapshot=<name>` & `diff=<a>:<b>`
        if matches_key_or_tagged(k, "snapshot") {
            if validate_snapshot_name(v).is_ok() {
                if is_rage_active() {
                    match capture_live_snapshot(v) {
                        Ok(path) => tracing::info!(
                            snapshot = %v,
                            path = %path.display(),
                            "rage_hook: saved .data/.bss snapshot"
                        ),
                        Err(e) => tracing::warn!(
                            snapshot = %v,
                            error = %format!("{e:#}"),
                            "rage_hook: snapshot failed"
                        ),
                    }
                }
                applied += 1;
            } else {
                tracing::warn!(snapshot = %v, "rage_hook: invalid snapshot name");
            }
            continue;
        }
        if matches_key_or_tagged(k, "diff") {
            if let Some((a_s, b_s)) = v.split_once(':')
                && validate_snapshot_name(a_s).is_ok()
                && validate_snapshot_name(b_s).is_ok()
            {
                let dir = snapshots_dir_path();
                if dir.join(format!("{}.bin", a_s.trim())).exists()
                    && dir.join(format!("{}.bin", b_s.trim())).exists()
                {
                    match diff_snapshots_in_dir(&dir, a_s, b_s, MAX_DIFF_REPORT_LINES) {
                        Ok(report) => {
                            tracing::info!(
                                a = a_s.trim(),
                                b = b_s.trim(),
                                total_changed = report.total_changed,
                                shown = report.entries.len(),
                                "rage_hook: snapshot diff summary"
                            );
                            for d in &report.entries {
                                tracing::info!(
                                    rva = format_args!("{:#x}", d.rva),
                                    u32_diff = format_args!("{:#010x} -> {:#010x}", d.old_u32, d.new_u32),
                                    f32_diff = format_args!("{:.4} -> {:.4}", d.old_f32, d.new_f32),
                                    "rage_hook: snapshot diff entry"
                                );
                            }
                        }
                        Err(e) => tracing::warn!(
                            diff = %v,
                            error = %format!("{e:#}"),
                            "rage_hook: snapshot diff failed"
                        ),
                    }
                }
                applied += 1;
            } else {
                tracing::warn!(diff = %v, "rage_hook: invalid diff=<a>:<b> specification");
            }
            continue;
        }

        if k == "profile_reset" && v == "1" {
            let n = reset_stats();
            tracing::info!(hooks = n, "rage_hook: reset live profiler counters");
            applied += 1;
            continue;
        }
        if (k == "dump_stats" || k == "log_state") && v == "1" {
            log_telemetry();
            applied += 1;
        }
    }

    // Publish updated R5 watch state atomically.
    WATCH_EVERY_FRAMES.store(new_watch_every, Ordering::Relaxed);
    let has_watches = !new_watches.is_empty();
    *ACTIVE_WATCHES.lock().unwrap_or_else(|e| e.into_inner()) = new_watches;
    if !has_watches {
        CACHED_PANEL_WATCHES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
    HAS_ACTIVE_WATCHES.store(has_watches, Ordering::Release);
    if has_watches && is_rage_active() {
        let evaluated = evaluate_watches_now();
        *CACHED_PANEL_WATCHES.lock().unwrap_or_else(|e| e.into_inner()) =
            format_watch_panel_lines(&evaluated);
    }

    (applied, overrides)
}

/// Parses and applies a `rage-hooks.txt` configuration snapshot in exact top-to-bottom
/// line order, returning `(applied_count, active_overrides)`.
pub fn apply_hot_config_with_overrides(contents: &str) -> (usize, HotOverrides) {
    apply_hot_config_inner(contents, LIVE_THREADS_STARTED.load(Ordering::Acquire))
}

/// Parses and applies a `rage-hooks.txt` configuration snapshot.
/// Returns the number of directives applied.
pub fn apply_hot_config(contents: &str) -> usize {
    apply_hot_config_with_overrides(contents).0
}

/// Returns a mutable pointer to the `(5 + stack_slot)`-th Windows x64 stack
/// argument on function entry (`[entry_rsp + 0x28 + stack_slot * 8]`), where
/// `&(*regs).ret` is `entry_rsp`.
///
/// # Safety
/// `regs` must be the live saved-register frame passed to a [`Before`] entry hook.
#[inline]
pub unsafe fn stack_arg_ptr<T>(regs: *mut Regs, stack_slot: usize) -> *mut T {
    // SAFETY: `callhook` places `Regs::ret` directly on the entry return-address slot (`entry_rsp`).
    let entry_rsp = unsafe { &raw const (*regs).ret as usize };
    (entry_rsp + 0x28 + stack_slot * 8) as *mut T
}

static BVH_BUILD_1_HOOK: HookSlot =
    HookSlot::new("bvh_build_1", sdk::FN_BVH_BUILD_BATCHED_1, HookKind::EntryWithReturn, true);
static BVH_BUILD_2_HOOK: HookSlot =
    HookSlot::new("bvh_build_2", sdk::FN_BVH_BUILD_BATCHED_2, HookKind::EntryWithReturn, true);
static BVH_REHYDRATE_1_HOOK: HookSlot =
    HookSlot::new("bvh_rehydrate_1", sdk::FN_BVH_REHYDRATE_1, HookKind::EntryWithReturn, true);
static BVH_REHYDRATE_2_HOOK: HookSlot =
    HookSlot::new("bvh_rehydrate_2", sdk::FN_BVH_REHYDRATE_2, HookKind::EntryWithReturn, true);
static BVH_COPY_1_HOOK: HookSlot =
    HookSlot::new("bvh_copy_1", sdk::FN_BVH_COPY_1, HookKind::EntryWithReturn, true);
static BVH_COPY_2_HOOK: HookSlot =
    HookSlot::new("bvh_copy_2", sdk::FN_BVH_COPY_2, HookKind::EntryWithReturn, true);
static BVH_BUILD_1_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static BVH_BUILD_2_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static BVH_REHYDRATE_1_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static BVH_REHYDRATE_2_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static BVH_COPY_1_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static BVH_COPY_2_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static BVH_EARLY_EXIT: AtomicBool = AtomicBool::new(false);
static BVH_JOB_SKIP: AtomicBool = AtomicBool::new(false);
static SR_NON_RT_FALLBACK: AtomicBool = AtomicBool::new(false);
static W4_ENGINE_RT_OFF: AtomicBool = AtomicBool::new(false);
static BVH_SKIPPED_BATCHES: AtomicU64 = AtomicU64::new(0);
static BVH_SKIPPED_DESCS: AtomicU64 = AtomicU64::new(0);
static BVH_REHYDRATE_SKIPPED_BATCHES: AtomicU64 = AtomicU64::new(0);
static BVH_REHYDRATE_SKIPPED_DESCS: AtomicU64 = AtomicU64::new(0);
static BVH_COPY_SKIPPED_BATCHES: AtomicU64 = AtomicU64::new(0);
static BVH_COPY_SKIPPED_DESCS: AtomicU64 = AtomicU64::new(0);
static BVH_JOB_UPDATE_SKIPPED: AtomicU64 = AtomicU64::new(0);

static BVH_JOB_UPDATE_HOOK: HookSlot =
    HookSlot::new("bvh_job_update", sdk::FN_BVH_JOB_UPDATE, HookKind::EntryWithReturn, true);
static BVH_JOB_UPDATE_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static INIT_RT_SR_HOOK: HookSlot =
    HookSlot::new("init_rt_sr_settings", sdk::FN_INIT_RT_SR_SETTINGS, HookKind::EntryWithReturn, true);
static INIT_RT_SR_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static FENCE_WAIT_HOOK: HookSlot =
    HookSlot::new("w2_fence_wait", sdk::FN_WAIT_QUEUE_FENCE, HookKind::Entry, true);
static W5_DSTORAGE_POLL_HOOK: HookSlot = HookSlot::new(
    "w5_dstorage_poll",
    sdk::FN_DSTORAGE_POLL_COMPLETE,
    HookKind::EntryWithReturn,
    true,
);
static W5_DSTORAGE_POLL_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W5_PGSTREAMER_SPIN_HOOK: HookSlot = HookSlot::new(
    "w5_pgstreamer_spin",
    sdk::FN_PGSTREAMER_SPIN_WAIT,
    HookKind::Entry,
    true,
);
static W5_AUD_NTCLEAR_HOOK: HookSlot = HookSlot::new(
    "w5_aud_ntclear",
    sdk::FN_AUD_CLEAR_SUBMIX_BUF,
    HookKind::Entry,
    true,
);

static W2_FENCE_WAIT_MODE: AtomicU8 = AtomicU8::new(0);
static W2_FENCE_WAIT_ON_MODE: AtomicU8 = AtomicU8::new(1);
static W2_CAP_FENCE_SPIN: AtomicU32 = AtomicU32::new(0);
static W2_CAP_FENCE_SPIN_ON_VAL: AtomicU32 = AtomicU32::new(sdk::CAP_FENCE_SPIN_DEFAULT_ON);
static W2_FENCE_FAST_DONE: AtomicU64 = AtomicU64::new(0);
static W2_FENCE_WAITED_CALLS: AtomicU64 = AtomicU64::new(0);
static W2_FENCE_WAITED_NS: AtomicU64 = AtomicU64::new(0);
static W2_FENCE_FALLTHROUGH: AtomicU64 = AtomicU64::new(0);

static W5_WORKER_WAIT_MODE: AtomicU8 = AtomicU8::new(0);
static W5_WORKER_WAIT_ON_MODE: AtomicU8 = AtomicU8::new(1);
static W5_WORKER_FAST_DONE: AtomicU64 = AtomicU64::new(0);
static W5_WORKER_BACKOFF_STEPS: AtomicU64 = AtomicU64::new(0);
static W5_WORKER_WAITED_NS: AtomicU64 = AtomicU64::new(0);

static W5_AUDIO_NTCLEAR_MODE: AtomicU8 = AtomicU8::new(0);
static W5_AUD_NTCLEAR_CALLS: AtomicU64 = AtomicU64::new(0);

static W6_RING_ALLOC_CORE_HOOK: HookSlot = HookSlot::new(
    "w6_ring_alloc_core",
    sdk::FN_W6_RING_ALLOC_CORE,
    HookKind::EntryWithReturn,
    true,
);
static W6_GFX_ARENA_SUBALLOC_HOOK: HookSlot = HookSlot::new(
    "w6_gfx_arena_suballoc",
    sdk::FN_W6_GFX_ARENA_SUBALLOC,
    HookKind::EntryWithReturn,
    true,
);
static W6_CS_ARENA_SUBALLOC_HOOK: HookSlot = HookSlot::new(
    "w6_cs_arena_suballoc",
    sdk::FN_W6_CS_ARENA_SUBALLOC,
    HookKind::EntryWithReturn,
    true,
);
static W6_DYN_VBIB_RESERVE_HOOK: HookSlot = HookSlot::new(
    "w6_dyn_vbib_reserve",
    sdk::FN_W6_DYN_VBIB_RESERVE,
    HookKind::EntryWithReturn,
    true,
);
static W6_GFX_DESC_TABLE_COPY_HOOK: HookSlot = HookSlot::new(
    "w6_gfx_desc_table_copy",
    sdk::FN_W6_GFX_DESC_TABLE_COPY,
    HookKind::Entry,
    true,
);
static W6_CS_DESC_TABLE_COPY_HOOK: HookSlot = HookSlot::new(
    "w6_cs_desc_table_copy",
    sdk::FN_W6_CS_DESC_TABLE_COPY,
    HookKind::Entry,
    true,
);
static W6_MAT_CONST_ALLOC_HOOK: HookSlot = HookSlot::new(
    "w6_mat_const_alloc",
    sdk::FN_W6_MAT_CONST_ALLOC,
    HookKind::EntryWithReturn,
    true,
);
static W6_POOL_SUBALLOC_HOOK: HookSlot = HookSlot::new(
    "w6_pool_suballoc",
    sdk::FN_W6_POOL_SUBALLOC,
    HookKind::EntryWithReturn,
    true,
);
static W6_FLUSH_RINGS_390_HOOK: HookSlot = HookSlot::new(
    "w6_flush_rings_390",
    sdk::FN_W6_FLUSH_RINGS_390,
    HookKind::Entry,
    true,
);
static W6_FLUSH_SUBMIT_ARGS_A_HOOK: HookSlot = HookSlot::new(
    "w6_flush_submit_args_a",
    sdk::FN_W6_FLUSH_SUBMIT_ARGS_A,
    HookKind::EntryWithReturn,
    true,
);
static W6_FLUSH_SUBMIT_ARGS_B_HOOK: HookSlot = HookSlot::new(
    "w6_flush_submit_args_b",
    sdk::FN_W6_FLUSH_SUBMIT_ARGS_B,
    HookKind::EntryWithReturn,
    true,
);
static W6_FLUSH_DRAW_LIST_BODY_HOOK: HookSlot = HookSlot::new(
    "w6_flush_draw_list_body",
    sdk::FN_W6_FLUSH_DRAW_LIST_BODY,
    HookKind::EntryWithReturn,
    true,
);
static W6_INST_POOL48_ALLOC_HOOK: HookSlot = HookSlot::new(
    "w6_inst_pool48_alloc",
    sdk::FN_W6_INST_POOL48_ALLOC,
    HookKind::EntryWithReturn,
    true,
);
static W6_BUMP_POOL48_ALLOC_HOOK: HookSlot = HookSlot::new(
    "w6_bump_pool48_alloc",
    sdk::FN_W6_BUMP_POOL48_ALLOC,
    HookKind::EntryWithReturn,
    true,
);
static W6_CACHE_FLUSH_RANGE_HOOK: HookSlot = HookSlot::new(
    "w6_cache_flush_range",
    sdk::FN_W6_CACHE_FLUSH_RANGE,
    HookKind::Entry,
    true,
);
static W6_WRITE_SITE_1_HOOK: HookSlot = HookSlot::new(
    "w6_write_site_1",
    sdk::FN_W6_WRITE_SITE_1_FN,
    HookKind::Entry,
    true,
);
static W6_WRITE_SITE_2_HOOK: HookSlot = HookSlot::new(
    "w6_write_site_2",
    sdk::FN_W6_WRITE_SITE_2_FN,
    HookKind::Entry,
    true,
);

static W6_RING_ALLOC_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_GFX_ARENA_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_CS_ARENA_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_DYN_VBIB_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_MAT_CONST_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_POOL_SUBALLOC_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_FLUSH_SUBMIT_A_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_FLUSH_SUBMIT_B_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_FLUSH_DRAW_LIST_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_INST_POOL48_RET_STUB: AtomicUsize = AtomicUsize::new(0);
static W6_BUMP_POOL48_RET_STUB: AtomicUsize = AtomicUsize::new(0);

static W6_POOL_STRIDES: [AtomicU32; 128] = [const { AtomicU32::new(0) }; 128];

static FIXED_HOOK_SLOTS: [&HookSlot; NUM_FIXED_PROFILE_SLOTS] = [
    &WORLD_LOD_HOOK,               // 0
    &SHADOW_RES_HOOK,              // 1
    &BVH_BUILD_1_HOOK,             // 2
    &BVH_BUILD_2_HOOK,             // 3
    &BVH_REHYDRATE_1_HOOK,         // 4
    &BVH_REHYDRATE_2_HOOK,         // 5
    &BVH_COPY_1_HOOK,              // 6
    &BVH_COPY_2_HOOK,              // 7
    &BVH_JOB_UPDATE_HOOK,          // 8
    &INIT_RT_SR_HOOK,              // 9
    &FENCE_WAIT_HOOK,              // 10
    &W5_DSTORAGE_POLL_HOOK,        // 11
    &W5_PGSTREAMER_SPIN_HOOK,      // 12
    &W5_AUD_NTCLEAR_HOOK,          // 13
    &W6_RING_ALLOC_CORE_HOOK,      // 14
    &W6_GFX_ARENA_SUBALLOC_HOOK,   // 15
    &W6_CS_ARENA_SUBALLOC_HOOK,    // 16
    &W6_DYN_VBIB_RESERVE_HOOK,     // 17
    &W6_GFX_DESC_TABLE_COPY_HOOK,  // 18
    &W6_CS_DESC_TABLE_COPY_HOOK,   // 19
    &W6_MAT_CONST_ALLOC_HOOK,      // 20
    &W6_POOL_SUBALLOC_HOOK,        // 21
    &W6_FLUSH_RINGS_390_HOOK,      // 22
    &W6_FLUSH_SUBMIT_ARGS_A_HOOK,  // 23
    &W6_FLUSH_SUBMIT_ARGS_B_HOOK,  // 24
    &W6_FLUSH_DRAW_LIST_BODY_HOOK, // 25
    &W6_INST_POOL48_ALLOC_HOOK,    // 26
    &W6_BUMP_POOL48_ALLOC_HOOK,    // 27
    &W6_CACHE_FLUSH_RANGE_HOOK,    // 28
    &W6_WRITE_SITE_1_HOOK,         // 29
    &W6_WRITE_SITE_2_HOOK,         // 30
];

#[derive(Clone, Copy)]
struct PollMissStreak {
    start: Instant,
    last_poll: Instant,
    misses: u32,
    caller_va: u64,
}

std::thread_local! {
    static BVH_1_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static BVH_2_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static BVH_REHYD_1_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static BVH_REHYD_2_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static BVH_COPY_1_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static BVH_COPY_2_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static BVH_JOB_UPDATE_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static INIT_RT_SR_STACK: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
    static DSTORAGE_POLL_STACK: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    static DSTORAGE_CONSEC_MISSES: Cell<u32> = const { Cell::new(0) };
    static DSTORAGE_POLL_STREAK: Cell<Option<PollMissStreak>> = const { Cell::new(None) };
    static W6_RING_ALLOC_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_GFX_ARENA_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_CS_ARENA_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_DYN_VBIB_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_MAT_CONST_STACK: RefCell<Vec<(u64, usize, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_POOL_SUBALLOC_STACK: RefCell<Vec<(u64, u32, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_FLUSH_SUBMIT_A_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_FLUSH_SUBMIT_B_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_FLUSH_DRAW_LIST_STACK: RefCell<Vec<(u64, usize, usize, u32, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_INST_POOL48_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
    static W6_BUMP_POOL48_STACK: RefCell<Vec<(u64, usize, Instant)>> = const { RefCell::new(Vec::new()) };
}

// ---------------------------------------------------------------------------
// Self-Contained `VICTORY_AB` Parser & Frame-Boundary Phase Clock
// (matches `victory_gpu::ab` phase numbers and bit masks in lockstep)
// ---------------------------------------------------------------------------

/// Parsed `VICTORY_AB=<seconds>,<switch>[,<switch>..]` specification synchronized
/// with `victory_gpu::ab` (`seconds > 1.0`, `1..=8` non-empty switches).
#[derive(Debug, Clone, PartialEq)]
pub struct RageAbSpec {
    pub seconds: f64,
    pub switches: Vec<String>,
}

/// Parses `VICTORY_AB` identically to `victory_gpu::ab::parse`.
pub fn parse_rage_ab_spec(text: &str) -> Option<RageAbSpec> {
    let mut parts = text.split(',').map(str::trim);
    let seconds = parts.next()?.parse::<f64>().ok().filter(|s| *s > 1.0 && s.is_finite())?;
    let switches: Vec<String> = parts.filter(|s| !s.is_empty()).map(str::to_string).collect();
    (!switches.is_empty() && switches.len() <= 8).then_some(RageAbSpec { seconds, switches })
}

/// Computes the active switch bitmask for `phase_number` (`number % 2^N`), matching `victory_gpu::ab`.
#[inline]
pub const fn rage_ab_phase_bits(phase_number: u64, switch_count: usize) -> u32 {
    if switch_count == 0 || switch_count > 8 {
        return 0;
    }
    (phase_number % (1u64 << switch_count)) as u32
}

#[derive(Debug, Default)]
struct RageAbClock {
    started: Option<Instant>,
    phase_number: u64,
}

impl RageAbClock {
    const fn new() -> Self {
        Self {
            started: None,
            phase_number: 0,
        }
    }

    /// Advances the A/B clock to `now`, returning `Some((prev_phase, next_phase, was_bits, will_bits))`
    /// strictly when a phase boundary crosses. Phase `0` starts at the first `Present` with `bits = 0`.
    fn advance(&mut self, spec: &RageAbSpec, now: Instant) -> Option<(u64, u64, u32, u32)> {
        let started = *self.started.get_or_insert(now);
        let number = (now.saturating_duration_since(started).as_secs_f64() / spec.seconds) as u64;
        if number == self.phase_number {
            return None;
        }
        let prev = self.phase_number;
        let was = rage_ab_phase_bits(prev, spec.switches.len());
        let will = rage_ab_phase_bits(number, spec.switches.len());
        self.phase_number = number;
        Some((prev, number, was, will))
    }
}

static RAGE_AB_BITS: AtomicU32 = AtomicU32::new(0);
static RAGE_AB_CLOCK: Mutex<RageAbClock> = Mutex::new(RageAbClock::new());

fn rage_ab_asked() -> Option<&'static RageAbSpec> {
    static ASKED: OnceLock<Option<RageAbSpec>> = OnceLock::new();
    ASKED
        .get_or_init(|| parse_rage_ab_spec(&std::env::var("VICTORY_AB").ok()?))
        .as_ref()
}

fn rage_ab_bit(switch: &str) -> Option<u32> {
    Some(rage_ab_asked()?.switches.iter().position(|s| s == switch)? as u32)
}

fn rage_ab_has(switch: &str) -> bool {
    rage_ab_bit(switch).is_some()
}

/// Returns `Some(on)` if `switch` is currently managed by `VICTORY_AB`, or `None` otherwise.
pub fn rage_ab_pick(switch: &str) -> Option<bool> {
    let bit = rage_ab_bit(switch)?;
    Some((RAGE_AB_BITS.load(Ordering::Relaxed) >> bit) & 1 != 0)
}

fn apply_rage_ab_switch_transition(switch: &str, on: bool) -> bool {
    match switch {
        "VICTORY_W2_FENCE_WAIT" => {
            let mode = if on {
                W2_FENCE_WAIT_ON_MODE.load(Ordering::Relaxed).max(1)
            } else {
                0
            };
            W2_FENCE_WAIT_MODE.store(mode, Ordering::Release);
            true
        }
        "VICTORY_CAP_FENCE_SPIN" => {
            let cap = if on {
                W2_CAP_FENCE_SPIN_ON_VAL
                    .load(Ordering::Relaxed)
                    .clamp(sdk::CAP_FENCE_SPIN_MIN, sdk::CAP_FENCE_SPIN_MAX)
            } else {
                0
            };
            W2_CAP_FENCE_SPIN.store(cap, Ordering::Release);
            true
        }
        "VICTORY_W5_WORKER_WAIT" => {
            let mode = if on {
                W5_WORKER_WAIT_ON_MODE.load(Ordering::Relaxed).max(1)
            } else {
                0
            };
            W5_WORKER_WAIT_MODE.store(mode, Ordering::Release);
            true
        }
        "VICTORY_W5_AUDIO_NTCLEAR" => {
            W5_AUDIO_NTCLEAR_MODE.store(u8::from(on), Ordering::Release);
            true
        }
        "VICTORY_RAGE_BVH_SKIP" => {
            let eff = on && !rt_structures_needed();
            BVH_EARLY_EXIT.store(eff, Ordering::Release);
            true
        }
        "VICTORY_RAGE_BVH_JOB_SKIP" => {
            let eff = on && !rt_structures_needed();
            BVH_JOB_SKIP.store(eff, Ordering::Release);
            true
        }
        "VICTORY_RAGE_SR_FALLBACK" => {
            let eff = on && !rt_structures_needed();
            SR_NON_RT_FALLBACK.store(eff, Ordering::Release);
            let _ = enqueue_scalar_write(
                sdk::SR_NON_RT_FALLBACK_GLOBAL,
                ScalarValue::U8(u8::from(eff)),
                "ab.sr_fallback",
            );
            true
        }
        "VICTORY_SKIP_BVH" => {
            let cpu_on = on
                && std::env::var_os("VICTORY_SKIP_BVH_CPU").is_none_or(|v| v != "0")
                && !rt_structures_needed();
            let keep_bvh = std::env::var_os("VICTORY_RAGE_BVH_SKIP").is_some_and(|v| v == "1")
                && !rt_structures_needed();
            let keep_job = std::env::var_os("VICTORY_RAGE_BVH_JOB_SKIP").is_some_and(|v| v == "1")
                && !rt_structures_needed();
            BVH_EARLY_EXIT.store(cpu_on || keep_bvh, Ordering::Release);
            BVH_JOB_SKIP.store(cpu_on || keep_job, Ordering::Release);
            let mode = parse_w4_skip_bvh_cpu_mode(std::env::var("VICTORY_SKIP_BVH").ok().as_deref());
            let rt_off = cpu_on && mode == 3;
            W4_ENGINE_RT_OFF.store(rt_off, Ordering::Release);
            if mode == 3 {
                let flag_val = u8::from(!rt_off);
                for rva in [
                    sdk::RT_MASTER_FLAG_A_GLOBAL,
                    sdk::RT_MASTER_FLAG_B_GLOBAL,
                    sdk::RT_MASTER_FLAG_C_GLOBAL,
                    sdk::RT_PIPELINE_ACTIVE_GLOBAL,
                ] {
                    let _ = enqueue_scalar_write(rva, ScalarValue::U8(flag_val), "ab.w4_rt_off");
                }
            }
            true
        }
        "VICTORY_W6_ENGINE_DIRTY" => {
            if victory_core::larp_bus::ls_heapfeed_on() {
                return false;
            }
            dirty_hints::set_phase_state(on, w6_engine_dirty_verify_env());
            true
        }
        _ => false,
    }
}

fn step_rage_ab_with_spec(
    clock: &mut RageAbClock,
    spec: &RageAbSpec,
    now: Instant,
    frame: u64,
) -> Option<u32> {
    let (prev_phase, next_phase, was, will) = clock.advance(spec, now)?;
    RAGE_AB_BITS.store(will, Ordering::Relaxed);
    for (n, switch) in spec.switches.iter().enumerate() {
        let was_on = (was >> n) & 1 != 0;
        let will_on = (will >> n) & 1 != 0;
        if was_on != will_on && apply_rage_ab_switch_transition(switch, will_on) {
            tracing::info!(
                frame,
                prev_phase,
                next_phase,
                switch = %switch,
                was = was_on,
                will = will_on,
                "rage_hook: VICTORY_AB phase switch transition"
            );
        }
    }
    Some(will)
}

fn tick_rage_ab_on_frame_boundary(frame: u64) {
    let Some(spec) = rage_ab_asked() else {
        return;
    };
    let now = Instant::now();
    let mut clock = RAGE_AB_CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = step_rage_ab_with_spec(&mut clock, spec, now, frame);
}

#[inline]
fn rt_structures_needed_from(bvh_builder: Option<&std::ffi::OsStr>, hw_rt: Option<&std::ffi::OsStr>) -> bool {
    bvh_builder.is_some_and(|v| v == "1") || hw_rt.is_some_and(|v| v == "1")
}

#[inline]
fn rt_structures_needed() -> bool {
    rt_structures_needed_from(
        std::env::var_os("VICTORY_BVH_BUILDER").as_deref(),
        std::env::var_os("VICTORY_HW_RT").as_deref(),
    )
}

fn parse_w4_skip_bvh_cpu_mode(raw: Option<&str>) -> u8 {
    let Some(s) = raw.map(str::trim) else {
        return 0;
    };
    if s.is_empty() || s == "0" || s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("false") {
        0
    } else if s == "1" || s.eq_ignore_ascii_case("safe") || s.eq_ignore_ascii_case("on") || s.eq_ignore_ascii_case("true") {
        1
    } else if s == "2" || s.eq_ignore_ascii_case("distant") {
        2
    } else if s == "3" || s.eq_ignore_ascii_case("engine_rt_off") || s.eq_ignore_ascii_case("engine") {
        3
    } else {
        0
    }
}

fn w4_skip_bvh_cpu_mode_from(
    skip_bvh: Option<&str>,
    skip_bvh_cpu: Option<&std::ffi::OsStr>,
    bvh_builder: Option<&std::ffi::OsStr>,
    hw_rt: Option<&std::ffi::OsStr>,
) -> u8 {
    if rt_structures_needed_from(bvh_builder, hw_rt) {
        return 0;
    }
    if skip_bvh_cpu.is_some_and(|v| v == "0") {
        return 0;
    }
    parse_w4_skip_bvh_cpu_mode(skip_bvh)
}

fn w4_skip_bvh_cpu_mode_env() -> u8 {
    w4_skip_bvh_cpu_mode_from(
        std::env::var("VICTORY_SKIP_BVH").ok().as_deref(),
        std::env::var_os("VICTORY_SKIP_BVH_CPU").as_deref(),
        std::env::var_os("VICTORY_BVH_BUILDER").as_deref(),
        std::env::var_os("VICTORY_HW_RT").as_deref(),
    )
}

fn rage_bvh_skip_env() -> bool {
    if rt_structures_needed() {
        return false;
    }
    std::env::var_os("VICTORY_RAGE_BVH_SKIP").is_some_and(|v| v == "1")
        || w4_skip_bvh_cpu_mode_env() > 0
}

fn rage_bvh_job_skip_env() -> bool {
    if rt_structures_needed() {
        return false;
    }
    std::env::var_os("VICTORY_RAGE_BVH_JOB_SKIP").is_some_and(|v| v == "1")
        || w4_skip_bvh_cpu_mode_env() > 0
}

fn rage_sr_fallback_env() -> bool {
    if rt_structures_needed() {
        return false;
    }
    std::env::var_os("VICTORY_RAGE_SR_FALLBACK").is_some_and(|v| v == "1")
        || w4_skip_bvh_cpu_mode_env() == 3
}

/// Parses `VICTORY_W2_SUBRENDER_WORKERS` (`[LIM-05]` + `TRAP-03`):
/// - `0`/unset/`"off"`/`"false"`/`"stock"` -> `None` (default OFF: `0` bytes patched).
/// - `"1"`..=`"5"` -> `Some(1..=5)`.
/// - `> 5` -> hard-clamped to `Some(5)` (`min(val, 5)`) with a clear warning (`TRAP-03`:
///   `0x9c3d670..0x9c3d7b0` holds at most `5` `0x40`-byte worker slots before `byte_149C3D7D0`).
pub fn parse_w2_subrender_workers(spec: Option<&str>) -> Option<u32> {
    let raw = spec?.trim();
    if raw.is_empty()
        || raw == "0"
        || raw.eq_ignore_ascii_case("off")
        || raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("stock")
    {
        return None;
    }
    let n = raw.parse::<u32>().ok()?;
    if n == 0 {
        return None;
    }
    if n > sdk::SUBRENDER_MAX_WORKERS {
        eprintln!(
            "VIctory: VICTORY_W2_SUBRENDER_WORKERS={n} exceeds TRAP-03 .bss slot limit (max {} x 0x40B at +0x9c3d670..+0x9c3d7b0); clamping to {}",
            sdk::SUBRENDER_MAX_WORKERS,
            sdk::SUBRENDER_MAX_WORKERS
        );
        tracing::warn!(
            requested = n,
            clamped = sdk::SUBRENDER_MAX_WORKERS,
            "rage_hook: VICTORY_W2_SUBRENDER_WORKERS exceeds TRAP-03 5-slot .bss limit; clamping to 5"
        );
        return Some(sdk::SUBRENDER_MAX_WORKERS);
    }
    Some(n)
}

fn w2_subrender_workers_env() -> Option<u32> {
    let raw = std::env::var("VICTORY_W2_SUBRENDER_WORKERS").ok();
    let parsed = parse_w2_subrender_workers(raw.as_deref());
    if let Some(s) = raw.as_deref().map(str::trim)
        && !s.is_empty()
        && s != "0"
        && !s.eq_ignore_ascii_case("off")
        && !s.eq_ignore_ascii_case("false")
        && !s.eq_ignore_ascii_case("stock")
        && parsed.is_none()
    {
        eprintln!("VIctory: VICTORY_W2_SUBRENDER_WORKERS={s}: expected 0/off or 1..=5");
    }
    parsed
}

/// Parses `VICTORY_CAP_FENCE_SPIN` (`[LIM-09]`):
/// - `0` / unset / `"off"` / `"false"` / `"stock"` (default): `None` (`0` bytes patched).
/// - `"on"` / `"true"`: `Some(64)`.
/// - `<N>` (`N >= 1`): clamped to `1..=1000` `pause` iterations before `WaitOnAddress` backoff
///   inside the shared `+0x4fb0ad0` `FENCE_WAIT_HOOK` gate (capping the unbounded `spin_only != 0`
///   `pause + Sleep(0)` hot-spin loop at `+0x4fb0bd0..+0x4fb0c2f` even when `VICTORY_W2_FENCE_WAIT=0`,
///   and overriding the default `32`-poll cap when `VICTORY_W2_FENCE_WAIT=1|2`).
pub fn parse_cap_fence_spin(spec: Option<&str>) -> Option<u32> {
    let raw = spec?.trim();
    if raw.is_empty()
        || raw == "0"
        || raw.eq_ignore_ascii_case("off")
        || raw.eq_ignore_ascii_case("false")
        || raw.eq_ignore_ascii_case("stock")
    {
        return None;
    }
    if raw.eq_ignore_ascii_case("on") || raw.eq_ignore_ascii_case("true") {
        return Some(sdk::CAP_FENCE_SPIN_DEFAULT_ON);
    }
    let n = raw.parse::<u32>().ok()?;
    if n == 0 {
        return None;
    }
    if n > sdk::CAP_FENCE_SPIN_MAX {
        eprintln!(
            "VIctory: VICTORY_CAP_FENCE_SPIN={n} exceeds max {}; clamping to {}",
            sdk::CAP_FENCE_SPIN_MAX,
            sdk::CAP_FENCE_SPIN_MAX
        );
        tracing::warn!(
            requested = n,
            clamped = sdk::CAP_FENCE_SPIN_MAX,
            "rage_hook: VICTORY_CAP_FENCE_SPIN clamped to 1..=1000"
        );
    }
    Some(n.clamp(sdk::CAP_FENCE_SPIN_MIN, sdk::CAP_FENCE_SPIN_MAX))
}

fn cap_fence_spin_env() -> Option<u32> {
    let raw = std::env::var("VICTORY_CAP_FENCE_SPIN").ok();
    let parsed = parse_cap_fence_spin(raw.as_deref());
    if let Some(s) = raw.as_deref().map(str::trim)
        && !s.is_empty()
        && s != "0"
        && !s.eq_ignore_ascii_case("off")
        && !s.eq_ignore_ascii_case("false")
        && !s.eq_ignore_ascii_case("stock")
        && parsed.is_none()
    {
        eprintln!("VIctory: VICTORY_CAP_FENCE_SPIN={s}: expected 0/off or 1..=1000");
    }
    parsed
}

/// Parses `VICTORY_W2_FENCE_WAIT`:
/// - `0` / unset / `"off"` (default): disabled (`+0x4fb0ad0` untouched).
/// - `1`: replaces both `spin_only=1` (`Sleep(0)` hot-spin) and `spin_only=0` (`Sleep(1)` loop)
///   for standard `(0, +0x10a330)` fences with `WaitOnAddress` (`1 ms` timeout, woken in `< 5 us`
///   by `WakeByAddressAll` in `victory_gpu::fence::set`).
/// - `2`: intercepts only `spin_only != 0` (`r9b != 0` `Sleep(0)` hot-spin), leaving `spin_only == 0` native.
pub fn parse_w2_fence_wait_mode(spec: Option<&str>) -> u8 {
    match spec.map(str::trim) {
        Some("1") | Some("on") | Some("true") | Some("all") => 1,
        Some("2") | Some("spin") => 2,
        _ => 0,
    }
}

fn w2_fence_wait_env() -> u8 {
    parse_w2_fence_wait_mode(std::env::var("VICTORY_W2_FENCE_WAIT").ok().as_deref())
}

/// Parses `VICTORY_W5_WORKER_WAIT`:
/// - `0` / unset / `"off"` (default): disabled (`+0x4f65820` and `+0x4da86a0` untouched).
/// - `1` / `"on"` / `"true"`: after `32` zero-latency fast polls on the calling thread, applies
///   bounded `64x spin_loop()` SMT release + periodic `yield_now()` on synchronous DirectStorage /
///   `pgStreamer` `pause`-spin loops (`0x4f65820` and `0x4da86a0`).
/// - `2` / `"sleep"`: same `32` fast polls + `64x spin_loop()` backoff, plus a `1 ms` `WaitOnAddress`
///   yield every `256` consecutive misses so `BELOW_NORMAL` `dstorage` workers can preempt `NORMAL` spinners.
pub fn parse_w5_worker_wait_mode(spec: Option<&str>) -> u8 {
    match spec.map(str::trim) {
        Some("1") | Some("on") | Some("true") | Some("yield") => 1,
        Some("2") | Some("sleep") => 2,
        _ => 0,
    }
}

fn w5_worker_wait_env() -> u8 {
    parse_w5_worker_wait_mode(std::env::var("VICTORY_W5_WORKER_WAIT").ok().as_deref())
}

/// Parses `VICTORY_W5_AUDIO_NTCLEAR`:
/// - `0` / unset / `"off"` (default): disabled (`+0x4d9f670` untouched).
/// - `1` / `"on"` / `"true"`: replaces `audMixer::ClearSingleSubmixBuffer` (`+0x4d9f670 -> +0x4d9f6c0`
///   `32x vmovntps + sfence` cache-evicting zeroing) with normal L1/L2-cached 1024-byte zero stores.
pub fn parse_w5_audio_ntclear_mode(spec: Option<&str>) -> u8 {
    match spec.map(str::trim) {
        Some("1") | Some("on") | Some("true") => 1,
        _ => 0,
    }
}

fn w5_audio_ntclear_env() -> u8 {
    parse_w5_audio_ntclear_mode(std::env::var("VICTORY_W5_AUDIO_NTCLEAR").ok().as_deref())
}

/// Parses `VICTORY_W6_ENGINE_DIRTY` / `VICTORY_W6_ENGINE_DIRTY_VERIFY` (`0`/unset = OFF default).
pub fn parse_w6_engine_dirty_flag(spec: Option<&str>) -> bool {
    matches!(
        spec.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1") | Some("on") | Some("true")
    )
}

fn w6_engine_dirty_env() -> bool {
    parse_w6_engine_dirty_flag(std::env::var("VICTORY_W6_ENGINE_DIRTY").ok().as_deref())
}

fn w6_engine_dirty_verify_env() -> bool {
    parse_w6_engine_dirty_flag(std::env::var("VICTORY_W6_ENGINE_DIRTY_VERIFY").ok().as_deref())
}

/// Exact match for RAGE 9's 56-bit wrap-safe fence predicate (`+0x10a330` and inline at
/// `+0x4fb0b2d` / `+0x4fb0bed`): returns `true` iff `cur >= target` modulo `2^56`
/// (i.e. bit 55 of `cur.wrapping_sub(target)` is `0`).
/// Callers MUST check `cur == u64::MAX` (device-removed sentinel) BEFORE calling this!
#[inline]
pub const fn rage_fence_reached(cur: u64, target: u64) -> bool {
    (cur.wrapping_sub(target) & (1u64 << 55)) == 0
}

const MIN_USER_VA: usize = 0x0001_0000;
const MAX_USER_VA: usize = 0x0000_7FFF_FFFE_FFFF;
static VERIFIED_FENCE_PAGES: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];

#[inline]
const fn is_valid_aligned_user_va(addr: usize, size: usize, align: usize) -> bool {
    if addr < MIN_USER_VA || !addr.is_multiple_of(align) {
        return false;
    }
    match addr.checked_add(size.saturating_sub(1)) {
        Some(last) => last <= MAX_USER_VA,
        None => false,
    }
}

/// Validates via a lock-free 8-entry page cache over `VirtualQuery` that `fence_va..fence_va+8`
/// lies in a canonical user-mode `MEM_COMMIT` readable page without `PAGE_GUARD` or `PAGE_NOACCESS`.
fn is_readable_fence_va(fence_va: usize) -> bool {
    if !is_valid_aligned_user_va(fence_va, size_of::<u64>(), align_of::<u64>()) {
        return false;
    }
    let page = fence_va & !0xFFF;
    let slot = (page >> 12).wrapping_mul(0x9E37_79B9) & (VERIFIED_FENCE_PAGES.len() - 1);
    if VERIFIED_FENCE_PAGES[slot].load(Ordering::Relaxed) == page {
        return true;
    }
    // SAFETY: `mbi` is plain zero-initialized data populated by `VirtualQuery`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: querying virtual memory state of our own user-mode address space.
    let queried = unsafe {
        VirtualQuery(
            fence_va as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried == 0 || mbi.State != MEM_COMMIT {
        return false;
    }
    let prot = mbi.Protect;
    if (prot & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return false;
    }
    let readable = matches!(
        prot & 0xFF,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
    );
    if readable {
        VERIFIED_FENCE_PAGES[slot].store(page, Ordering::Relaxed);
    }
    readable
}

static VERIFIED_AUD_PAGES: [AtomicUsize; 4096] = [const { AtomicUsize::new(0) }; 4096];

fn is_writable_aud_page(page: usize) -> bool {
    let mask = VERIFIED_AUD_PAGES.len() - 1;
    let hash_slot = |p: usize| ((p >> 12).wrapping_mul(0x9E37_79B9_7F4A_7C15)) & mask;
    let cached = VERIFIED_AUD_PAGES[hash_slot(page)].load(Ordering::Relaxed);
    if (cached & !0xFFF) == page && (cached & 3) != 0 {
        return (cached & 3) == 1;
    }
    // SAFETY: `mbi` is plain zero-initialized data populated by `VirtualQuery`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: querying virtual memory state of our own user-mode address space.
    let queried = unsafe {
        VirtualQuery(
            page as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried == 0 || mbi.State != MEM_COMMIT {
        VERIFIED_AUD_PAGES[hash_slot(page)].store(page | 2, Ordering::Relaxed);
        return false;
    }
    let prot = mbi.Protect;
    let writable = (prot & (PAGE_GUARD | PAGE_NOACCESS)) == 0
        && matches!(
            prot & 0xFF,
            PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE
        );
    let tag = if writable { 1usize } else { 2usize };
    let r_base = (mbi.BaseAddress as usize) & !0xFFF;
    let r_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize) & !0xFFF;
    let seed_from = page.saturating_sub(16 * 4096).max(r_base);
    let seed_to = page.saturating_add(48 * 4096).min(r_end);
    let mut cur = seed_from;
    while cur < seed_to {
        VERIFIED_AUD_PAGES[hash_slot(cur)].store(cur | tag, Ordering::Relaxed);
        cur = cur.saturating_add(4096);
    }
    VERIFIED_AUD_PAGES[hash_slot(page)].store(page | tag, Ordering::Relaxed);
    writable
}

/// Validates via a lock-free 64-entry page cache over `VirtualQuery` that `dst..dst+1024`
/// is a 32-byte aligned canonical user-mode writable allocation without `PAGE_GUARD`.
fn is_writable_submix_buf_va(dst: usize) -> bool {
    const SUBMIX_BYTES: usize = 1024;
    if !is_valid_aligned_user_va(dst, SUBMIX_BYTES, 32) {
        return false;
    }
    let start_page = dst & !0xFFF;
    let end_page = (dst + SUBMIX_BYTES - 1) & !0xFFF;
    is_writable_aud_page(start_page) && (end_page == start_page || is_writable_aud_page(end_page))
}

/// Pure byte-patch builder for `+0x43c38dc` (`mov dword ptr [0x149c3d660], 5`).
/// Verifies opcode (`C7 05`), RIP-relative displacement to `global_rva` (`0x9c3d660`),
/// and stock immediate `5u32`, then encodes `target_workers.min(5)` (`TRAP-03` hard guard:
/// NEVER encodes `> 5` for `dword_149C3D660`!).
pub fn build_subrender_workers_init_patch(
    site_rva: usize,
    global_rva: usize,
    insn: &[u8],
    target_workers: u32,
) -> Result<[u8; 10]> {
    if target_workers == 0 {
        bail!("target_workers must be >= 1");
    }
    let clamped = if target_workers > sdk::SUBRENDER_MAX_WORKERS {
        eprintln!(
            "VIctory: subrender target_workers={target_workers} clamped to {} (TRAP-03 .bss guard)",
            sdk::SUBRENDER_MAX_WORKERS
        );
        tracing::warn!(
            requested = target_workers,
            clamped = sdk::SUBRENDER_MAX_WORKERS,
            "rage_hook: subrender patch builder clamped target_workers to <= 5 (TRAP-03)"
        );
        sdk::SUBRENDER_MAX_WORKERS
    } else {
        target_workers
    };
    let [b0, b1, d0, d1, d2, d3, i0, i1, i2, i3] = <[u8; 10]>::try_from(insn)
        .map_err(|_| anyhow::anyhow!("expected 10-byte init insn, got {}", insn.len()))?;
    if b0 != 0xC7 || b1 != 0x05 {
        bail!("unexpected opcode bytes ({b0:#04x}, {b1:#04x}) at {site_rva:#x}");
    }
    let disp = i32::from_le_bytes([d0, d1, d2, d3]);
    let rip_target = site_rva
        .checked_add(10)
        .and_then(|next| next.checked_add_signed(disp as isize));
    if rip_target != Some(global_rva) {
        bail!("RIP target mismatch at {site_rva:#x}: got {rip_target:#x?}, expected {global_rva:#x}");
    }
    let cur_imm = u32::from_le_bytes([i0, i1, i2, i3]);
    if cur_imm != 5 {
        bail!(
            "expected stock immediate 5 at {:#x}, found {cur_imm}",
            site_rva + sdk::SUBRENDER_WORKER_IMM_OFFSET
        );
    }
    let [n0, n1, n2, n3] = clamped.to_le_bytes();
    Ok([b0, b1, d0, d1, d2, d3, n0, n1, n2, n3])
}

/// Pure byte-patch builder for `+0x43c3977` (`mov dword ptr [rsp+20h], 0x1F00`).
/// Verifies the exact 8-byte original sequence `[0xC7, 0x44, 0x24, 0x20, 0x00, 0x1F, 0x00, 0x00]`
/// and replaces the invalid Xbox Cluster 1 mask `0x00001F00` with `0xFFFFFFFF`.
pub fn build_subrender_affinity_mask_patch(insn: &[u8]) -> Result<[u8; 8]> {
    if insn != sdk::SUBRENDER_AFFINITY_MASK_STOCK {
        bail!(
            "unexpected subrender affinity mask bytes {:02x?} (expected {:02x?})",
            insn,
            sdk::SUBRENDER_AFFINITY_MASK_STOCK
        );
    }
    Ok(sdk::SUBRENDER_AFFINITY_MASK_UNCONSTRAINED)
}

/// Validates and patches the 4-byte immediate `5u32 -> min(target_workers, 5)` inside the 10-byte
/// RIP-relative immediate store at `site_rva` (`+0x43c38dc`, immediate at `+0x43c38e2`)
/// targeting `global_rva` (`0x9c3d660`).
///
/// # Safety
/// No title thread may be executing `base + site_rva` concurrently.
#[cfg(test)]
unsafe fn apply_subrender_workers_init_patch_at(
    base: usize,
    site_rva: usize,
    global_rva: usize,
    target_workers: u32,
) -> Result<()> {
    if !is_executable_text_rva(site_rva, 10) {
        bail!("init site RVA {site_rva:#x} is outside verified executable .text");
    }
    let site_va = base.checked_add(site_rva).ok_or_else(|| anyhow::anyhow!("site VA overflow"))?;
    let insn = read_safe_bytes(site_va, 10)
        .ok_or_else(|| anyhow::anyhow!("init site at {site_rva:#x} unreadable"))?;
    let patched = build_subrender_workers_init_patch(site_rva, global_rva, &insn, target_workers)?;
    let imm_va = site_va + sdk::SUBRENDER_WORKER_IMM_OFFSET;
    // SAFETY: caller guarantees single-threaded startup before title threads run; 4-byte patch inside verified `.text`.
    unsafe {
        let mut old = 0u32;
        if VirtualProtect(imm_va as *const c_void, 4, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            bail!("VirtualProtect(subrender imm RWX) failed: {}", std::io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(patched[6..10].as_ptr(), imm_va as *mut u8, 4);
        VirtualProtect(imm_va as *const c_void, 4, old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), imm_va as *const c_void, 4);
    }
    Ok(())
}

/// Transactionally validates BOTH `+0x43c38dc` (`dword_149C3D660 = 5`, `TRAP-03` clamped `1..=5`)
/// AND `+0x43c3977` (`mov [rsp+20h], 0x1F00` -> `0xFFFFFFFF`) before writing either site,
/// returning the effective clamped worker count (`1..=5`).
///
/// # Safety
/// No title thread may be executing `base + init_site_rva` or `base + mask_site_rva` concurrently.
unsafe fn apply_subrender_workers_and_affinity_patches_at(
    base: usize,
    init_site_rva: usize,
    global_rva: usize,
    mask_site_rva: usize,
    target_workers: u32,
) -> Result<u32> {
    if !is_executable_text_rva(init_site_rva, 10) {
        bail!("init site RVA {init_site_rva:#x} is outside verified executable .text");
    }
    if !is_executable_text_rva(mask_site_rva, 8) {
        bail!("affinity mask site RVA {mask_site_rva:#x} is outside verified executable .text");
    }
    let init_va = base
        .checked_add(init_site_rva)
        .ok_or_else(|| anyhow::anyhow!("init site VA overflow"))?;
    let mask_va = base
        .checked_add(mask_site_rva)
        .ok_or_else(|| anyhow::anyhow!("affinity mask site VA overflow"))?;
    let init_insn = read_safe_bytes(init_va, 10)
        .ok_or_else(|| anyhow::anyhow!("init site at {init_site_rva:#x} unreadable"))?;
    let mask_insn = read_safe_bytes(mask_va, 8)
        .ok_or_else(|| anyhow::anyhow!("affinity mask site at {mask_site_rva:#x} unreadable"))?;

    let patched_init =
        build_subrender_workers_init_patch(init_site_rva, global_rva, &init_insn, target_workers)?;
    let patched_mask = build_subrender_affinity_mask_patch(&mask_insn)?;
    let applied_workers =
        u32::from_le_bytes([patched_init[6], patched_init[7], patched_init[8], patched_init[9]]);

    let imm_va = init_va + sdk::SUBRENDER_WORKER_IMM_OFFSET;
    let mask_imm_va = mask_va + sdk::SUBRENDER_AFFINITY_MASK_IMM_OFFSET;
    // SAFETY: both sites passed `.text` and exact original-byte checks above while single-threaded.
    unsafe {
        let mut old_init = 0u32;
        if VirtualProtect(imm_va as *const c_void, 4, PAGE_EXECUTE_READWRITE, &mut old_init) == 0 {
            bail!(
                "VirtualProtect(subrender imm RWX) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        std::ptr::copy_nonoverlapping(patched_init[6..10].as_ptr(), imm_va as *mut u8, 4);
        VirtualProtect(imm_va as *const c_void, 4, old_init, &mut old_init);
        FlushInstructionCache(GetCurrentProcess(), imm_va as *const c_void, 4);

        let mut old_mask = 0u32;
        if VirtualProtect(mask_imm_va as *const c_void, 4, PAGE_EXECUTE_READWRITE, &mut old_mask)
            == 0
        {
            bail!(
                "VirtualProtect(subrender mask RWX) failed: {}",
                std::io::Error::last_os_error()
            );
        }
        std::ptr::copy_nonoverlapping(patched_mask[4..8].as_ptr(), mask_imm_va as *mut u8, 4);
        VirtualProtect(mask_imm_va as *const c_void, 4, old_mask, &mut old_mask);
        FlushInstructionCache(GetCurrentProcess(), mask_imm_va as *const c_void, 4);
    }
    Ok(applied_workers)
}

/// Skip-detour gate for `WaitForQueueFence` (`+0x4fb0ad0`).
/// Returns `1` when handled (skipping the native yield/sleep wait loop),
/// or `0` to fall through to native `+0x4fb0ad0` (when disabled, custom predicate, `u64::MAX`
/// device-removed sentinel, invalid VA, or `>= 250 ms` hang-watchdog threshold).
///
/// Serves both `VICTORY_W2_FENCE_WAIT` (`1|2`) and `[LIM-09]` `VICTORY_CAP_FENCE_SPIN` (`1..=1000`)
/// through one verified hook on `+0x4fb0ad0` (zero duplicate detours).
unsafe extern "C" fn on_wait_queue_fence_gate(regs: *mut Regs) -> u8 {
    if !FENCE_WAIT_HOOK.is_enabled() {
        FENCE_WAIT_HOOK.record_call(false, None);
        return 0;
    }
    let mode = W2_FENCE_WAIT_MODE.load(Ordering::Relaxed);
    let cap_spin = W2_CAP_FENCE_SPIN.load(Ordering::Relaxed);
    if mode == 0 && cap_spin == 0 {
        FENCE_WAIT_HOOK.record_call(false, None);
        return 0;
    }
    // When `VICTORY_W2_FENCE_WAIT=0` and `VICTORY_CAP_FENCE_SPIN=N`, intercept only the unbounded
    // `spin_only != 0` (`Sleep(0)` / `SwitchToThread`) hot-spin path (`effective_mode = 2`),
    // leaving `spin_only == 0` (`Sleep(1)` at `+0x4fb0d8e`) native.
    let effective_mode = if mode != 0 { mode } else { 2 };
    // SAFETY: valid saved register frame from `build_skip_detour_thunk`.
    let r = unsafe { &*regs };
    let fence_ptr = r.rcx as usize;
    let target = r.rdx;
    let pred_ptr = r.r8 as usize;
    let spin_only = (r.r9 & 0xFF) as u8;
    let orig_ret = r.ret;

    if effective_mode == 2 && spin_only == 0 {
        W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
        FENCE_WAIT_HOOK.record_call(false, None);
        return 0;
    }
    if !is_valid_aligned_user_va(fence_ptr, 8, 8) || !is_valid_aligned_user_va(pred_ptr, 16, 8) {
        W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    // SAFETY: `pred_ptr` (`r8`) is the 16-byte stack predicate descriptor `[ctx, fn_ptr]`
    // constructed by `grcQueueFence::WaitValue` (`+0x4fb0a97`) and read at `+0x4fb0aef`.
    let (pred_ctx, pred_fn) = unsafe { (*(pred_ptr as *const u64), *((pred_ptr + 8) as *const usize)) };
    if pred_ctx != 0 || pred_fn != base.wrapping_add(sdk::FN_FENCE_DEFAULT_PRED) {
        W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
        FENCE_WAIT_HOOK.record_call(false, None);
        return 0;
    }
    // SAFETY: `fence_ptr` (`rcx`) is the `ID3D12FenceX` COM object pointer read at `+0x4fb0ae0`.
    let vtable = unsafe { *(fence_ptr as *const usize) };
    if !is_valid_aligned_user_va(vtable, 0x68, 8) {
        W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    // SAFETY: vtable slot 12 (byte offset `+0x60`) of `ID3D12FenceX` is `GetGpuVirtualAddress(this) -> u64`.
    let get_gpu_va_fn = unsafe { *((vtable + 0x60) as *const usize) };
    if !is_valid_aligned_user_va(get_gpu_va_fn, 1, 1) {
        W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    // SAFETY: calling `ID3D12FenceX::GetGpuVirtualAddress(fence_ptr)` with exact COM ABI.
    let get_gpu_va: unsafe extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(get_gpu_va_fn) };
    // SAFETY: valid `ID3D12FenceX*` instance.
    let fence_va = unsafe { get_gpu_va(fence_ptr) } as usize;
    if !is_readable_fence_va(fence_va) {
        W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    // SAFETY: `fence_va` was verified as a committed, readable 8-byte aligned user-mode `AtomicU64`.
    let atom = unsafe { &*(fence_va as *const AtomicU64) };
    let mut cur = atom.load(Ordering::Acquire);
    if cur == u64::MAX {
        W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
        return 0;
    }
    if rage_fence_reached(cur, target) {
        W2_FENCE_FAST_DONE.fetch_add(1, Ordering::Relaxed);
        FENCE_WAIT_HOOK.record_call(true, Some(0));
        record_profile_timing(10, orig_ret, 0);
        return 1;
    }
    let spin_limit = if cap_spin > 0 {
        cap_spin.clamp(sdk::CAP_FENCE_SPIN_MIN, sdk::CAP_FENCE_SPIN_MAX)
    } else {
        32
    };
    for _ in 0..spin_limit {
        std::hint::spin_loop();
        cur = atom.load(Ordering::Acquire);
        if cur == u64::MAX {
            W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        if rage_fence_reached(cur, target) {
            W2_FENCE_FAST_DONE.fetch_add(1, Ordering::Relaxed);
            FENCE_WAIT_HOOK.record_call(true, Some(0));
            record_profile_timing(10, orig_ret, 0);
            return 1;
        }
    }
    let t0 = Instant::now();
    loop {
        if !FENCE_WAIT_HOOK.is_enabled()
            || (W2_FENCE_WAIT_MODE.load(Ordering::Relaxed) == 0
                && W2_CAP_FENCE_SPIN.load(Ordering::Relaxed) == 0)
        {
            W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        if cur == u64::MAX {
            W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        if rage_fence_reached(cur, target) {
            break;
        }
        if t0.elapsed() >= Duration::from_millis(250) {
            W2_FENCE_FALLTHROUGH.fetch_add(1, Ordering::Relaxed);
            return 0;
        }
        // SAFETY: `fence_va` points to the verified 8-byte fence value woken by `WakeByAddressAll`
        // in `victory_gpu::fence::{set, written}`.
        unsafe {
            WaitOnAddress(
                (fence_va as *const u64).cast::<c_void>(),
                (&raw const cur).cast::<c_void>(),
                size_of::<u64>(),
                1,
            );
        }
        cur = atom.load(Ordering::Acquire);
    }
    let ns = t0.elapsed().as_nanos() as u64;
    W2_FENCE_WAITED_CALLS.fetch_add(1, Ordering::Relaxed);
    W2_FENCE_WAITED_NS.fetch_add(ns, Ordering::Relaxed);
    FENCE_WAIT_HOOK.record_call(true, Some(ns));
    record_profile_timing(10, orig_ret, ns);
    1
}

/// Entry hook for `fiDeviceDirectStorage::PollStatusArrayAndRetire` (`+0x4f65820`, `vtable[+0x260]`).
/// When `VICTORY_W5_WORKER_WAIT=0` and `VICTORY_TRACE!=1`, returns immediately without intercepting return address.
unsafe extern "C" fn on_dstorage_poll_before(regs: *mut Regs) {
    let trace_on = trace_stream_enabled();
    if !W5_DSTORAGE_POLL_HOOK.is_enabled()
        || (W5_WORKER_WAIT_MODE.load(Ordering::Relaxed) == 0 && !trace_on)
    {
        DSTORAGE_CONSEC_MISSES.with(|c| c.set(0));
        if trace_on {
            DSTORAGE_POLL_STREAK.with(|s| s.set(None));
        }
        W5_DSTORAGE_POLL_HOOK.record_call(false, None);
        return;
    }
    let stub = W5_DSTORAGE_POLL_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        // SAFETY: valid saved register frame on entry to `sub_144F65820`.
        let r = unsafe { &mut *regs };
        DSTORAGE_POLL_STACK.with(|s| s.borrow_mut().push(r.ret));
        r.ret = stub as u64;
    } else {
        W5_DSTORAGE_POLL_HOOK.record_call(false, None);
    }
}

/// Return hook for `fiDeviceDirectStorage::PollStatusArrayAndRetire` (`+0x4f65820`).
/// Resets consecutive miss state on `al != 0`, and applies bounded SMT `pause` + yield
/// backoff after `32` consecutive `al == 0` polls inside `0x4f657a0` / `0x65c0`.
unsafe extern "C" fn on_dstorage_poll_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    let Some(orig) = DSTORAGE_POLL_STACK.with(|s| s.borrow_mut().pop()) else {
        return;
    };
    // SAFETY: writable return-address slot provided by `make_return_stub`.
    unsafe { *ret_slot = orig };
    // SAFETY: `rax_ptr` points to saved `rax` in `make_return_stub`.
    let al = (unsafe { *rax_ptr } & 0xFF) as u8;
    let trace_on = trace_stream_enabled();
    let mode = W5_WORKER_WAIT_MODE.load(Ordering::Relaxed);
    if al != 0 {
        if trace_on
            && let Some(streak) = DSTORAGE_POLL_STREAK.with(|s| s.take())
        {
            let now = Instant::now();
            let dur = if now.saturating_duration_since(streak.last_poll) <= Duration::from_millis(50) {
                now.saturating_duration_since(streak.start)
            } else {
                streak.last_poll.saturating_duration_since(streak.start)
            };
            let wait_ms = dur.as_secs_f64() * 1000.0;
            if streak.misses >= 2 && wait_ms >= 200.0 {
                // SAFETY: plain TEB read on current thread.
                let tid = unsafe { GetCurrentThreadId() };
                let (fn_rva, caller_rva) = resolve_va_to_rvas(streak.caller_va);
                emit_stream_freeze(StreamFreezeEvent {
                    kind: "DSTORAGE_POLL_WAIT",
                    wait_ms,
                    tid,
                    fn_rva,
                    caller_rva,
                    present_frames: 0,
                });
            }
        }
        DSTORAGE_CONSEC_MISSES.with(|c| c.set(0));
        if mode > 0 && W5_DSTORAGE_POLL_HOOK.is_enabled() {
            W5_WORKER_FAST_DONE.fetch_add(1, Ordering::Relaxed);
            W5_DSTORAGE_POLL_HOOK.record_call(true, Some(0));
        } else {
            W5_DSTORAGE_POLL_HOOK.record_call(false, None);
        }
        return;
    }
    if trace_on {
        let now = Instant::now();
        DSTORAGE_POLL_STREAK.with(|slot| match slot.get() {
            Some(mut prev)
                if now.saturating_duration_since(prev.last_poll) <= Duration::from_millis(50) =>
            {
                prev.last_poll = now;
                prev.misses = prev.misses.saturating_add(1);
                slot.set(Some(prev));
            }
            prev_opt => {
                if let Some(prev) = prev_opt {
                    let dur = prev.last_poll.saturating_duration_since(prev.start);
                    let wait_ms = dur.as_secs_f64() * 1000.0;
                    if prev.misses >= 2 && wait_ms >= 200.0 {
                        // SAFETY: plain TEB read on current thread.
                        let tid = unsafe { GetCurrentThreadId() };
                        let (fn_rva, caller_rva) = resolve_va_to_rvas(prev.caller_va);
                        emit_stream_freeze(StreamFreezeEvent {
                            kind: "DSTORAGE_POLL_WAIT",
                            wait_ms,
                            tid,
                            fn_rva,
                            caller_rva,
                            present_frames: 0,
                        });
                    }
                }
                slot.set(Some(PollMissStreak {
                    start: now,
                    last_poll: now,
                    misses: 1,
                    caller_va: orig,
                }));
            }
        });
    }
    if mode == 0 || !W5_DSTORAGE_POLL_HOOK.is_enabled() {
        DSTORAGE_CONSEC_MISSES.with(|c| c.set(0));
        W5_DSTORAGE_POLL_HOOK.record_call(false, None);
        return;
    }
    let misses = DSTORAGE_CONSEC_MISSES.with(|c| {
        let next = c.get().saturating_add(1);
        c.set(next);
        next
    });
    if misses <= 32 {
        W5_DSTORAGE_POLL_HOOK.record_call(true, Some(0));
        return;
    }
    let t0 = Instant::now();
    W5_WORKER_BACKOFF_STEPS.fetch_add(1, Ordering::Relaxed);
    for _ in 0..64 {
        std::hint::spin_loop();
    }
    if mode >= 2 && misses.is_multiple_of(256) {
        let zero = 0u32;
        // SAFETY: 1 ms bounded kernel block on an unchanged stack word so `BELOW_NORMAL`
        // `dstorage` decompression workers can preempt `NORMAL` spinning title threads.
        unsafe {
            WaitOnAddress(
                (&raw const zero).cast::<c_void>(),
                (&raw const zero).cast::<c_void>(),
                size_of::<u32>(),
                1,
            );
        }
    } else if misses.is_multiple_of(16) {
        std::thread::yield_now();
    }
    let ns = t0.elapsed().as_nanos() as u64;
    W5_WORKER_WAITED_NS.fetch_add(ns, Ordering::Relaxed);
    W5_DSTORAGE_POLL_HOOK.record_call(true, Some(ns));
    record_profile_timing(11, orig, ns);
}

/// Skip-detour gate for `pgStreamer::SpinWaitFenceGte` (`+0x4da86a0`, polling `+0x65c0`).
/// Falls through (`0`) immediately when `VICTORY_W5_WORKER_WAIT=0` (unless `VICTORY_TRACE=1`) or toggled OFF live via `VICTORY_AB`.
unsafe extern "C" fn on_pgstreamer_spin_gate(regs: *mut Regs) -> u8 {
    if !W5_PGSTREAMER_SPIN_HOOK.is_enabled() {
        W5_PGSTREAMER_SPIN_HOOK.record_call(false, None);
        return 0;
    }
    let trace_on = trace_stream_enabled();
    let mut mode = W5_WORKER_WAIT_MODE.load(Ordering::Relaxed);
    if mode == 0 && !trace_on {
        W5_PGSTREAMER_SPIN_HOOK.record_call(false, None);
        return 0;
    }
    let base = IMAGE_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    let pump_addr = base.wrapping_add(sdk::FN_PGSTREAMER_PUMP_SEQ);
    if !is_valid_aligned_user_va(pump_addr, 1, 1) {
        return 0;
    }
    // SAFETY: valid saved register frame from `build_skip_detour_thunk`.
    let (target, orig_ret) = unsafe { ((*regs).rcx, (*regs).ret) };
    // SAFETY: `pump_addr` is `base + 0x65c0` (`pgStreamer::PumpAndReadCompletedSeq() -> u64`).
    let pump_fn: unsafe extern "C" fn() -> u64 = unsafe { std::mem::transmute(pump_addr) };
    // SAFETY: invoking RAGE 9's zero-arg `0x65c0` helper identically to `+0x4da86b0`.
    let mut cur = unsafe { pump_fn() };
    if cur >= target {
        // SAFETY: updating return `rax` on skip exit (`1`).
        unsafe { (*regs).rax = cur };
        if mode > 0 {
            W5_WORKER_FAST_DONE.fetch_add(1, Ordering::Relaxed);
            W5_PGSTREAMER_SPIN_HOOK.record_call(true, Some(0));
            record_profile_timing(12, orig_ret, 0);
        }
        return 1;
    }
    for _ in 0..32 {
        std::hint::spin_loop();
        // SAFETY: polling `0x65c0`.
        cur = unsafe { pump_fn() };
        if cur >= target {
            // SAFETY: updating return `rax` on skip exit (`1`).
            unsafe { (*regs).rax = cur };
            if mode > 0 {
                W5_WORKER_FAST_DONE.fetch_add(1, Ordering::Relaxed);
                W5_PGSTREAMER_SPIN_HOOK.record_call(true, Some(0));
                record_profile_timing(12, orig_ret, 0);
            }
            return 1;
        }
    }
    let t0 = Instant::now();
    let mut misses = 32u32;
    loop {
        if !W5_PGSTREAMER_SPIN_HOOK.is_enabled() {
            return 0;
        }
        mode = W5_WORKER_WAIT_MODE.load(Ordering::Relaxed);
        if mode == 0 {
            if !trace_on {
                return 0;
            }
            std::hint::spin_loop();
            // SAFETY: polling `0x65c0` with stock 1-`pause` cadence when `VICTORY_W5_WORKER_WAIT=0`.
            cur = unsafe { pump_fn() };
            if cur >= target {
                break;
            }
            continue;
        }
        misses = misses.saturating_add(1);
        W5_WORKER_BACKOFF_STEPS.fetch_add(1, Ordering::Relaxed);
        for _ in 0..64 {
            std::hint::spin_loop();
        }
        if mode >= 2 && misses.is_multiple_of(256) {
            let zero = 0u32;
            // SAFETY: 1 ms bounded kernel block on stack local allowing `BELOW_NORMAL` threads CPU time.
            unsafe {
                WaitOnAddress(
                    (&raw const zero).cast::<c_void>(),
                    (&raw const zero).cast::<c_void>(),
                    size_of::<u32>(),
                    1,
                );
            }
        } else if misses.is_multiple_of(16) {
            std::thread::yield_now();
        }
        // SAFETY: polling `0x65c0`.
        cur = unsafe { pump_fn() };
        if cur >= target {
            break;
        }
    }
    let elapsed = t0.elapsed();
    let ns = elapsed.as_nanos() as u64;
    // SAFETY: updating return `rax` on skip exit (`1`).
    unsafe { (*regs).rax = cur };
    if mode > 0 {
        W5_WORKER_WAITED_NS.fetch_add(ns, Ordering::Relaxed);
        W5_PGSTREAMER_SPIN_HOOK.record_call(true, Some(ns));
        record_profile_timing(12, orig_ret, ns);
    }
    if trace_on {
        let wait_ms = elapsed.as_secs_f64() * 1000.0;
        if wait_ms >= 200.0 {
            // SAFETY: plain TEB read on current thread.
            let tid = unsafe { GetCurrentThreadId() };
            let (fn_rva, caller_rva) = resolve_va_to_rvas(orig_ret);
            emit_stream_freeze(StreamFreezeEvent {
                kind: "PGSTREAMER_BLOCK_WAIT",
                wait_ms,
                tid,
                fn_rva,
                caller_rva,
                present_frames: 0,
            });
        }
    }
    1
}

/// Skip-detour gate for `audMixer::ClearSingleSubmixBuffer` (`+0x4d9f670`).
/// Replaces `32x vmovntps + sfence` (`+0x4d9f6c0`) with normal L1/L2-cached 1024-byte zero stores
/// on `audControllerThread` (`TIME_CRITICAL +15`) when `VICTORY_W5_AUDIO_NTCLEAR=1`.
unsafe extern "C" fn on_aud_clear_submix_gate(regs: *mut Regs) -> u8 {
    if !W5_AUD_NTCLEAR_HOOK.is_enabled() || W5_AUDIO_NTCLEAR_MODE.load(Ordering::Relaxed) == 0 {
        W5_AUD_NTCLEAR_HOOK.record_call(false, None);
        return 0;
    }
    // SAFETY: valid saved register frame from `build_skip_detour_thunk`.
    let (pool_base, edx) = unsafe { ((*regs).rcx as usize, ((*regs).rdx & 0xFFFF_FFFF) as u32) };
    if edx > 0xFFFE {
        W5_AUD_NTCLEAR_CALLS.fetch_add(1, Ordering::Relaxed);
        W5_AUD_NTCLEAR_HOOK.record_call(true, None);
        return 1;
    }
    let Some(dst) = pool_base.checked_add((edx as usize) << 10) else {
        return 0;
    };
    if !is_writable_submix_buf_va(dst) {
        return 0;
    }
    // SAFETY: `dst..dst+1024` is verified 32-byte aligned committed RW user memory; preserves
    // `rax = dst` (`+0x4d9f6ab: lea rax, [rcx + rdx*4]`) and writes exact `1024` zero bytes.
    unsafe {
        std::ptr::write_bytes(dst as *mut u8, 0, 1024);
        (*regs).rax = dst as u64;
    }
    W5_AUD_NTCLEAR_CALLS.fetch_add(1, Ordering::Relaxed);
    W5_AUD_NTCLEAR_HOOK.record_call(true, None);
    1
}

thread_local! {
    /// Nesting depth of active BVH profiler hooks on the current thread so
    /// `spike_attr::add_bvh_us` accounts exclusive top-level wall time instead
    /// of double-counting nested `bvh_build_2`/`bvh_rehydrate_2`/`bvh_copy_2`
    /// calls inside `bvh_job_update` (which inflated `[SPIKE] bvh=` up to 2.0x).
    /// Individual `HookSlot` timers (`avg_ns`/`max_ns`) remain fully per-hook.
    static BVH_SPIKE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

#[inline]
fn bvh_spike_enter() {
    BVH_SPIKE_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
}

#[inline]
fn bvh_spike_leave(ns: u64) {
    let outermost = BVH_SPIKE_DEPTH.with(|d| {
        let next = d.get().saturating_sub(1);
        d.set(next);
        next == 0
    });
    if outermost {
        victory_core::larp_bus::spike_attr::add_bvh_us(ns / 1000);
    }
}

unsafe extern "C" fn on_bvh_build_1_before(regs: *mut Regs) {
    if !BVH_BUILD_1_HOOK.is_enabled() {
        BVH_BUILD_1_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_140FE4E50`.
    let r = unsafe { &mut *regs };
    if BVH_EARLY_EXIT.load(Ordering::Relaxed) {
        // SAFETY: 5th argument (`u32 count`) at `[entry_rsp + 0x28]`, verified at `+0xfe4e6b`.
        let count_ptr = unsafe { stack_arg_ptr::<u32>(regs, 0) };
        // SAFETY: `count_ptr` points to live Win64 caller stack arg #5.
        let count = unsafe { *count_ptr };
        if count != 0 {
            // SAFETY: overwriting stack arg #5 with `0` triggers RAGE 9's clean early return.
            unsafe { *count_ptr = 0 };
            BVH_SKIPPED_BATCHES.fetch_add(1, Ordering::Relaxed);
            BVH_SKIPPED_DESCS.fetch_add(u64::from(count), Ordering::Relaxed);
        }
    }
    let stub = BVH_BUILD_1_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        bvh_spike_enter();
        BVH_1_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        BVH_BUILD_1_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_bvh_build_1_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = BVH_1_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        BVH_BUILD_1_HOOK.record_call(true, Some(ns));
        record_profile_timing(2, orig, ns);
        bvh_spike_leave(ns);
    }
}

unsafe extern "C" fn on_bvh_build_2_before(regs: *mut Regs) {
    if !BVH_BUILD_2_HOOK.is_enabled() {
        BVH_BUILD_2_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_142490110`.
    let r = unsafe { &mut *regs };
    if BVH_EARLY_EXIT.load(Ordering::Relaxed) {
        // SAFETY: 5th argument (`u32 count`) at `[entry_rsp + 0x28]`, verified at `+0x249012b`.
        let count_ptr = unsafe { stack_arg_ptr::<u32>(regs, 0) };
        // SAFETY: `count_ptr` points to live Win64 caller stack arg #5.
        let count = unsafe { *count_ptr };
        if count != 0 {
            // SAFETY: overwriting stack arg #5 with `0` triggers RAGE 9's clean early return.
            unsafe { *count_ptr = 0 };
            BVH_SKIPPED_BATCHES.fetch_add(1, Ordering::Relaxed);
            BVH_SKIPPED_DESCS.fetch_add(u64::from(count), Ordering::Relaxed);
        }
    }
    let stub = BVH_BUILD_2_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        bvh_spike_enter();
        BVH_2_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        BVH_BUILD_2_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_bvh_build_2_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = BVH_2_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        BVH_BUILD_2_HOOK.record_call(true, Some(ns));
        record_profile_timing(3, orig, ns);
        bvh_spike_leave(ns);
    }
}

unsafe extern "C" fn on_bvh_rehydrate_1_before(regs: *mut Regs) {
    if !BVH_REHYDRATE_1_HOOK.is_enabled() {
        BVH_REHYDRATE_1_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_140EA6C60`.
    let r = unsafe { &mut *regs };
    if BVH_EARLY_EXIT.load(Ordering::Relaxed) {
        // SAFETY: 5th arg (`u32 count`) at `[entry_rsp+0x28]`, verified at `+0xea6c73`.
        let count_ptr = unsafe { stack_arg_ptr::<u32>(regs, 0) };
        // SAFETY: valid Win64 stack arg #5.
        let count = unsafe { *count_ptr };
        if count != 0 {
            // SAFETY: setting `count = 0` routes to native early return.
            unsafe { *count_ptr = 0 };
            BVH_REHYDRATE_SKIPPED_BATCHES.fetch_add(1, Ordering::Relaxed);
            BVH_REHYDRATE_SKIPPED_DESCS.fetch_add(u64::from(count), Ordering::Relaxed);
        }
    }
    let stub = BVH_REHYDRATE_1_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        bvh_spike_enter();
        BVH_REHYD_1_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        BVH_REHYDRATE_1_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_bvh_rehydrate_1_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = BVH_REHYD_1_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        BVH_REHYDRATE_1_HOOK.record_call(true, Some(ns));
        record_profile_timing(4, orig, ns);
        bvh_spike_leave(ns);
    }
}

unsafe extern "C" fn on_bvh_rehydrate_2_before(regs: *mut Regs) {
    if !BVH_REHYDRATE_2_HOOK.is_enabled() {
        BVH_REHYDRATE_2_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_142490A20`.
    let r = unsafe { &mut *regs };
    if BVH_EARLY_EXIT.load(Ordering::Relaxed) {
        // SAFETY: 5th arg (`u32 count`) at `[entry_rsp+0x28]`, verified at `+0x2490a33`.
        let count_ptr = unsafe { stack_arg_ptr::<u32>(regs, 0) };
        // SAFETY: valid Win64 stack arg #5.
        let count = unsafe { *count_ptr };
        if count != 0 {
            // SAFETY: setting `count = 0` routes to native early return.
            unsafe { *count_ptr = 0 };
            BVH_REHYDRATE_SKIPPED_BATCHES.fetch_add(1, Ordering::Relaxed);
            BVH_REHYDRATE_SKIPPED_DESCS.fetch_add(u64::from(count), Ordering::Relaxed);
        }
    }
    let stub = BVH_REHYDRATE_2_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        bvh_spike_enter();
        BVH_REHYD_2_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        BVH_REHYDRATE_2_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_bvh_rehydrate_2_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = BVH_REHYD_2_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        BVH_REHYDRATE_2_HOOK.record_call(true, Some(ns));
        record_profile_timing(5, orig, ns);
        bvh_spike_leave(ns);
    }
}

unsafe extern "C" fn on_bvh_copy_1_before(regs: *mut Regs) {
    if !BVH_COPY_1_HOOK.is_enabled() {
        BVH_COPY_1_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_140BD96A0`.
    let r = unsafe { &mut *regs };
    if BVH_EARLY_EXIT.load(Ordering::Relaxed) {
        let count = r.r9 as u32;
        if count != 0 {
            r.r9 = 0;
            BVH_COPY_SKIPPED_BATCHES.fetch_add(1, Ordering::Relaxed);
            BVH_COPY_SKIPPED_DESCS.fetch_add(u64::from(count), Ordering::Relaxed);
        }
    }
    let stub = BVH_COPY_1_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        bvh_spike_enter();
        BVH_COPY_1_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        BVH_COPY_1_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_bvh_copy_1_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = BVH_COPY_1_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        BVH_COPY_1_HOOK.record_call(true, Some(ns));
        record_profile_timing(6, orig, ns);
        bvh_spike_leave(ns);
    }
}

unsafe extern "C" fn on_bvh_copy_2_before(regs: *mut Regs) {
    if !BVH_COPY_2_HOOK.is_enabled() {
        BVH_COPY_2_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_1424908F0`.
    let r = unsafe { &mut *regs };
    if BVH_EARLY_EXIT.load(Ordering::Relaxed) {
        let count = r.r9 as u32;
        if count != 0 {
            r.r9 = 0;
            BVH_COPY_SKIPPED_BATCHES.fetch_add(1, Ordering::Relaxed);
            BVH_COPY_SKIPPED_DESCS.fetch_add(u64::from(count), Ordering::Relaxed);
        }
    }
    let stub = BVH_COPY_2_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        bvh_spike_enter();
        BVH_COPY_2_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        BVH_COPY_2_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_bvh_copy_2_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = BVH_COPY_2_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        BVH_COPY_2_HOOK.record_call(true, Some(ns));
        record_profile_timing(7, orig, ns);
        bvh_spike_leave(ns);
    }
}

unsafe extern "C" fn on_bvh_job_update_before(regs: *mut Regs) {
    if !BVH_JOB_UPDATE_HOOK.is_enabled() {
        BVH_JOB_UPDATE_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_1416EF290`.
    let r = unsafe { &mut *regs };
    if BVH_JOB_SKIP.load(Ordering::Relaxed) && (r.rcx & 0xFF) != 0 {
        r.rcx = 0;
        BVH_JOB_UPDATE_SKIPPED.fetch_add(1, Ordering::Relaxed);
    }
    let stub = BVH_JOB_UPDATE_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        bvh_spike_enter();
        BVH_JOB_UPDATE_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        BVH_JOB_UPDATE_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_bvh_job_update_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = BVH_JOB_UPDATE_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        BVH_JOB_UPDATE_HOOK.record_call(true, Some(ns));
        record_profile_timing(8, orig, ns);
        bvh_spike_leave(ns);
    }
}

// ---------------------------------------------------------------------------
// W6: Engine-Driven CPU -> GPU Dirty Writer Hooks (`dirty_hints::GLOBAL_TRACKER`)
// ---------------------------------------------------------------------------

const W6_MAX_TRACKED_ALLOC: usize = 256 << 20;

/// Reads exact fixed bytes `[u8; N]` onto stack when `[addr, addr + N)` lies within
/// committed readable user memory (zero heap allocation).
#[inline]
fn w6_safe_read<const N: usize>(addr: usize) -> Option<[u8; N]> {
    if N == 0 || addr < MIN_USER_VA {
        return None;
    }
    let end = addr.checked_add(N)?;
    if end.saturating_sub(1) > MAX_USER_VA {
        return None;
    }
    // SAFETY: zeroed plain C struct populated by `VirtualQuery`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: querying memory protection of our own address space.
    if unsafe { VirtualQuery(addr as *const c_void, &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0
        || mbi.State != MEM_COMMIT
        || (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0
    {
        return None;
    }
    let readable = matches!(
        mbi.Protect & 0xFF,
        PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE
    );
    if !readable {
        return None;
    }
    let region_end = (mbi.BaseAddress as usize).checked_add(mbi.RegionSize)?;
    if region_end >= end {
        let mut out = [0u8; N];
        // SAFETY: `[addr, addr + N)` verified committed & readable in one region.
        unsafe { std::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), N) };
        return Some(out);
    }
    let vec = read_safe_region(addr, N)?;
    let mut out = [0u8; N];
    out.copy_from_slice(&vec);
    Some(out)
}

#[inline]
fn w6_read_u8(addr: usize) -> Option<u8> {
    w6_safe_read::<1>(addr).map(|b| b[0])
}

#[inline]
fn w6_read_u32(addr: usize) -> Option<u32> {
    w6_safe_read::<4>(addr).map(u32::from_le_bytes)
}

#[inline]
fn w6_read_u64(addr: usize) -> Option<u64> {
    w6_safe_read::<8>(addr).map(u64::from_le_bytes)
}

#[inline]
fn w6_bounded_mark(addr: usize, len: usize) {
    if (MIN_USER_VA..MAX_USER_VA).contains(&addr) && len > 0 && len <= W6_MAX_TRACKED_ALLOC {
        dirty_hints::mark_dirty_range(addr, len);
        if victory_core::fed_heap::is_enabled() {
            victory_core::fed_heap::mark_range(addr, len);
        }
    }
}

/// Computes `(start_offset, byte_len)` for RAGE 9 descriptor table copy (`0x4d9efd0` / `0x4eec8e0`).
/// Fast-path avoids extra scanning whenever `[dst, dst + 0x8000)` lies inside a single 64 KiB
/// bitmap chunk; straddling destinations scan up to 60 packed descriptor words from `template`
/// or fall back cleanly to the full `[dst, dst + 0x8000)` table span.
fn w6_desc_table_dirty_span(dst: usize, template: usize) -> (usize, usize) {
    let Some(hdr) = w6_safe_read::<16>(template) else {
        return (dst, 0x8000);
    };
    let total = usize::from(hdr[0x0b]) + usize::from(hdr[0x0d]) + usize::from(hdr[0x0f]);
    if total == 0 {
        return (dst, 0);
    }
    if (dst & 0xFFFF) <= 0x8000 {
        return (dst, 0x8000);
    }
    if total > 60 {
        return (dst, 0x8000);
    }
    let Some(raw) = read_safe_region(template + 0x18, total * 4) else {
        return (dst, 0x8000);
    };
    let mut min_off = usize::MAX;
    let mut max_end = 0usize;
    for chunk in raw.chunks_exact(4) {
        let entry = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let slot_off = ((entry >> 11) & 0x7FE0) as usize;
        min_off = min_off.min(slot_off);
        max_end = max_end.max(slot_off + 32);
    }
    if min_off < max_end {
        (dst.saturating_add(min_off), max_end - min_off)
    } else {
        (dst, 0)
    }
}

#[cold]
fn w6_resolve_pool_stride_cold(pool_idx: u32) -> u32 {
    let Some((base, size)) = image_bounds() else {
        return 0;
    };
    let slot_off = sdk::POOL_SUBALLOC_DESC_TABLE
        .saturating_add(8)
        .saturating_add((pool_idx as usize).saturating_mul(8));
    if slot_off.saturating_add(8) > size {
        return 0;
    }
    let Some(desc_ptr) = w6_read_u64(base + slot_off) else {
        return 0;
    };
    let Some(stride) = w6_read_u32(desc_ptr as usize + 0x20) else {
        return 0;
    };
    if let Some(cached) = W6_POOL_STRIDES.get(pool_idx as usize)
        && stride != 0
    {
        cached.store(stride, Ordering::Release);
    }
    stride
}

#[inline]
fn w6_pool_stride(pool_idx: u32) -> u32 {
    if let Some(slot) = W6_POOL_STRIDES.get(pool_idx as usize) {
        let cached = slot.load(Ordering::Acquire);
        if cached != 0 {
            return cached;
        }
    }
    w6_resolve_pool_stride_cold(pool_idx)
}

#[inline]
fn w6_finish_ret_alloc(
    slot: &'static HookSlot,
    slot_idx: usize,
    rax_ptr: *mut u64,
    ret_slot: *mut u64,
    orig: u64,
    bytes: usize,
    t0: Instant,
) {
    // SAFETY: writable return-address slot provided by `make_return_stub`.
    unsafe { *ret_slot = orig };
    // SAFETY: `rax_ptr` points to saved `rax` in `make_return_stub`.
    let ptr = unsafe { *rax_ptr } as usize;
    if dirty_hints::is_recording() {
        w6_bounded_mark(ptr, bytes);
    }
    let ns = t0.elapsed().as_nanos() as u64;
    slot.record_call(true, Some(ns));
    record_profile_timing(slot_idx, orig, ns);
}

unsafe extern "C" fn on_w6_ring_alloc_before(regs: *mut Regs) {
    if !W6_RING_ALLOC_CORE_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_RING_ALLOC_CORE_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_RING_ALLOC_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_RING_ALLOC_CORE_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x31e30`.
    let r = unsafe { &mut *regs };
    let bytes = (r.rcx & 0xFFFF_FFFF) as usize;
    W6_RING_ALLOC_STACK.with(|s| s.borrow_mut().push((r.ret, bytes, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_ring_alloc_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, bytes, t0)) = W6_RING_ALLOC_STACK.with(|s| s.borrow_mut().pop()) {
        w6_finish_ret_alloc(&W6_RING_ALLOC_CORE_HOOK, 14, rax_ptr, ret_slot, orig, bytes, t0);
    }
}

unsafe extern "C" fn on_w6_gfx_arena_before(regs: *mut Regs) {
    if !W6_GFX_ARENA_SUBALLOC_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_GFX_ARENA_SUBALLOC_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_GFX_ARENA_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_GFX_ARENA_SUBALLOC_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4d9f450`.
    let r = unsafe { &mut *regs };
    let bytes = (r.rdx & 0xFFFF_FFFF) as usize;
    W6_GFX_ARENA_STACK.with(|s| s.borrow_mut().push((r.ret, bytes, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_gfx_arena_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, bytes, t0)) = W6_GFX_ARENA_STACK.with(|s| s.borrow_mut().pop()) {
        w6_finish_ret_alloc(&W6_GFX_ARENA_SUBALLOC_HOOK, 15, rax_ptr, ret_slot, orig, bytes, t0);
    }
}

unsafe extern "C" fn on_w6_cs_arena_before(regs: *mut Regs) {
    if !W6_CS_ARENA_SUBALLOC_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_CS_ARENA_SUBALLOC_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_CS_ARENA_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_CS_ARENA_SUBALLOC_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4e32460`.
    let r = unsafe { &mut *regs };
    let bytes = (r.rdx & 0xFFFF_FFFF) as usize;
    W6_CS_ARENA_STACK.with(|s| s.borrow_mut().push((r.ret, bytes, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_cs_arena_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, bytes, t0)) = W6_CS_ARENA_STACK.with(|s| s.borrow_mut().pop()) {
        w6_finish_ret_alloc(&W6_CS_ARENA_SUBALLOC_HOOK, 16, rax_ptr, ret_slot, orig, bytes, t0);
    }
}

unsafe extern "C" fn on_w6_dyn_vbib_before(regs: *mut Regs) {
    if !W6_DYN_VBIB_RESERVE_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_DYN_VBIB_RESERVE_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_DYN_VBIB_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_DYN_VBIB_RESERVE_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x517a290` (`edx=count`, `r8d=stride`).
    let r = unsafe { &mut *regs };
    let count = (r.rdx & 0xFFFF_FFFF) as usize;
    let stride = (r.r8 & 0xFFFF_FFFF) as usize;
    let bytes = count.saturating_mul(stride);
    W6_DYN_VBIB_STACK.with(|s| s.borrow_mut().push((r.ret, bytes, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_dyn_vbib_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, bytes, t0)) = W6_DYN_VBIB_STACK.with(|s| s.borrow_mut().pop()) {
        w6_finish_ret_alloc(&W6_DYN_VBIB_RESERVE_HOOK, 17, rax_ptr, ret_slot, orig, bytes, t0);
    }
}

unsafe extern "C" fn on_w6_gfx_desc_table_copy_before(regs: *mut Regs) {
    if !W6_GFX_DESC_TABLE_COPY_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_GFX_DESC_TABLE_COPY_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4d9efd0` (`r8=dst`, `rdx=template`).
    let r = unsafe { &*regs };
    let (addr, len) = w6_desc_table_dirty_span(r.r8 as usize, r.rdx as usize);
    w6_bounded_mark(addr, len);
    W6_GFX_DESC_TABLE_COPY_HOOK.record_call(true, None);
    record_profile_timing(18, r.ret, 0);
}

unsafe extern "C" fn on_w6_cs_desc_table_copy_before(regs: *mut Regs) {
    if !W6_CS_DESC_TABLE_COPY_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_CS_DESC_TABLE_COPY_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4eec8e0` (`r8=dst`, `rdx=template`).
    let r = unsafe { &*regs };
    let (addr, len) = w6_desc_table_dirty_span(r.r8 as usize, r.rdx as usize);
    w6_bounded_mark(addr, len);
    W6_CS_DESC_TABLE_COPY_HOOK.record_call(true, None);
    record_profile_timing(19, r.ret, 0);
}

unsafe extern "C" fn on_w6_mat_const_before(regs: *mut Regs) {
    if !W6_MAT_CONST_ALLOC_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_MAT_CONST_ALLOC_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_MAT_CONST_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_MAT_CONST_ALLOC_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0xf9f00` (`rcx=out_slot`, `rdx=req_bytes`).
    let r = unsafe { &mut *regs };
    let blocks = ((r.rdx.wrapping_add(15)) >> 4) as i32;
    let aligned = if blocks > 0 { (blocks as usize).saturating_mul(16) } else { 0 };
    W6_MAT_CONST_STACK.with(|s| s.borrow_mut().push((r.ret, r.rcx as usize, aligned, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_mat_const_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, out_slot, bytes, t0)) = W6_MAT_CONST_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        if bytes > 0 && dirty_hints::is_recording()
            && let Some(ptr) = w6_read_u64(out_slot)
        {
            w6_bounded_mark(ptr as usize, bytes);
        }
        let ns = t0.elapsed().as_nanos() as u64;
        W6_MAT_CONST_ALLOC_HOOK.record_call(true, Some(ns));
        record_profile_timing(20, orig, ns);
    }
}

unsafe extern "C" fn on_w6_pool_suballoc_before(regs: *mut Regs) {
    if !W6_POOL_SUBALLOC_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_POOL_SUBALLOC_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_POOL_SUBALLOC_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_POOL_SUBALLOC_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4f3f960` (`ecx=pool_idx`).
    let r = unsafe { &mut *regs };
    let pool_idx = (r.rcx & 0xFFFF_FFFF) as u32;
    W6_POOL_SUBALLOC_STACK.with(|s| s.borrow_mut().push((r.ret, pool_idx, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_pool_suballoc_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, pool_idx, t0)) = W6_POOL_SUBALLOC_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        // SAFETY: `rax_ptr` points to saved `rax` in `make_return_stub`.
        let ptr = unsafe { *rax_ptr } as usize;
        if ptr != 0 && dirty_hints::is_recording() {
            let stride = w6_pool_stride(pool_idx) as usize;
            w6_bounded_mark(ptr, stride);
        }
        let ns = t0.elapsed().as_nanos() as u64;
        W6_POOL_SUBALLOC_HOOK.record_call(true, Some(ns));
        record_profile_timing(21, orig, ns);
    }
}

unsafe extern "C" fn on_w6_flush_rings_390_before(regs: *mut Regs) {
    if !W6_FLUSH_RINGS_390_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_FLUSH_RINGS_390_HOOK.record_call(false, None);
        return;
    }
    for (ptr_rva, sz_rva) in sdk::W6_RING_FLUSH_PTRS.into_iter().zip(sdk::W6_RING_FLUSH_SIZES) {
        // SAFETY: verified global `u64` ring pointer and `u32` size in RAGE 9 `1.0.2.1`.
        if let (Some(ptr), Some(sz)) = unsafe { (read_global::<u64>(ptr_rva), read_global::<u32>(sz_rva)) } {
            w6_bounded_mark(ptr as usize, sz as usize);
        }
    }
    // SAFETY: verified global `u64` pointer and `u64` size at `+0x77ae390` / `+0x77ae398`.
    if let (Some(ptr), Some(sz)) = unsafe {
        (
            read_global::<u64>(sdk::W6_GLOBAL_390_PTR),
            read_global::<u64>(sdk::W6_GLOBAL_390_SIZE),
        )
    } {
        w6_bounded_mark(ptr as usize, sz as usize);
    }
    // SAFETY: valid saved register frame on entry to `0x2678250`.
    let r = unsafe { &*regs };
    W6_FLUSH_RINGS_390_HOOK.record_call(true, None);
    record_profile_timing(22, r.ret, 0);
}

#[inline]
fn w6_mark_submit_args_ctx(ctx: usize) {
    if let Some(buf) = w6_safe_read::<0x70>(ctx) {
        let Ok(b50) = buf[0x50..0x58].try_into() else {
            return;
        };
        let Ok(b68) = buf[0x68..0x70].try_into() else {
            return;
        };
        let Ok(b14) = buf[0x14..0x18].try_into() else {
            return;
        };
        let f50 = u64::from_le_bytes(b50);
        let f68 = u64::from_le_bytes(b68) as usize;
        let cnt = u32::from_le_bytes(b14) as usize;
        if f50 != 0 && f68 != 0 && cnt != 0 {
            w6_bounded_mark(f68, cnt.saturating_mul(4));
        }
    }
}

unsafe extern "C" fn on_w6_flush_submit_args_a_before(regs: *mut Regs) {
    if !W6_FLUSH_SUBMIT_ARGS_A_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_FLUSH_SUBMIT_ARGS_A_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_FLUSH_SUBMIT_A_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_FLUSH_SUBMIT_ARGS_A_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x38fd30` (`rdx=ctx`).
    let r = unsafe { &mut *regs };
    W6_FLUSH_SUBMIT_A_STACK.with(|s| s.borrow_mut().push((r.ret, r.rdx as usize, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_flush_submit_args_a_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, ctx, t0)) = W6_FLUSH_SUBMIT_A_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        if dirty_hints::is_recording() {
            w6_mark_submit_args_ctx(ctx);
        }
        let ns = t0.elapsed().as_nanos() as u64;
        W6_FLUSH_SUBMIT_ARGS_A_HOOK.record_call(true, Some(ns));
        record_profile_timing(23, orig, ns);
    }
}

unsafe extern "C" fn on_w6_flush_submit_args_b_before(regs: *mut Regs) {
    if !W6_FLUSH_SUBMIT_ARGS_B_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_FLUSH_SUBMIT_ARGS_B_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_FLUSH_SUBMIT_B_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_FLUSH_SUBMIT_ARGS_B_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x35b7830` (`rdx=ctx`).
    let r = unsafe { &mut *regs };
    W6_FLUSH_SUBMIT_B_STACK.with(|s| s.borrow_mut().push((r.ret, r.rdx as usize, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_flush_submit_args_b_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, ctx, t0)) = W6_FLUSH_SUBMIT_B_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        if dirty_hints::is_recording() {
            w6_mark_submit_args_ctx(ctx);
        }
        let ns = t0.elapsed().as_nanos() as u64;
        W6_FLUSH_SUBMIT_ARGS_B_HOOK.record_call(true, Some(ns));
        record_profile_timing(24, orig, ns);
    }
}

unsafe extern "C" fn on_w6_flush_draw_list_body_before(regs: *mut Regs) {
    if !W6_FLUSH_DRAW_LIST_BODY_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_FLUSH_DRAW_LIST_BODY_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_FLUSH_DRAW_LIST_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_FLUSH_DRAW_LIST_BODY_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x51fc140` (`r8=ctx`, `r9=out_dl`).
    let r = unsafe { &mut *regs };
    let ctx = r.r8 as usize;
    let out_dl = r.r9 as usize;
    if !w6_read_u8(ctx + 0xa4).is_some_and(|flags| (flags & 8) != 0) {
        W6_FLUSH_DRAW_LIST_BODY_HOOK.record_call(true, None);
        return;
    }
    let start_idx = w6_read_u32(out_dl + 0x18).unwrap_or(0);
    W6_FLUSH_DRAW_LIST_STACK
        .with(|s| s.borrow_mut().push((r.ret, ctx, out_dl, start_idx, Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_flush_draw_list_body_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, ctx, out_dl, start_idx, t0)) =
        W6_FLUSH_DRAW_LIST_STACK.with(|s| s.borrow_mut().pop())
    {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        if dirty_hints::is_recording()
            && let Some(end_idx) = w6_read_u32(out_dl + 0x18)
        {
            let count = end_idx.saturating_sub(start_idx) as usize;
            let hdr_cnt = w6_read_u32(ctx.wrapping_add(0x50)).unwrap_or(0) as usize;
            if hdr_cnt > 0
                && let Some(p58) = w6_read_u64(ctx.wrapping_add(0x58))
            {
                w6_bounded_mark(p58 as usize, hdr_cnt.saturating_mul(20));
            }
            let p88_cnt = count.max(hdr_cnt);
            if p88_cnt > 0
                && let Some(p88) = w6_read_u64(ctx.wrapping_add(0x88))
            {
                w6_bounded_mark(p88 as usize, p88_cnt.saturating_mul(16));
            }
            if count > 0
                && let Some(p78) = w6_read_u64(out_dl + 0x78)
            {
                w6_bounded_mark(
                    (p78 as usize).saturating_add((start_idx as usize).saturating_mul(4)),
                    count.saturating_mul(4),
                );
            }
        }
        let ns = t0.elapsed().as_nanos() as u64;
        W6_FLUSH_DRAW_LIST_BODY_HOOK.record_call(true, Some(ns));
        record_profile_timing(25, orig, ns);
    }
}

unsafe extern "C" fn on_w6_inst_pool48_before(regs: *mut Regs) {
    if !W6_INST_POOL48_ALLOC_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_INST_POOL48_ALLOC_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_INST_POOL48_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_INST_POOL48_ALLOC_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x1f95ff0` (`ecx=count`).
    let r = unsafe { &mut *regs };
    let count = ((r.rcx & 0xFFFF_FFFF) as usize).max(1);
    W6_INST_POOL48_STACK.with(|s| s.borrow_mut().push((r.ret, count.saturating_mul(48), Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_inst_pool48_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, bytes, t0)) = W6_INST_POOL48_STACK.with(|s| s.borrow_mut().pop()) {
        w6_finish_ret_alloc(&W6_INST_POOL48_ALLOC_HOOK, 26, rax_ptr, ret_slot, orig, bytes, t0);
    }
}

unsafe extern "C" fn on_w6_bump_pool48_before(regs: *mut Regs) {
    if !W6_BUMP_POOL48_ALLOC_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_BUMP_POOL48_ALLOC_HOOK.record_call(false, None);
        return;
    }
    let stub = W6_BUMP_POOL48_RET_STUB.load(Ordering::Acquire);
    if stub == 0 {
        W6_BUMP_POOL48_ALLOC_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x1f96090` (`ecx=count`).
    let r = unsafe { &mut *regs };
    let count = (r.rcx & 0xFFFF_FFFF) as usize;
    W6_BUMP_POOL48_STACK.with(|s| s.borrow_mut().push((r.ret, count.saturating_mul(48), Instant::now())));
    r.ret = stub as u64;
}

unsafe extern "C" fn on_w6_bump_pool48_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, bytes, t0)) = W6_BUMP_POOL48_STACK.with(|s| s.borrow_mut().pop()) {
        w6_finish_ret_alloc(&W6_BUMP_POOL48_ALLOC_HOOK, 27, rax_ptr, ret_slot, orig, bytes, t0);
    }
}

unsafe extern "C" fn on_w6_cache_flush_range_before(regs: *mut Regs) {
    if !W6_CACHE_FLUSH_RANGE_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_CACHE_FLUSH_RANGE_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4e4b670` (`rcx = ptr`, `rdx = size`).
    let r = unsafe { &*regs };
    w6_bounded_mark(r.rcx as usize, r.rdx as usize);
    W6_CACHE_FLUSH_RANGE_HOOK.record_call(true, None);
    record_profile_timing(28, r.ret, 0);
}

unsafe extern "C" fn on_w6_write_site_1_before(regs: *mut Regs) {
    if !W6_WRITE_SITE_1_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_WRITE_SITE_1_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4e9d290` (`r9 = obj` -> `[r9+0x9e] |= 1`).
    let r = unsafe { &*regs };
    let obj = r.r9 as usize;
    if (MIN_USER_VA..MAX_USER_VA).contains(&obj) {
        let target = obj.wrapping_add(0x9e);
        if w6_read_u8(target).is_none_or(|b| (b & 1) == 0) {
            w6_bounded_mark(target, 1);
        }
    }
    W6_WRITE_SITE_1_HOOK.record_call(true, None);
    record_profile_timing(29, r.ret, 0);
}

unsafe extern "C" fn on_w6_write_site_2_before(regs: *mut Regs) {
    if !W6_WRITE_SITE_2_HOOK.is_enabled() || !dirty_hints::is_recording() {
        W6_WRITE_SITE_2_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x4e9d800` (`rcx = lists_holder`).
    let r = unsafe { &*regs };
    let holder = r.rcx as usize;
    if let Some(ptrs) = w6_safe_read::<32>(holder.wrapping_add(0x50)) {
        for chunk in ptrs.chunks_exact(8) {
            let Ok(desc_bytes) = chunk.try_into() else {
                continue;
            };
            let desc = u64::from_le_bytes(desc_bytes) as usize;
            if !(MIN_USER_VA..MAX_USER_VA).contains(&desc) {
                continue;
            }
            let Some(hdr) = w6_safe_read::<10>(desc) else {
                continue;
            };
            let Ok(arr_bytes) = hdr[0..8].try_into() else {
                continue;
            };
            let Ok(cnt_bytes) = hdr[8..10].try_into() else {
                continue;
            };
            let arr_ptr = u64::from_le_bytes(arr_bytes) as usize;
            let count = (u16::from_le_bytes(cnt_bytes) as usize).min(4096);
            if arr_ptr < MIN_USER_VA || count == 0 {
                continue;
            };
            if let Some(raw) = read_safe_region(arr_ptr, count * 8) {
                for slot in raw.chunks_exact(8) {
                    let Ok(elem_bytes) = slot.try_into() else {
                        continue;
                    };
                    let elem = u64::from_le_bytes(elem_bytes) as usize;
                    if (MIN_USER_VA..MAX_USER_VA).contains(&elem) {
                        let flag_va = elem.wrapping_add(0x31);
                        if w6_read_u8(flag_va).is_none_or(|b| (b & 0x80) == 0) {
                            w6_bounded_mark(flag_va, 1);
                        }
                    }
                }
            }
        }
    }
    W6_WRITE_SITE_2_HOOK.record_call(true, None);
    record_profile_timing(30, r.ret, 0);
}

/// Installs all 17 verified RAGE 9 CPU -> GPU writer hooks uniformly (15 exact `.pdata`
/// functions + 2 `.pdata`-gap standalone leaf functions verified via `verify_pdata_leaf_gap_and_text`).
/// Returns the count of successfully installed hooks (`17` when complete).
///
/// # Safety
/// Caller must run single-threaded during startup before title threads execute `.text`.
unsafe fn install_w6_writer_hooks(base: usize) -> usize {
    struct W6HookSpec {
        slot: &'static HookSlot,
        rva: usize,
        leaf_end: Option<usize>,
        prologue: &'static [u8],
        before: Before,
        after: Option<(&'static AtomicUsize, ReturnAfter)>,
    }

    let specs = [
        W6HookSpec {
            slot: &W6_RING_ALLOC_CORE_HOOK,
            rva: sdk::FN_W6_RING_ALLOC_CORE,
            leaf_end: None,
            prologue: sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            before: on_w6_ring_alloc_before,
            after: Some((&W6_RING_ALLOC_RET_STUB, on_w6_ring_alloc_after)),
        },
        W6HookSpec {
            slot: &W6_GFX_ARENA_SUBALLOC_HOOK,
            rva: sdk::FN_W6_GFX_ARENA_SUBALLOC,
            leaf_end: None,
            prologue: sdk::PROLOGUE_W6_GFX_ARENA_SUBALLOC,
            before: on_w6_gfx_arena_before,
            after: Some((&W6_GFX_ARENA_RET_STUB, on_w6_gfx_arena_after)),
        },
        W6HookSpec {
            slot: &W6_CS_ARENA_SUBALLOC_HOOK,
            rva: sdk::FN_W6_CS_ARENA_SUBALLOC,
            leaf_end: None,
            prologue: sdk::PROLOGUE_BVH_SKINNING_PASSES,
            before: on_w6_cs_arena_before,
            after: Some((&W6_CS_ARENA_RET_STUB, on_w6_cs_arena_after)),
        },
        W6HookSpec {
            slot: &W6_DYN_VBIB_RESERVE_HOOK,
            rva: sdk::FN_W6_DYN_VBIB_RESERVE,
            leaf_end: None,
            prologue: sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            before: on_w6_dyn_vbib_before,
            after: Some((&W6_DYN_VBIB_RET_STUB, on_w6_dyn_vbib_after)),
        },
        W6HookSpec {
            slot: &W6_GFX_DESC_TABLE_COPY_HOOK,
            rva: sdk::FN_W6_GFX_DESC_TABLE_COPY,
            leaf_end: None,
            prologue: sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            before: on_w6_gfx_desc_table_copy_before,
            after: None,
        },
        W6HookSpec {
            slot: &W6_CS_DESC_TABLE_COPY_HOOK,
            rva: sdk::FN_W6_CS_DESC_TABLE_COPY,
            leaf_end: None,
            prologue: sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            before: on_w6_cs_desc_table_copy_before,
            after: None,
        },
        W6HookSpec {
            slot: &W6_MAT_CONST_ALLOC_HOOK,
            rva: sdk::FN_W6_MAT_CONST_ALLOC,
            leaf_end: None,
            prologue: sdk::PROLOGUE_W6_MAT_CONST_ALLOC,
            before: on_w6_mat_const_before,
            after: Some((&W6_MAT_CONST_RET_STUB, on_w6_mat_const_after)),
        },
        W6HookSpec {
            slot: &W6_POOL_SUBALLOC_HOOK,
            rva: sdk::FN_W6_POOL_SUBALLOC,
            leaf_end: None,
            prologue: sdk::PROLOGUE_W6_POOL_SUBALLOC,
            before: on_w6_pool_suballoc_before,
            after: Some((&W6_POOL_SUBALLOC_RET_STUB, on_w6_pool_suballoc_after)),
        },
        W6HookSpec {
            slot: &W6_FLUSH_RINGS_390_HOOK,
            rva: sdk::FN_W6_FLUSH_RINGS_390,
            leaf_end: None,
            prologue: sdk::PROLOGUE_W6_FLUSH_RINGS_390,
            before: on_w6_flush_rings_390_before,
            after: None,
        },
        W6HookSpec {
            slot: &W6_FLUSH_SUBMIT_ARGS_A_HOOK,
            rva: sdk::FN_W6_FLUSH_SUBMIT_ARGS_A,
            leaf_end: None,
            prologue: sdk::PROLOGUE_W6_FLUSH_SUBMIT_ARGS,
            before: on_w6_flush_submit_args_a_before,
            after: Some((&W6_FLUSH_SUBMIT_A_RET_STUB, on_w6_flush_submit_args_a_after)),
        },
        W6HookSpec {
            slot: &W6_FLUSH_SUBMIT_ARGS_B_HOOK,
            rva: sdk::FN_W6_FLUSH_SUBMIT_ARGS_B,
            leaf_end: None,
            prologue: sdk::PROLOGUE_W6_FLUSH_SUBMIT_ARGS,
            before: on_w6_flush_submit_args_b_before,
            after: Some((&W6_FLUSH_SUBMIT_B_RET_STUB, on_w6_flush_submit_args_b_after)),
        },
        W6HookSpec {
            slot: &W6_FLUSH_DRAW_LIST_BODY_HOOK,
            rva: sdk::FN_W6_FLUSH_DRAW_LIST_BODY,
            leaf_end: None,
            prologue: sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            before: on_w6_flush_draw_list_body_before,
            after: Some((&W6_FLUSH_DRAW_LIST_RET_STUB, on_w6_flush_draw_list_body_after)),
        },
        W6HookSpec {
            slot: &W6_INST_POOL48_ALLOC_HOOK,
            rva: sdk::FN_W6_INST_POOL48_ALLOC,
            leaf_end: None,
            prologue: sdk::PROLOGUE_WORLD_LOD_UPDATE,
            before: on_w6_inst_pool48_before,
            after: Some((&W6_INST_POOL48_RET_STUB, on_w6_inst_pool48_after)),
        },
        W6HookSpec {
            slot: &W6_BUMP_POOL48_ALLOC_HOOK,
            rva: sdk::FN_W6_BUMP_POOL48_ALLOC,
            leaf_end: None,
            prologue: sdk::PROLOGUE_W6_BUMP_POOL48_ALLOC,
            before: on_w6_bump_pool48_before,
            after: Some((&W6_BUMP_POOL48_RET_STUB, on_w6_bump_pool48_after)),
        },
        W6HookSpec {
            slot: &W6_CACHE_FLUSH_RANGE_HOOK,
            rva: sdk::FN_W6_CACHE_FLUSH_RANGE,
            leaf_end: Some(sdk::FN_W6_CACHE_FLUSH_RANGE_END),
            prologue: sdk::PROLOGUE_W6_CACHE_FLUSH_RANGE,
            before: on_w6_cache_flush_range_before,
            after: None,
        },
        W6HookSpec {
            slot: &W6_WRITE_SITE_1_HOOK,
            rva: sdk::FN_W6_WRITE_SITE_1_FN,
            leaf_end: None,
            prologue: sdk::PROLOGUE_BVH_BUILD_BATCHED,
            before: on_w6_write_site_1_before,
            after: None,
        },
        W6HookSpec {
            slot: &W6_WRITE_SITE_2_HOOK,
            rva: sdk::FN_W6_WRITE_SITE_2_FN,
            leaf_end: Some(sdk::FN_W6_WRITE_SITE_2_FN_END),
            prologue: sdk::PROLOGUE_W6_WRITE_SITE_2_FN,
            before: on_w6_write_site_2_before,
            after: None,
        },
    ];

    let mut installed = 0usize;
    for spec in &specs {
        let verified = match spec.leaf_end {
            Some(end) => verify_pdata_leaf_gap_and_text(spec.rva, end, spec.prologue.len()),
            None => verify_pdata_and_text_for_detour(spec.rva, spec.prologue.len()).map(|_| ()),
        };
        if let Err(e) = verified {
            tracing::warn!(
                hook = spec.slot.name,
                rva = format_args!("{:#x}", spec.rva),
                error = %e,
                "rage_hook: w6 hook failed .pdata/.text verification"
            );
            continue;
        }
        let entry = base + spec.rva;
        if let Some((stub_cell, after_fn)) = spec.after {
            match make_return_stub(entry, after_fn) {
                Ok(stub) => stub_cell.store(stub, Ordering::Release),
                Err(e) => {
                    tracing::warn!(
                        hook = spec.slot.name,
                        rva = format_args!("{:#x}", spec.rva),
                        error = %e,
                        "rage_hook: failed to allocate w6 return stub"
                    );
                    continue;
                }
            }
        }
        // SAFETY: verified `.pdata` BeginAddress, `.text` bounds, and exact prologue while single-threaded.
        match unsafe { install_entry_detour(spec.slot, entry, spec.prologue, None, spec.before) } {
            Ok(_) => installed += 1,
            Err(e) => {
                if let Some((stub_cell, _)) = spec.after {
                    stub_cell.store(0, Ordering::Release);
                }
                tracing::warn!(
                    hook = spec.slot.name,
                    rva = format_args!("{:#x}", spec.rva),
                    error = %e,
                    "rage_hook: failed to install w6 writer hook"
                );
            }
        }
    }
    installed
}

unsafe extern "C" fn on_init_rt_sr_before(regs: *mut Regs) {
    if !INIT_RT_SR_HOOK.is_enabled() {
        INIT_RT_SR_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `sub_1415EB440`.
    let r = unsafe { &mut *regs };
    let stub = INIT_RT_SR_RET_STUB.load(Ordering::Acquire);
    if stub != 0 {
        INIT_RT_SR_STACK.with(|s| s.borrow_mut().push((r.ret, Instant::now())));
        r.ret = stub as u64;
    } else {
        INIT_RT_SR_HOOK.record_call(true, None);
    }
}

unsafe extern "C" fn on_init_rt_sr_after(_rax_ptr: *mut u64, ret_slot: *mut u64) {
    if let Some((orig, t0)) = INIT_RT_SR_STACK.with(|s| s.borrow_mut().pop()) {
        // SAFETY: writable return-address slot provided by `make_return_stub`.
        unsafe { *ret_slot = orig };
        let ns = t0.elapsed().as_nanos() as u64;
        INIT_RT_SR_HOOK.record_call(true, Some(ns));
        record_profile_timing(9, orig, ns);
    }
    INIT_RT_SR_RAN.store(true, Ordering::Release);
    if SR_NON_RT_FALLBACK.load(Ordering::Relaxed) {
        let frame = CURRENT_FRAME.load(Ordering::Relaxed);
        // SAFETY: verified `u8` `.data` global (`+0x6b4df58`) in RAGE 9 `1.0.2.1`.
        let old = unsafe { read_global::<u8>(sdk::SR_NON_RT_FALLBACK_GLOBAL) };
        // SAFETY: atomic `u8` write inside verified `.data` section.
        let ok = unsafe { write_global(sdk::SR_NON_RT_FALLBACK_GLOBAL, 1u8) };
        tracing::info!(
            frame,
            rva = format_args!("{:#x}", sdk::SR_NON_RT_FALLBACK_GLOBAL),
            old = ?old,
            new = 1u8,
            ok,
            "rage_hook: enforced native RAGE 9 non-RT Stochastic Reflections fallback (0x6b4df58=1)"
        );
    }
    if W4_ENGINE_RT_OFF.load(Ordering::Relaxed) && !rt_structures_needed() {
        let frame = CURRENT_FRAME.load(Ordering::Relaxed);
        let mut cleared = 0u32;
        for rva in [
            sdk::RT_MASTER_FLAG_A_GLOBAL,
            sdk::RT_MASTER_FLAG_B_GLOBAL,
            sdk::RT_MASTER_FLAG_C_GLOBAL,
            sdk::RT_PIPELINE_ACTIVE_GLOBAL,
        ] {
            // SAFETY: verified `u8` `.data`/`.bss` globals in RAGE 9 `1.0.2.1`.
            if unsafe { write_global(rva, 0u8) } {
                cleared += 1;
            }
        }
        tracing::info!(
            frame,
            cleared,
            "rage_hook: [NIGHT:W4_SKIP_CPU] enforced VICTORY_SKIP_BVH=3 master RT dispatch globals off (0x876e10c..0x876e1c0 = 0)"
        );
    }
}

fn parse_rva_hex(v: &str) -> Option<usize> {
    let s = v.trim();
    let hex = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    usize::from_str_radix(hex, 16).ok()
}

fn parse_u64_auto(v: &str) -> Option<u64> {
    let s = v.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).ok()
    } else {
        s.parse::<u64>().ok()
    }
}

fn parse_i64_auto(v: &str) -> Option<i64> {
    let s = v.trim();
    if let Some(neg) = s.strip_prefix('-') {
        let mag = parse_u64_auto(neg)?;
        i64::try_from(mag).ok()?.checked_neg()
    } else {
        let mag = parse_u64_auto(s.strip_prefix('+').unwrap_or(s))?;
        i64::try_from(mag).ok()
    }
}

/// Logs current `victory-rage-hook` hook counters and verified RAGE 9 live globals.
pub fn log_telemetry() {
    let stats = snapshot();
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let lod = unsafe { read_global::<f32>(sdk::LOD_SCALE_GLOBAL) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let cull = unsafe { read_global::<f32>(sdk::SMALL_CULL_GLOBAL) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let vbias = unsafe { read_global::<f32>(sdk::VEHICLE_LOD_BIAS_GLOBAL) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let cascades = unsafe { read_global::<u32>(sdk::SHADOW_CASCADE_COUNT_GLOBAL) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let pool_mb = unsafe { read_global::<u64>(sdk::STREAM_POOL_GLOBAL) }.map(|b| b >> 20);
    let last_shadow_res = LAST_SHADOW_RES.load(Ordering::Relaxed);
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let vol_q = unsafe { read_global::<u32>(sdk::SETTINGS_VOL_RAYMARCH_Q) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let cloud_q = unsafe { read_global::<u32>(sdk::SETTINGS_VOL_CLOUD_Q) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let flag_876 = unsafe { read_global::<u8>(sdk::SETTINGS_FLAG_876FEA0) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let int_856 = unsafe { read_global::<u32>(sdk::SETTINGS_INT_85642B4) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let flag_a94 = unsafe { read_global::<u8>(sdk::SETTINGS_FLAG_A943950) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let int_6ad = unsafe { read_global::<u32>(sdk::SETTINGS_INT_6ADE5BC) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let int_84d = unsafe { read_global::<u32>(sdk::SETTINGS_INT_84DB78C) };
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let bvh_ptr = unsafe { read_global::<u64>(sdk::BVH_BUILDER_PTR_GLOBAL) }.map(|p| format!("{p:#x}"));
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let rt_idx = unsafe { read_global::<u32>(sdk::RT_STATE_INDEX_GLOBAL) };
    let bvh_early_exit = BVH_EARLY_EXIT.load(Ordering::Relaxed);
    let bvh_skipped_batches = BVH_SKIPPED_BATCHES.load(Ordering::Relaxed);
    let bvh_skipped_descs = BVH_SKIPPED_DESCS.load(Ordering::Relaxed);
    let bvh_rehydrate_skipped_batches = BVH_REHYDRATE_SKIPPED_BATCHES.load(Ordering::Relaxed);
    let bvh_rehydrate_skipped_descs = BVH_REHYDRATE_SKIPPED_DESCS.load(Ordering::Relaxed);
    let bvh_copy_skipped_batches = BVH_COPY_SKIPPED_BATCHES.load(Ordering::Relaxed);
    let bvh_copy_skipped_descs = BVH_COPY_SKIPPED_DESCS.load(Ordering::Relaxed);
    let bvh_job_update_skipped = BVH_JOB_UPDATE_SKIPPED.load(Ordering::Relaxed);
    // SAFETY: verified RAGE 9 `1.0.2.1` primitives.
    let sr_fallback_flag = unsafe { read_global::<u8>(sdk::SR_NON_RT_FALLBACK_GLOBAL) };
    tracing::info!(
        active = is_rage_active(),
        hooks = stats.len(),
        sample_on = SAMPLE_ENABLED.load(Ordering::Relaxed),
        watches = ACTIVE_WATCHES.lock().unwrap_or_else(|e| e.into_inner()).len(),
        lod_scale = ?lod,
        small_cull = ?cull,
        vehicle_lod_bias = ?vbias,
        shadow_cascades = ?cascades,
        last_shadow_res,
        stream_pool_mb = ?pool_mb,
        vol_q = ?vol_q,
        cloud_q = ?cloud_q,
        flag_876 = ?flag_876,
        int_856 = ?int_856,
        dynres_flag_a94 = ?flag_a94,
        int_6ad = ?int_6ad,
        int_84d = ?int_84d,
        bvh_ptr = ?bvh_ptr,
        rt_idx = ?rt_idx,
        bvh_early_exit,
        bvh_skipped_batches,
        bvh_skipped_descs,
        bvh_rehydrate_skipped_batches,
        bvh_rehydrate_skipped_descs,
        bvh_copy_skipped_batches,
        bvh_copy_skipped_descs,
        bvh_job_update_skipped,
        sr_fallback_6b4df58 = ?sr_fallback_flag,
        subrender_workers_9c3d660 = ?unsafe { read_global::<u32>(sdk::SUBRENDER_WORKER_COUNT_GLOBAL) },
        w2_fence_wait_mode = W2_FENCE_WAIT_MODE.load(Ordering::Relaxed),
        w2_fence_fast_done = W2_FENCE_FAST_DONE.load(Ordering::Relaxed),
        w2_fence_waited_calls = W2_FENCE_WAITED_CALLS.load(Ordering::Relaxed),
        w2_fence_waited_ms = W2_FENCE_WAITED_NS.load(Ordering::Relaxed) as f64 / 1e6,
        w2_fence_fallthrough = W2_FENCE_FALLTHROUGH.load(Ordering::Relaxed),
        w5_worker_wait_mode = W5_WORKER_WAIT_MODE.load(Ordering::Relaxed),
        w5_worker_fast_done = W5_WORKER_FAST_DONE.load(Ordering::Relaxed),
        w5_worker_backoff_steps = W5_WORKER_BACKOFF_STEPS.load(Ordering::Relaxed),
        w5_worker_waited_ms = W5_WORKER_WAITED_NS.load(Ordering::Relaxed) as f64 / 1e6,
        w5_audio_ntclear_mode = W5_AUDIO_NTCLEAR_MODE.load(Ordering::Relaxed),
        w5_aud_ntclear_calls = W5_AUD_NTCLEAR_CALLS.load(Ordering::Relaxed),
        w6_dirty = ?dirty_hints::stats_snapshot(),
        "rage_hook: live RAGE 9 SDK state"
    );
    if w4_skip_bvh_cpu_mode_env() > 0 || W4_ENGINE_RT_OFF.load(Ordering::Relaxed) {
        tracing::info!(
            "[NIGHT:W4_SKIP_CPU] bvh_early_exit={bvh_early_exit} build_batches={bvh_skipped_batches} \
             rehydrate_batches={bvh_rehydrate_skipped_batches} copy_batches={bvh_copy_skipped_batches} \
             job_update_skipped={bvh_job_update_skipped} engine_rt_off={}",
            W4_ENGINE_RT_OFF.load(Ordering::Relaxed)
        );
    }
    for h in stats {
        let avg_ns = h.total_ns.checked_div(h.timed_calls).unwrap_or(0);
        tracing::info!(
            hook = h.name,
            rva = format_args!("{:#x}", h.rva),
            enabled = h.enabled,
            installed = h.installed,
            calls = h.calls,
            active_calls = h.active_calls,
            avg_ns,
            max_ns = h.max_ns,
            "rage_hook: hook telemetry"
        );
    }
}

/// Reads `path` only when its modification timestamp changed since `last_mtime` AND
/// both `modified()` and `len()` remain identical before and after reading.
fn read_consistent_file(path: &Path, last_mtime: Option<SystemTime>) -> Option<(SystemTime, String)> {
    let meta1 = std::fs::metadata(path).ok()?;
    let mtime1 = meta1.modified().ok()?;
    if last_mtime == Some(mtime1) {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    let meta2 = std::fs::metadata(path).ok()?;
    let mtime2 = meta2.modified().ok()?;
    if mtime1 != mtime2 || meta1.len() != meta2.len() {
        return None;
    }
    Some((mtime2, text))
}

fn spawn_hot_watcher(initial_mtime: Option<SystemTime>, initial_overrides: HotOverrides) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let path = hot_file_path();
    let _ = std::thread::Builder::new()
        .name("victory-rage-hot".into())
        .spawn(move || {
            let mut last_mtime: Option<SystemTime> = initial_mtime;
            let mut overrides = initial_overrides;
            let mut env_enforced = false;
            let mut ticks = 0u64;
            let want_lod = crate::engine::asked_lod_scale();
            let want_cull = crate::engine::asked_small_cull();
            let want_vbias = crate::engine::asked_vehicle_lod_bias();
            let want_casc = crate::engine::asked_shadow_cascades();
            let want_shadow_mosaic = crate::engine::asked_fix_shadow_mosaic();
            let want_b4_shadow_fix = crate::engine::asked_b4_shadow_fix();
            let mut stock_tex_stream_dist: Option<f32> = None;
            loop {
                std::thread::sleep(Duration::from_secs(1));
                ticks += 1;
                if let Some((mtime, text)) = read_consistent_file(&path, last_mtime) {
                    last_mtime = Some(mtime);
                    let (_, new_overrides) = apply_hot_config_inner(&text, true);
                    overrides = new_overrides;
                }
                if let Some((preset_opt, soft_override)) = want_shadow_mosaic {
                    if let Some(want_soft) = soft_override {
                        // SAFETY: verified `u32` (`+0x84ddd54`) and `u8` (`+0x84ddd8f`) in RAGE 9 `1.0.2.1`.
                        let cur_soft = unsafe { read_global::<u32>(sdk::SHADOW_SOFT_FILTER_MODE_GLOBAL) };
                        if cur_soft.is_some_and(|v| v != want_soft) {
                            let _ = enqueue_scalar_write(
                                sdk::SHADOW_SOFT_FILTER_MODE_GLOBAL,
                                ScalarValue::U32(want_soft),
                                "env.b4_soft_mode",
                            );
                            let _ = enqueue_scalar_write(
                                sdk::SHADOW_CONFIG_DIRTY_GLOBAL,
                                ScalarValue::U8(1),
                                "env.b4_shadow_dirty",
                            );
                        }
                    }
                    // SAFETY: verified shadow globals in RAGE 9 `1.0.2.1`.
                    let inv_res = unsafe { read_global::<f32>(sdk::SHADOW_INV_RES_VEC4_GLOBAL) }.unwrap_or(0.0);
                    let soft_mode = unsafe { read_global::<u32>(sdk::SHADOW_SOFT_FILTER_MODE_GLOBAL) };
                    let cascades = unsafe { read_global::<u32>(sdk::SHADOW_CASCADE_COUNT_GLOBAL) };
                    let last_res = LAST_SHADOW_RES.load(Ordering::Relaxed);
                    let eff_w = if last_res >= 256 {
                        last_res
                    } else if let Some(preset) = preset_opt {
                        preset.width_px()
                    } else if inv_res > 0.0 {
                        (1024.0 / inv_res).round() as u32
                    } else {
                        1280
                    };
                    let mode_label = preset_opt.map_or("cheap (stock atlas)", |p| p.label());
                    let queries = SHADOW_RES_HOOK.calls.load(Ordering::Relaxed);
                    tracing::info!(
                        "[NIGHT:B4] preset={} atlas={}x{} secondary={}x{} inv_scale={:.4} soft_mode={:?} cascades={:?} queries={} exact_lds_occlude=0",
                        mode_label,
                        eff_w,
                        eff_w.saturating_mul(4),
                        eff_w / 2,
                        (eff_w / 2).saturating_mul(4),
                        inv_res,
                        soft_mode,
                        cascades,
                        queries
                    );
                }
                if let Some((b4_preset, b4_soft)) = want_b4_shadow_fix {
                    // SAFETY: verified `u32` (`+0x84ddd54`), `u8` (`+0x84ddd8f`), and `f32` (`+0x84ddbc0`) in RAGE 9 `1.0.2.1`.
                    let cur_soft = unsafe { read_global::<u32>(sdk::SHADOW_SOFT_FILTER_MODE_GLOBAL) };
                    if cur_soft.is_some_and(|v| v != b4_soft) {
                        let _ = enqueue_scalar_write(
                            sdk::SHADOW_SOFT_FILTER_MODE_GLOBAL,
                            ScalarValue::U32(b4_soft),
                            "env.b4_shadow_fix_soft",
                        );
                        let _ = enqueue_scalar_write(
                            sdk::SHADOW_CONFIG_DIRTY_GLOBAL,
                            ScalarValue::U8(1),
                            "env.b4_shadow_fix_dirty",
                        );
                    }
                    let primary_res = LAST_SHADOW_RES.load(Ordering::Relaxed);
                    let eff_primary = if primary_res >= 512 {
                        primary_res
                    } else {
                        b4_preset.width_px()
                    };
                    let want_inv = compute_b4_expected_inv_scale(eff_primary);
                    let cur_inv = unsafe { read_global::<f32>(sdk::SHADOW_INV_RES_VEC4_GLOBAL) };
                    if cur_inv.is_some_and(|v| v > 0.05 && (v - want_inv).abs() > 0.01) {
                        let _ = enqueue_scalar_write(
                            sdk::SHADOW_INV_RES_VEC4_GLOBAL,
                            ScalarValue::F32(want_inv),
                            "env.b4_shadow_fix_inv_res",
                        );
                    }
                }
                if let Some(bridge) = STREAM_PREFETCH_BRIDGE.get().copied()
                    && (bridge.enabled)()
                {
                    // SAFETY: verified streaming pool globals (`+0x98d26d8`, `+0x9c3e060`, `+0x98d26d0`) via `VirtualQuery`.
                    let used = unsafe { read_global::<u64>(sdk::STREAM_POOL_USED_GLOBAL) }.unwrap_or(0);
                    let budget = unsafe { read_global::<u64>(sdk::STREAM_POOL_GLOBAL) }.unwrap_or(0);
                    let oom = unsafe { read_global::<u8>(sdk::STREAM_POOL_OOM_LATCH_GLOBAL) }.unwrap_or(0);
                    (bridge.publish_pool)(used, budget, oom);
                    if WORLD_LOD_HOOK.calls.load(Ordering::Relaxed) > 0 {
                        // SAFETY: verified `f32` global `g_TexStreamDist` (`+0x6842f74`) via `VirtualQuery`.
                        if let Some(cur_dist) = unsafe { read_global::<f32>(sdk::TEX_STREAM_DIST_GLOBAL) }
                            && cur_dist.is_finite()
                            && (10.0..=100.0).contains(&cur_dist)
                        {
                            let stock = *stock_tex_stream_dist.get_or_insert(cur_dist);
                            let spd = (bridge.camera_speed_mps)();
                            let tier = (bridge.headroom_tier)();
                            let want_dist = compute_tex_stream_dist_bias(spd, tier, stock);
                            if (cur_dist - want_dist).abs() > 1.0 {
                                let _ = enqueue_scalar_write(
                                    sdk::TEX_STREAM_DIST_GLOBAL,
                                    ScalarValue::F32(want_dist),
                                    "env.stream_prefetch_tex_dist",
                                );
                            }
                        }
                    }
                }
                if WORLD_LOD_HOOK.calls.load(Ordering::Relaxed) > 0 {
                    let mut changed = false;
                    if !overrides.lod_scale
                        && let Some(s) = want_lod
                    {
                        // SAFETY: verified `f32` global in RAGE 9 `1.0.2.1`.
                        let cur = unsafe { read_global::<f32>(sdk::LOD_SCALE_GLOBAL) };
                        if cur.is_some_and(|v| (v - s).abs() > 0.005) {
                            let derived = s.clamp(0.0, 1.0) * 950.0 + 50.0;
                            let _ = enqueue_scalar_write(sdk::LOD_SCALE_GLOBAL, ScalarValue::F32(s), "env.lod_scale");
                            let _ = enqueue_scalar_write(sdk::LOD_SCALE_DERIVED_GLOBAL, ScalarValue::F32(derived), "env.lod_derived");
                            changed = true;
                        }
                    }
                    if !overrides.small_cull
                        && let Some(c) = want_cull
                    {
                        // SAFETY: verified `f32` global in RAGE 9 `1.0.2.1`.
                        let cur = unsafe { read_global::<f32>(sdk::SMALL_CULL_GLOBAL) };
                        if cur.is_some_and(|v| (v - c).abs() > 0.005) {
                            let _ = enqueue_scalar_write(sdk::SMALL_CULL_GLOBAL, ScalarValue::F32(c), "env.small_cull");
                            changed = true;
                        }
                    }
                    if !overrides.vehicle_lod_bias
                        && let Some(b) = want_vbias
                    {
                        // SAFETY: verified `f32` global in RAGE 9 `1.0.2.1`.
                        let cur = unsafe { read_global::<f32>(sdk::VEHICLE_LOD_BIAS_GLOBAL) };
                        if cur.is_some_and(|v| (v - b).abs() > 0.005) {
                            let _ = enqueue_scalar_write(sdk::VEHICLE_LOD_BIAS_GLOBAL, ScalarValue::F32(b), "env.vehicle_lod_bias");
                            changed = true;
                        }
                    }
                    if !overrides.shadow_cascades
                        && let Some(n) = want_casc
                    {
                        // SAFETY: verified `u32` global in RAGE 9 `1.0.2.1`.
                        let cur = unsafe { read_global::<u32>(sdk::SHADOW_CASCADE_COUNT_GLOBAL) };
                        if cur.is_some_and(|v| v != n) {
                            let _ = enqueue_scalar_write(sdk::SHADOW_CASCADE_COUNT_GLOBAL, ScalarValue::U32(n), "env.shadow_cascades");
                            changed = true;
                        }
                    }
                    if !overrides.sr_fallback && SR_NON_RT_FALLBACK.load(Ordering::Relaxed) {
                        // SAFETY: verified `u8` `.data` global (`+0x6b4df58`) in RAGE 9 `1.0.2.1`.
                        let cur = unsafe { read_global::<u8>(sdk::SR_NON_RT_FALLBACK_GLOBAL) };
                        if cur.is_some_and(|v| v != 1) {
                            let _ = enqueue_scalar_write(sdk::SR_NON_RT_FALLBACK_GLOBAL, ScalarValue::U8(1), "env.sr_fallback");
                            changed = true;
                        }
                    }
                    if changed && !env_enforced {
                        env_enforced = true;
                        tracing::info!(
                            lod_scale = ?want_lod,
                            small_cull = ?want_cull,
                            vehicle_lod_bias = ?want_vbias,
                            shadow_cascades = ?want_casc,
                            "Rage Instrument: queued env/F1 RAGE 9 globals for frame-boundary apply"
                        );
                    }
                }
                if ticks.is_multiple_of(30)
                    && (WORLD_LOD_HOOK.calls.load(Ordering::Relaxed) > 0
                        || SHADOW_RES_HOOK.calls.load(Ordering::Relaxed) > 0)
                {
                    log_telemetry();
                }
            }
        });
}

/// Verifies that the mapped PE at `(base, size)` is RAGE 9 `1.0.2.1` (`SizeOfImage`,
/// `TimeDateStamp`, writable `.data` section, and core prologue bytes) before enabling
/// `RAGE_ACTIVE` or writing any hook.
pub fn verify_rage_1021_mapped(base: usize, size: usize) -> Result<Vec<(usize, usize)>> {
    if size != sdk::EXPECTED_IMAGE_SIZE {
        bail!(
            "unexpected SizeOfImage {size:#x} (expected {:#x})",
            sdk::EXPECTED_IMAGE_SIZE
        );
    }
    let header = read_safe_bytes(base, 4096).ok_or_else(|| anyhow::anyhow!("PE header unreadable"))?;
    if header.len() < 0x40 || &header[0..2] != b"MZ" {
        bail!("missing MZ signature");
    }
    let pe_off = u32::from_le_bytes(header[0x3c..0x40].try_into().unwrap()) as usize;
    if pe_off.saturating_add(24) > header.len() || &header[pe_off..pe_off + 4] != b"PE\0\0" {
        bail!("missing PE signature");
    }
    let timestamp = u32::from_le_bytes(header[pe_off + 8..pe_off + 12].try_into().unwrap());
    if timestamp != sdk::EXPECTED_TIMESTAMP {
        bail!(
            "unexpected PE TimeDateStamp {timestamp:#x} (expected {:#x})",
            sdk::EXPECTED_TIMESTAMP
        );
    }
    let data_ranges = parse_writable_data_sections(&header, size)?;
    if data_ranges.is_empty() {
        bail!("no writable non-executable .data/.bss section found");
    }
    for (name, rva, expected) in [
        ("world_lod_tick", sdk::FN_WORLD_LOD_UPDATE, sdk::PROLOGUE_WORLD_LOD_UPDATE),
        ("shadow_res_query", sdk::FN_GET_SHADOW_RES, sdk::PROLOGUE_GET_SHADOW_RES),
        ("bvh_job_update", sdk::FN_BVH_JOB_UPDATE, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
        ("init_rt_sr_settings", sdk::FN_INIT_RT_SR_SETTINGS, sdk::PROLOGUE_INIT_RT_SR_SETTINGS),
    ] {
        let got = read_safe_bytes(base + rva, expected.len())
            .ok_or_else(|| anyhow::anyhow!("{name} prologue @ {rva:#x} unreadable"))?;
        if got.as_slice() != expected {
            bail!("{name} prologue @ {rva:#x} mismatch");
        }
    }
    Ok(data_ranges)
}

/// Attaches `victory-rage-hook` to the mapped RAGE 9 image (`base`, `size`),
/// verifies build `1.0.2.1` identity, parses `.text`/`.data`/`.pdata` tables,
/// installs verified built-in hooks, applies any pre-configured `rage-hooks.txt`
/// directives before title threads start, and launches the live watcher.
/// Controlled by `VICTORY_RAGE_HOOK=1` (off by default when unset).
///
/// # Safety
/// The title image of `size` bytes at `base` must stay mapped and no title thread
/// may be executing yet.
pub unsafe fn install(base: usize, size: usize) {
    let full_rage_hook = std::env::var_os("VICTORY_RAGE_HOOK").is_some_and(|v| v == "1");
    let trace_on = trace_stream_enabled();
    let w2_subrender = w2_subrender_workers_env();
    let w2_fence_env = w2_fence_wait_env();
    let cap_fence_spin = cap_fence_spin_env();
    let w5_worker_env = w5_worker_wait_env();
    let w5_aud_env = w5_audio_ntclear_env();
    let ls_heapfeed = victory_core::larp_bus::ls_heapfeed_on();
    let w6_dirty_env = !ls_heapfeed && w6_engine_dirty_env();
    let w6_verify_env = !ls_heapfeed && w6_engine_dirty_verify_env();
    let ab_fence = rage_ab_has("VICTORY_W2_FENCE_WAIT");
    let ab_cap_fence_spin = rage_ab_has("VICTORY_CAP_FENCE_SPIN");
    let ab_worker = rage_ab_has("VICTORY_W5_WORKER_WAIT");
    let ab_aud = rage_ab_has("VICTORY_W5_AUDIO_NTCLEAR");
    let ab_dirty = !ls_heapfeed && rage_ab_has("VICTORY_W6_ENGINE_DIRTY");
    let ab_bvh_skip = rage_ab_has("VICTORY_RAGE_BVH_SKIP") || rage_ab_has("VICTORY_SKIP_BVH");
    let ab_bvh_job = rage_ab_has("VICTORY_RAGE_BVH_JOB_SKIP") || rage_ab_has("VICTORY_SKIP_BVH");
    let ab_sr_fb = rage_ab_has("VICTORY_RAGE_SR_FALLBACK");
    let w4_cpu_mode = w4_skip_bvh_cpu_mode_env();
    W4_ENGINE_RT_OFF.store(
        !rage_ab_has("VICTORY_SKIP_BVH") && w4_cpu_mode == 3,
        Ordering::Release,
    );
    let ab_bvh_any = ab_bvh_skip || ab_bvh_job || ab_sr_fb || w4_cpu_mode > 0;
    let need_fence_hook =
        w2_fence_env > 0 || ab_fence || cap_fence_spin.is_some() || ab_cap_fence_spin;
    let need_worker_hook = w5_worker_env > 0 || ab_worker;
    let need_aud_hook = w5_aud_env > 0 || ab_aud;
    let need_dirty_hooks = w6_dirty_env || w6_verify_env || ab_dirty;
    let need_fed_heap = matches!(
        victory_core::fed_heap::mode(),
        victory_core::fed_heap::FedHeapMode::On
            | victory_core::fed_heap::FedHeapMode::Verify
            | victory_core::fed_heap::FedHeapMode::Live
    );
    let need_larp_hooks = crate::larp_hooks::any_requested();

    // Wave 5 (`CLAUDE 19:47` п.3): arm read-only 1-Hz `CVehicle` pool logger on verified
    // `1.0.2.1` images (default ON unless `VICTORY_VEHICLE_POOL_LOG=0`/`off`), independent of
    // `.text` detour activation so it stays zero-patch when `VICTORY_RAGE_HOOK` is unset.
    if vehicle_pool_log_enabled() && verify_rage_1021_header(base, size) {
        VEHICLE_POOL_IMAGE_SIZE.store(size, Ordering::Relaxed);
        VEHICLE_POOL_IMAGE_BASE.store(base, Ordering::Release);
        tracing::info!(
            pool_rva = format_args!("{:#x}", sdk::VEHICLE_POOL_PTR_GLOBAL),
            fallback_rva = format_args!("{:#x}", sdk::ENTITY_POOL_VEHICLE_GLOBAL),
            "rage_hook: VEHICLE pool 1-Hz diagnostic logger armed (VICTORY_VEHICLE_POOL_LOG=1)"
        );
    }

    if !full_rage_hook
        && !trace_on
        && w2_subrender.is_none()
        && !need_fence_hook
        && !need_worker_hook
        && !need_aud_hook
        && !need_dirty_hooks
        && !need_fed_heap
        && !need_larp_hooks
        && !ab_bvh_any
    {
        tracing::info!("rage_hook: off (set VICTORY_RAGE_HOOK=1 to enable)");
        return;
    }
    let data_ranges = match verify_rage_1021_mapped(base, size) {
        Ok(ranges) => ranges,
        Err(e) => {
            if need_dirty_hooks {
                dirty_hints::GLOBAL_TRACKER.note_verify_miss(0);
            }
            tracing::warn!(error = %e, "rage_hook: image failed RAGE 9 1.0.2.1 verification; leaving inactive");
            return;
        }
    };

    // Parse `.text` and `.pdata` Exception Directory while single-threaded at startup.
    let (text_ranges, pdata_entries) = match read_safe_bytes(base, 4096) {
        Some(header) => {
            let text = parse_executable_text_sections(&header, size).unwrap_or_default();
            let pdata = match parse_exception_directory_rva(&header) {
                Ok(Some((p_rva, p_size))) if p_rva.saturating_add(p_size) <= size => {
                    read_safe_region(base + p_rva, p_size)
                        .map(|raw| parse_pdata_bytes(&raw, size))
                        .unwrap_or_default()
                }
                _ => Vec::new(),
            };
            (text, pdata)
        }
        None => (Vec::new(), Vec::new()),
    };
    let pdata_count = pdata_entries.len();
    *WRITABLE_DATA_RANGES.lock().unwrap_or_else(|e| e.into_inner()) = data_ranges;
    *EXECUTABLE_TEXT_RANGES.lock().unwrap_or_else(|e| e.into_inner()) = text_ranges;
    *PDATA_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = pdata_entries;

    IMAGE_BASE.store(base, Ordering::Relaxed);
    IMAGE_SIZE.store(size, Ordering::Relaxed);
    RAGE_ACTIVE.store(true, Ordering::Release);

    // Optional W2 Subrender worker tuning (`[LIM-05]` + `TRAP-03`, `VICTORY_W2_SUBRENDER_WORKERS=1..=5`,
    // default `0` = OFF): transactionally patches both `+0x43c38dc` (`dword_149C3D660 = 5 -> 1..=5`)
    // and `+0x43c3977` (`mov [rsp+20h], 0x1F00 -> 0xFFFFFFFF` affinity mask fix for `<= 12T` PCs).
    // Skipped when S10 (`VICTORY_LS_SUBRENDER >= 5`) or legacy Group 19 (`VICTORY_REC_THREADS` /
    // `VICTORY_LARP_RECORDING_THREADS >= 5`) is active so `+0x43c38dc` / `+0x43c3977` are not clobbered.
    let ls_subrender = victory_core::larp_bus::ls_subrender_workers();
    let rec_threads = victory_core::larp_bus::recording_threads();
    if let Some(target_workers) = w2_subrender {
        if ls_subrender >= 5 {
            tracing::info!(
                w2_subrender = target_workers,
                ls_subrender,
                "rage_hook: skipping VICTORY_W2_SUBRENDER_WORKERS because VICTORY_LS_SUBRENDER (larp Group 19) takes precedence"
            );
        } else if rec_threads >= 5 {
            tracing::info!(
                w2_subrender = target_workers,
                rec_threads,
                "rage_hook: skipping VICTORY_W2_SUBRENDER_WORKERS because VICTORY_REC_THREADS (Group 19) takes precedence"
            );
        } else {
        // SAFETY: single-threaded startup before title threads run; pre-verifies both `.text` sites before writing.
        match unsafe {
            apply_subrender_workers_and_affinity_patches_at(
                base,
                sdk::SUBRENDER_WORKER_INIT_SITE,
                sdk::SUBRENDER_WORKER_COUNT_GLOBAL,
                sdk::SUBRENDER_AFFINITY_MASK_SITE,
                target_workers,
            )
        } {
            Ok(applied) => {
                tracing::info!(
                    site_rva = format_args!("{:#x}", sdk::SUBRENDER_WORKER_INIT_SITE),
                    imm_rva = format_args!("{:#x}", sdk::SUBRENDER_WORKER_INIT_SITE + sdk::SUBRENDER_WORKER_IMM_OFFSET),
                    mask_rva = format_args!("{:#x}", sdk::SUBRENDER_AFFINITY_MASK_SITE),
                    global_rva = format_args!("{:#x}", sdk::SUBRENDER_WORKER_COUNT_GLOBAL),
                    old = 5u32,
                    new = applied,
                    mask_new = "0xffffffff",
                    "rage_hook: applied VICTORY_W2_SUBRENDER_WORKERS lazy-init + 0x1F00->0xFFFFFFFF affinity mask patches"
                );
            }
            Err(e) => {
                tracing::warn!(
                    site_rva = format_args!("{:#x}", sdk::SUBRENDER_WORKER_INIT_SITE),
                    mask_rva = format_args!("{:#x}", sdk::SUBRENDER_AFFINITY_MASK_SITE),
                    requested = target_workers,
                    error = %e,
                    "rage_hook: skipped VICTORY_W2_SUBRENDER_WORKERS"
                );
            }
        }
        }
    }

    // Optional W2 `WaitForQueueFence` (`+0x4fb0ad0`) `WaitOnAddress` gate (`VICTORY_W2_FENCE_WAIT=1|2`
    // and `[LIM-09]` `VICTORY_CAP_FENCE_SPIN=1..=1000`, both default `0` = OFF; shared single detour).
    W2_FENCE_WAIT_ON_MODE.store(if w2_fence_env >= 1 { w2_fence_env } else { 1 }, Ordering::Relaxed);
    W2_CAP_FENCE_SPIN_ON_VAL.store(
        cap_fence_spin.unwrap_or(sdk::CAP_FENCE_SPIN_DEFAULT_ON),
        Ordering::Relaxed,
    );
    let init_fence_mode = if ab_fence { 0 } else { w2_fence_env };
    let init_cap_spin = if ab_cap_fence_spin {
        0
    } else {
        cap_fence_spin.unwrap_or(0)
    };
    W2_FENCE_WAIT_MODE.store(init_fence_mode, Ordering::Release);
    W2_CAP_FENCE_SPIN.store(init_cap_spin, Ordering::Release);
    if need_fence_hook {
        match verify_pdata_and_text_for_detour(
            sdk::FN_WAIT_QUEUE_FENCE,
            sdk::PROLOGUE_BVH_REHYDRATE_COPY.len(),
        ) {
            Ok(_) => {
                let entry_fence = base + sdk::FN_WAIT_QUEUE_FENCE;
                // SAFETY: verified `.pdata` BeginAddress, `.text` bounds, and 12-byte prologue while single-threaded.
                match unsafe {
                    install_skip_detour(
                        &FENCE_WAIT_HOOK,
                        entry_fence,
                        sdk::PROLOGUE_BVH_REHYDRATE_COPY,
                        None,
                        on_wait_queue_fence_gate,
                    )
                } {
                    Ok(thunk) => {
                        tracing::info!(
                            rva = format_args!("{:#x}", sdk::FN_WAIT_QUEUE_FENCE),
                            thunk = format_args!("{thunk:#x}"),
                            mode = init_fence_mode,
                            cap_spin = init_cap_spin,
                            ab_live = ab_fence || ab_cap_fence_spin,
                            "rage_hook: installed w2_fence_wait / cap_fence_spin skip-detour (WaitOnAddress)"
                        );
                    }
                    Err(e) => {
                        W2_FENCE_WAIT_MODE.store(0, Ordering::Release);
                        W2_CAP_FENCE_SPIN.store(0, Ordering::Release);
                        tracing::warn!(error = %e, "rage_hook: w2_fence_wait / cap_fence_spin not installed");
                    }
                }
            }
            Err(e) => {
                W2_FENCE_WAIT_MODE.store(0, Ordering::Release);
                W2_CAP_FENCE_SPIN.store(0, Ordering::Release);
                tracing::warn!(error = %e, "rage_hook: w2_fence_wait / cap_fence_spin failed .pdata/.text verification");
            }
        }
    }

    // Optional W5 synchronous DirectStorage / `pgStreamer` spin-wait relief (`VICTORY_W5_WORKER_WAIT=1|2`,
    // default `0` = OFF; live-toggleable via `VICTORY_AB`).
    W5_WORKER_WAIT_ON_MODE.store(if w5_worker_env >= 1 { w5_worker_env } else { 1 }, Ordering::Relaxed);
    let init_worker_mode = if ab_worker { 0 } else { w5_worker_env };
    W5_WORKER_WAIT_MODE.store(init_worker_mode, Ordering::Release);
    if need_worker_hook {
        let mut any_worker_ok = false;
        match verify_pdata_and_text_for_detour(
            sdk::FN_DSTORAGE_POLL_COMPLETE,
            sdk::PROLOGUE_DSTORAGE_POLL_COMPLETE.len(),
        ) {
            Ok(_) => {
                let entry_poll = base + sdk::FN_DSTORAGE_POLL_COMPLETE;
                match make_return_stub(entry_poll, on_dstorage_poll_after) {
                    Ok(stub) => {
                        W5_DSTORAGE_POLL_RET_STUB.store(stub, Ordering::Release);
                        // SAFETY: verified `.pdata` BeginAddress, `.text` bounds, and 9-byte prologue while single-threaded.
                        match unsafe {
                            install_entry_detour(
                                &W5_DSTORAGE_POLL_HOOK,
                                entry_poll,
                                sdk::PROLOGUE_DSTORAGE_POLL_COMPLETE,
                                None,
                                on_dstorage_poll_before,
                            )
                        } {
                            Ok(thunk) => {
                                any_worker_ok = true;
                                tracing::info!(
                                    rva = format_args!("{:#x}", sdk::FN_DSTORAGE_POLL_COMPLETE),
                                    thunk = format_args!("{thunk:#x}"),
                                    ret_stub = format_args!("{stub:#x}"),
                                    mode = init_worker_mode,
                                    ab_live = ab_worker,
                                    "rage_hook: installed w5_dstorage_poll spin-relief hook"
                                );
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "rage_hook: w5_dstorage_poll not installed");
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "rage_hook: failed to allocate w5_dstorage_poll return stub");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "rage_hook: w5_dstorage_poll failed .pdata/.text verification");
            }
        }

        match verify_pdata_and_text_for_detour(
            sdk::FN_PGSTREAMER_SPIN_WAIT,
            sdk::PROLOGUE_PGSTREAMER_SPIN_WAIT.len(),
        )
        .and_then(|_| {
            verify_pdata_and_text_for_detour(sdk::FN_PGSTREAMER_PUMP_SEQ, 5)
        }) {
            Ok(_) => {
                let entry_pg = base + sdk::FN_PGSTREAMER_SPIN_WAIT;
                // SAFETY: verified `.pdata` BeginAddress, `.text` bounds, and 8-byte prologue while single-threaded.
                match unsafe {
                    install_skip_detour(
                        &W5_PGSTREAMER_SPIN_HOOK,
                        entry_pg,
                        sdk::PROLOGUE_PGSTREAMER_SPIN_WAIT,
                        None,
                        on_pgstreamer_spin_gate,
                    )
                } {
                    Ok(thunk) => {
                        any_worker_ok = true;
                        tracing::info!(
                            rva = format_args!("{:#x}", sdk::FN_PGSTREAMER_SPIN_WAIT),
                            thunk = format_args!("{thunk:#x}"),
                            mode = init_worker_mode,
                            ab_live = ab_worker,
                            "rage_hook: installed w5_pgstreamer_spin skip-detour"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "rage_hook: w5_pgstreamer_spin not installed");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "rage_hook: w5_pgstreamer_spin failed .pdata/.text verification");
            }
        }
        if !any_worker_ok {
            W5_WORKER_WAIT_MODE.store(0, Ordering::Release);
        }
    }

    // Optional W5 `audMixer::ClearSingleSubmixBuffer` (`+0x4d9f670`) cached-zero gate
    // (`VICTORY_W5_AUDIO_NTCLEAR=1`, default `0` = OFF; live-toggleable via `VICTORY_AB`).
    let init_aud_mode = if ab_aud { 0 } else { w5_aud_env };
    W5_AUDIO_NTCLEAR_MODE.store(init_aud_mode, Ordering::Release);
    if need_aud_hook {
        match verify_pdata_and_text_for_detour(
            sdk::FN_AUD_CLEAR_SUBMIX_BUF,
            sdk::PROLOGUE_AUD_CLEAR_SUBMIX_BUF.len(),
        ) {
            Ok(_) => {
                let entry_aud = base + sdk::FN_AUD_CLEAR_SUBMIX_BUF;
                // SAFETY: verified `.pdata` BeginAddress, `.text` bounds, and 10-byte prologue while single-threaded.
                match unsafe {
                    install_skip_detour(
                        &W5_AUD_NTCLEAR_HOOK,
                        entry_aud,
                        sdk::PROLOGUE_AUD_CLEAR_SUBMIX_BUF,
                        None,
                        on_aud_clear_submix_gate,
                    )
                } {
                    Ok(thunk) => {
                        tracing::info!(
                            rva = format_args!("{:#x}", sdk::FN_AUD_CLEAR_SUBMIX_BUF),
                            thunk = format_args!("{thunk:#x}"),
                            mode = init_aud_mode,
                            ab_live = ab_aud,
                            "rage_hook: installed w5_aud_ntclear skip-detour"
                        );
                    }
                    Err(e) => {
                        W5_AUDIO_NTCLEAR_MODE.store(0, Ordering::Release);
                        tracing::warn!(error = %e, "rage_hook: w5_aud_ntclear not installed");
                    }
                }
            }
            Err(e) => {
                W5_AUDIO_NTCLEAR_MODE.store(0, Ordering::Release);
                tracing::warn!(error = %e, "rage_hook: w5_aud_ntclear failed .pdata/.text verification");
            }
        }
    }

    // Optional W6 Engine-Driven CPU -> GPU Dirty Writer Hooks (`VICTORY_W6_ENGINE_DIRTY=1`,
    // `VICTORY_W6_ENGINE_DIRTY_VERIFY=1`, default `0` = OFF; live-toggleable via `VICTORY_AB`).
    let init_w6_enabled = if ab_dirty { false } else { w6_dirty_env };
    dirty_hints::set_phase_state(init_w6_enabled, w6_verify_env);
    if need_dirty_hooks {
        // SAFETY: single-threaded startup; all 17 targets verified against `.pdata`/`.text` inside helper.
        let installed_w6 = unsafe { install_w6_writer_hooks(base) };
        if installed_w6 < 17 {
            dirty_hints::GLOBAL_TRACKER.note_verify_miss(0);
            tracing::warn!(
                installed_w6,
                expected = 17usize,
                "rage_hook: incomplete W6 writer hook installation; tainting dirty tracker to prevent elision"
            );
        } else {
            tracing::info!(
                installed_w6,
                init_enabled = init_w6_enabled,
                verify = w6_verify_env,
                ab_live = ab_dirty,
                "rage_hook: installed all 17 W6 RAGE 9 CPU->GPU writer dirty hooks"
            );
        }
    }

    // Optional `W7-PORT` (`VICTORY_LARP_*`, all default `0` = OFF):
    // installs ported `larp.exe` Group 20 heap events, Group 15 Reflex markers,
    // Group 19 async-compute-off, and Group 3 `--stream-budget` hooks.
    if need_larp_hooks {
        // SAFETY: single-threaded startup after `verify_rage_1021_mapped` + `.pdata`/`.data` init.
        unsafe { crate::larp_hooks::install(base, size) };
    }

    // Optional clean-room `VICTORY_FED_HEAP` (`=1` / `=verify` / `=live`, default `0` = OFF):
    // installs 100% fiber-safe entry-only RAGE 9 graphics-heap producer hooks + `.data` harvester.
    if need_fed_heap {
        // SAFETY: single-threaded startup after `verify_rage_1021_mapped` + `.pdata`/`.data` init.
        unsafe { crate::fed_heap_hooks::install(base, size) };
    }

    if !full_rage_hook && !ab_bvh_any && !trace_on {
        LIVE_THREADS_STARTED.store(true, Ordering::Release);
        return;
    }

    // SAFETY: verified `[f32; 4]` at `sdk::WORLD_LOD_TABLE` in `1.0.2.1`.
    if let Some(stock) = unsafe { read_global::<[f32; 4]>(sdk::WORLD_LOD_TABLE) } {
        let _ = STOCK_WORLD_LOD_TABLE.set(stock);
    }

    let mut installed_names: Vec<&'static str> = Vec::new();

    // Built-in Hook #1: `world_lod_tick` at `sub_144FD0680`.
    let entry_lod = base + sdk::FN_WORLD_LOD_UPDATE;
    // SAFETY: verified bounds and no title thread running yet.
    match unsafe {
        install_entry_detour(
            &WORLD_LOD_HOOK,
            entry_lod,
            sdk::PROLOGUE_WORLD_LOD_UPDATE,
            None,
            on_world_lod_tick,
        )
    } {
        Ok(thunk) => {
            installed_names.push(WORLD_LOD_HOOK.name);
            tracing::info!(
                rva = format_args!("{:#x}", sdk::FN_WORLD_LOD_UPDATE),
                thunk = format_args!("{thunk:#x}"),
                "rage_hook: installed world_lod_tick"
            );
        }
        Err(e) => {
            tracing::warn!(error = %e, "rage_hook: world_lod_tick not installed (another build?)");
        }
    }

    if !full_rage_hook && !ab_bvh_any {
        LIVE_THREADS_STARTED.store(true, Ordering::Release);
        return;
    }

    // Built-in Hook #2: `shadow_res_query` at `sub_141CE8BB0` (Entry + ReturnAfter).
    let entry_shadow = base + sdk::FN_GET_SHADOW_RES;
    match make_return_stub(entry_shadow, on_shadow_res_after) {
        Ok(stub) => {
            SHADOW_RES_RET_STUB.store(stub, Ordering::Release);
            // SAFETY: verified bounds and no title thread running yet.
            match unsafe {
                install_entry_detour(
                    &SHADOW_RES_HOOK,
                    entry_shadow,
                    sdk::PROLOGUE_GET_SHADOW_RES,
                    None,
                    on_shadow_res_before,
                )
            } {
                Ok(thunk) => {
                    installed_names.push(SHADOW_RES_HOOK.name);
                    tracing::info!(
                        rva = format_args!("{:#x}", sdk::FN_GET_SHADOW_RES),
                        thunk = format_args!("{thunk:#x}"),
                        ret_stub = format_args!("{stub:#x}"),
                        "rage_hook: installed shadow_res_query (Entry + ReturnAfter)"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "rage_hook: shadow_res_query not installed (another build?)");
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "rage_hook: failed to allocate shadow_res_query return stub");
        }
    }

    // Built-in Hooks #3-#8: complete 6/6 RAGE 9 RT BVH dispatch layer.
    let early_bvh = if ab_bvh_skip { false } else { rage_bvh_skip_env() };
    BVH_EARLY_EXIT.store(early_bvh, Ordering::Release);
    for (slot, rva, prologue, stub_cell, before_fn, after_fn) in [
        (
            &BVH_BUILD_1_HOOK,
            sdk::FN_BVH_BUILD_BATCHED_1,
            sdk::PROLOGUE_BVH_BUILD_BATCHED,
            &BVH_BUILD_1_RET_STUB,
            on_bvh_build_1_before as Before,
            on_bvh_build_1_after as ReturnAfter,
        ),
        (
            &BVH_BUILD_2_HOOK,
            sdk::FN_BVH_BUILD_BATCHED_2,
            sdk::PROLOGUE_BVH_BUILD_BATCHED,
            &BVH_BUILD_2_RET_STUB,
            on_bvh_build_2_before as Before,
            on_bvh_build_2_after as ReturnAfter,
        ),
        (
            &BVH_REHYDRATE_1_HOOK,
            sdk::FN_BVH_REHYDRATE_1,
            sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            &BVH_REHYDRATE_1_RET_STUB,
            on_bvh_rehydrate_1_before as Before,
            on_bvh_rehydrate_1_after as ReturnAfter,
        ),
        (
            &BVH_REHYDRATE_2_HOOK,
            sdk::FN_BVH_REHYDRATE_2,
            sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            &BVH_REHYDRATE_2_RET_STUB,
            on_bvh_rehydrate_2_before as Before,
            on_bvh_rehydrate_2_after as ReturnAfter,
        ),
        (
            &BVH_COPY_1_HOOK,
            sdk::FN_BVH_COPY_1,
            sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            &BVH_COPY_1_RET_STUB,
            on_bvh_copy_1_before as Before,
            on_bvh_copy_1_after as ReturnAfter,
        ),
        (
            &BVH_COPY_2_HOOK,
            sdk::FN_BVH_COPY_2,
            sdk::PROLOGUE_BVH_REHYDRATE_COPY,
            &BVH_COPY_2_RET_STUB,
            on_bvh_copy_2_before as Before,
            on_bvh_copy_2_after as ReturnAfter,
        ),
    ] {
        let entry = base + rva;
        match make_return_stub(entry, after_fn) {
            Ok(stub) => {
                stub_cell.store(stub, Ordering::Release);
                // SAFETY: verified bounds and no title thread running yet.
                match unsafe { install_entry_detour(slot, entry, prologue, None, before_fn) } {
                    Ok(thunk) => {
                        installed_names.push(slot.name);
                        tracing::info!(
                            hook = slot.name,
                            rva = format_args!("{rva:#x}"),
                            thunk = format_args!("{thunk:#x}"),
                            ret_stub = format_args!("{stub:#x}"),
                            bvh_early_exit = early_bvh,
                            "rage_hook: installed BVH profiler/gate hook (Entry + ReturnAfter)"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(hook = slot.name, error = %e, "rage_hook: BVH hook not installed");
                    }
                }
            }
            Err(e) => {
                tracing::warn!(hook = slot.name, error = %e, "rage_hook: failed to allocate BVH return stub");
            }
        }
    }

    // Built-in Hook #9: RAGE 9 unconditional per-frame BVH job update (`0x16ef290`).
    let bvh_job_skip = if ab_bvh_job { false } else { rage_bvh_job_skip_env() };
    BVH_JOB_SKIP.store(bvh_job_skip, Ordering::Release);
    let entry_bvh_job = base + sdk::FN_BVH_JOB_UPDATE;
    match make_return_stub(entry_bvh_job, on_bvh_job_update_after) {
        Ok(stub) => {
            BVH_JOB_UPDATE_RET_STUB.store(stub, Ordering::Release);
            // SAFETY: verified bounds and no title thread running yet.
            match unsafe {
                install_entry_detour(
                    &BVH_JOB_UPDATE_HOOK,
                    entry_bvh_job,
                    sdk::PROLOGUE_BVH_REHYDRATE_COPY,
                    None,
                    on_bvh_job_update_before,
                )
            } {
                Ok(thunk) => {
                    installed_names.push(BVH_JOB_UPDATE_HOOK.name);
                    tracing::info!(
                        hook = BVH_JOB_UPDATE_HOOK.name,
                        rva = format_args!("{:#x}", sdk::FN_BVH_JOB_UPDATE),
                        thunk = format_args!("{thunk:#x}"),
                        ret_stub = format_args!("{stub:#x}"),
                        bvh_job_skip,
                        "rage_hook: installed bvh_job_update (Entry + ReturnAfter)"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "rage_hook: bvh_job_update not installed");
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "rage_hook: failed to allocate bvh_job_update return stub");
        }
    }

    // Built-in Hook #10: RAGE 9 RT / Stochastic Reflections settings init (`0x15eb440`).
    let sr_fallback = if ab_sr_fb { false } else { rage_sr_fallback_env() };
    SR_NON_RT_FALLBACK.store(sr_fallback, Ordering::Release);
    let entry_sr_init = base + sdk::FN_INIT_RT_SR_SETTINGS;
    match make_return_stub(entry_sr_init, on_init_rt_sr_after) {
        Ok(stub) => {
            INIT_RT_SR_RET_STUB.store(stub, Ordering::Release);
            // SAFETY: verified bounds and no title thread running yet.
            match unsafe {
                install_entry_detour(
                    &INIT_RT_SR_HOOK,
                    entry_sr_init,
                    sdk::PROLOGUE_INIT_RT_SR_SETTINGS,
                    None,
                    on_init_rt_sr_before,
                )
            } {
                Ok(thunk) => {
                    installed_names.push(INIT_RT_SR_HOOK.name);
                    tracing::info!(
                        rva = format_args!("{:#x}", sdk::FN_INIT_RT_SR_SETTINGS),
                        thunk = format_args!("{thunk:#x}"),
                        ret_stub = format_args!("{stub:#x}"),
                        sr_fallback,
                        "rage_hook: installed init_rt_sr_settings (Entry + ReturnAfter)"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "rage_hook: init_rt_sr_settings not installed");
                }
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "rage_hook: failed to allocate init_rt_sr_settings return stub");
        }
    }

    if !full_rage_hook {
        LIVE_THREADS_STARTED.store(true, Ordering::Release);
        return;
    }

    // Optional R3 env switch (`VICTORY_RAGE_SAMPLE=1`, default OFF).
    if std::env::var_os("VICTORY_RAGE_SAMPLE").is_some_and(|v| v == "1") {
        set_sampling_enabled(true);
    }

    // Apply initial `rage-hooks.txt` while 0 title threads execute (`quiesce_threads = false`).
    let hot_path = hot_file_path();
    let (init_mtime, init_overrides) = match read_consistent_file(&hot_path, None) {
        Some((mtime, text)) => {
            let (_, ov) = apply_hot_config_inner(&text, false);
            (Some(mtime), ov)
        }
        None => (None, HotOverrides::default()),
    };
    LIVE_THREADS_STARTED.store(true, Ordering::Release);

    tracing::info!(
        hooks = ?installed_names,
        pdata_functions = pdata_count,
        hot_file = %hot_path.display(),
        "rage_hook: active v7 Stage 20 Track R (is_rage_active=true)"
    );
    println!(
        "rage_hook      active v7 (hooks: {}, pdata: {} fns, live control: {})",
        installed_names.join(", "),
        pdata_count,
        hot_path.display()
    );

    spawn_hot_watcher(init_mtime, init_overrides);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree, VirtualProtect,
    };

    /// Serializes unit tests that configure process-wide `IMAGE_BASE` / `PDATA_TABLE` /
    /// `WRITABLE_DATA_RANGES` / `PENDING_WRITES` so multi-threaded `cargo test` never races.
    static TEST_STATE_LOCK: Mutex<()> = Mutex::new(());

    struct SyntheticImageGuard<'a> {
        _lock: std::sync::MutexGuard<'a, ()>,
        mem: *mut u8,
    }

    impl<'a> SyntheticImageGuard<'a> {
        /// Allocates a 32 KiB synthetic mapped PE image:
        /// - `0x1000..0x3000`: `.text` (`PAGE_EXECUTE_READ`, executable code)
        /// - `0x3000..0x4000`: `.rdata` (`PAGE_READONLY`, read-only constants)
        /// - `0x4000..0x6000`: `.data` (`PAGE_READWRITE`, writable globals)
        /// - `0x6000..0x7000`: `.bss` (`PAGE_READWRITE`, writable zero-init globals)
        fn new(pdata: Vec<RuntimeFunctionEntry>) -> Self {
            let guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let size = 0x8000usize;
            // SAFETY: allocating 32 KiB private test memory.
            let mem = unsafe {
                VirtualAlloc(std::ptr::null(), size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
            } as *mut u8;
            assert!(!mem.is_null());
            let base = mem as usize;
            // SAFETY: setting per-section protections matching a real mapped PE.
            unsafe {
                let mut old = 0u32;
                assert_ne!(
                    VirtualProtect((base + 0x1000) as *const c_void, 0x2000, PAGE_EXECUTE_READ, &mut old),
                    0
                );
                assert_ne!(
                    VirtualProtect((base + 0x3000) as *const c_void, 0x1000, PAGE_READONLY, &mut old),
                    0
                );
            }
            *EXECUTABLE_TEXT_RANGES.lock().unwrap_or_else(|e| e.into_inner()) = vec![(0x1000, 0x3000)];
            *WRITABLE_DATA_RANGES.lock().unwrap_or_else(|e| e.into_inner()) =
                vec![(0x4000, 0x6000), (0x6000, 0x7000)];
            *PDATA_TABLE.lock().unwrap_or_else(|e| e.into_inner()) = pdata;
            PENDING_WRITES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            HAS_PENDING_WRITES.store(false, Ordering::Release);
            let _ = take_write_audit();
            ACTIVE_WATCHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            CACHED_PANEL_WATCHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            HAS_ACTIVE_WATCHES.store(false, Ordering::Release);
            LIVE_THREADS_STARTED.store(false, Ordering::Release);
            IMAGE_BASE.store(base, Ordering::Relaxed);
            IMAGE_SIZE.store(size, Ordering::Relaxed);
            RAGE_ACTIVE.store(true, Ordering::Release);
            Self { _lock: guard, mem }
        }

        fn base(&self) -> usize {
            self.mem as usize
        }
    }

    impl Drop for SyntheticImageGuard<'_> {
        fn drop(&mut self) {
            set_sampling_enabled(false);
            RAGE_ACTIVE.store(false, Ordering::Release);
            IMAGE_BASE.store(0, Ordering::Relaxed);
            IMAGE_SIZE.store(0, Ordering::Relaxed);
            EXECUTABLE_TEXT_RANGES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            WRITABLE_DATA_RANGES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            PDATA_TABLE.lock().unwrap_or_else(|e| e.into_inner()).clear();
            PENDING_WRITES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            HAS_PENDING_WRITES.store(false, Ordering::Release);
            ACTIVE_WATCHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            CACHED_PANEL_WATCHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
            HAS_ACTIVE_WATCHES.store(false, Ordering::Release);
            let mut meta = DYN_SLOT_META.lock().unwrap_or_else(|e| e.into_inner());
            for i in 0..MAX_DYN_HOOKS {
                DYN_SLOT_ENABLED[i].store(0, Ordering::Release);
                DYN_SLOT_INSTALLED[i].store(0, Ordering::Release);
                meta[i] = None;
            }
            drop(meta);
            // SAFETY: freeing test image allocated in `SyntheticImageGuard::new`.
            unsafe {
                VirtualFree(self.mem.cast(), 0, MEM_RELEASE);
            }
        }
    }

    static TEST_HOOK_SLOT: HookSlot = HookSlot::new("test_detour_v2", 0, HookKind::Entry, true);
    static TEST_SEEN_RCX: AtomicU64 = AtomicU64::new(0);
    static TEST_SEEN_RDX: AtomicU64 = AtomicU64::new(0);

    unsafe extern "C" fn test_before(regs: *mut Regs) {
        if !TEST_HOOK_SLOT.is_enabled() {
            TEST_HOOK_SLOT.record_call(false, None);
            return;
        }
        // SAFETY: valid saved register frame from thunk.
        let r = unsafe { &mut *regs };
        TEST_SEEN_RCX.store(r.rcx, Ordering::Relaxed);
        TEST_SEEN_RDX.store(r.rdx, Ordering::Relaxed);
        r.rdx = r.rdx.wrapping_add(100);
        TEST_HOOK_SLOT.record_call(true, Some(42));
    }

    #[test]
    fn auto_relocator_detects_call_and_rip_modrm_and_uninstalls_cleanly() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let sample = [
            0x48u8, 0x83, 0xec, 0x28,
            0xe8, 0x11, 0x22, 0x33, 0x44,
            0x48, 0x8b, 0x05, 0xaa, 0xbb, 0xcc, 0xdd,
        ];
        assert_eq!(find_rip_rel32_offsets(&sample).unwrap(), vec![5, 12]);

        // SAFETY: self-contained RWX allocation for detour execution test.
        unsafe {
            let mem = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!mem.is_null());
            let target_addr = mem as usize;
            let callee_addr = target_addr + 0x100;

            let callee_bytes = [0x48u8, 0x8d, 0x04, 0x11, 0xc3];
            std::ptr::copy_nonoverlapping(callee_bytes.as_ptr(), callee_addr as *mut u8, callee_bytes.len());

            let rel = (callee_addr as i64 - (target_addr as i64 + 9)) as i32;
            let mut target_code = vec![0x48u8, 0x83, 0xec, 0x28, 0xe8];
            target_code.extend_from_slice(&rel.to_le_bytes());
            let prologue = target_code.clone();
            target_code.extend_from_slice(&[0x48, 0x83, 0xc4, 0x28, 0xc3]);
            std::ptr::copy_nonoverlapping(target_code.as_ptr(), mem, target_code.len());

            let f: extern "system" fn(u64, u64) -> u64 = std::mem::transmute(mem);
            assert_eq!(f(10, 20), 30);

            let thunk = install_entry_detour(&TEST_HOOK_SLOT, target_addr, &prologue, None, test_before)
                .expect("install auto-relocating detour");
            assert_ne!(thunk, 0);
            assert!(TEST_HOOK_SLOT.installed.load(Ordering::Relaxed));

            assert_eq!(f(10, 20), 130);
            assert_eq!(TEST_SEEN_RCX.load(Ordering::Relaxed), 10);
            assert_eq!(TEST_SEEN_RDX.load(Ordering::Relaxed), 20);

            assert!(apply_hot_config("hook.test_detour_v2 = 0\n") >= 1);
            assert_eq!(f(10, 20), 30);

            assert!(apply_hot_config("hook.test_detour_v2 = 1\n") >= 1);
            assert_eq!(f(5, 7), 112);

            let calls_before = TEST_HOOK_SLOT.calls.load(Ordering::Relaxed);
            assert!(uninstall_hook("test_detour_v2").expect("uninstall"));
            assert!(!TEST_HOOK_SLOT.installed.load(Ordering::Relaxed));
            assert_eq!(std::slice::from_raw_parts(mem, prologue.len()), prologue.as_slice());
            assert_eq!(f(10, 20), 30);
            assert_eq!(TEST_HOOK_SLOT.calls.load(Ordering::Relaxed), calls_before);

            VirtualFree(mem.cast(), 0, MEM_RELEASE);
        }
    }

    static TEST_RET_SLOT: HookSlot = HookSlot::new("test_ret_v2", 0, HookKind::EntryWithReturn, true);
    static TEST_RET_STUB_ADDR: AtomicUsize = AtomicUsize::new(0);
    std::thread_local! {
        static TEST_RET_SAVED: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn test_ret_before(regs: *mut Regs) {
        if !TEST_RET_SLOT.is_enabled() {
            return;
        }
        // SAFETY: valid saved register frame from thunk.
        let r = unsafe { &mut *regs };
        TEST_RET_SAVED.with(|s| s.borrow_mut().push(r.ret));
        r.ret = TEST_RET_STUB_ADDR.load(Ordering::Acquire) as u64;
        TEST_RET_SLOT.record_call(true, None);
    }

    unsafe extern "C" fn test_ret_after(rax_ptr: *mut u64, ret_slot: *mut u64) {
        let orig = TEST_RET_SAVED.with(|s| s.borrow_mut().pop()).unwrap();
        // SAFETY: valid stack slots prepared by `make_return_stub`.
        unsafe {
            *ret_slot = orig;
            *rax_ptr = (*rax_ptr).wrapping_mul(2);
        }
    }

    #[test]
    fn return_after_hook_mutates_rax_and_restores_caller() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: self-contained RWX page for return hook test.
        unsafe {
            let mem = VirtualAlloc(std::ptr::null(), 0x1000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as *mut u8;
            assert!(!mem.is_null());
            let target_addr = mem as usize;
            let code = [
                0x53u8, 0x48, 0x83, 0xec, 0x20,
                0x48, 0x8d, 0x04, 0x11,
                0x48, 0x83, 0xc4, 0x20, 0x5b, 0xc3,
            ];
            std::ptr::copy_nonoverlapping(code.as_ptr(), mem, code.len());
            let f: extern "system" fn(u64, u64) -> u64 = std::mem::transmute(mem);
            assert_eq!(f(12, 30), 42);

            let stub = make_return_stub(target_addr, test_ret_after).expect("return stub");
            TEST_RET_STUB_ADDR.store(stub, Ordering::Release);
            install_entry_detour(&TEST_RET_SLOT, target_addr, &code[..5], None, test_ret_before)
                .expect("install entry+return hook");

            assert_eq!(f(12, 30), 84);
            assert!(toggle_hook("test_ret_v2", false));
            assert_eq!(f(12, 30), 42);

            assert!(uninstall_hook("test_ret_v2").expect("uninstall ret hook"));
            assert_eq!(f(12, 30), 42);
            VirtualFree(mem.cast(), 0, MEM_RELEASE);
        }
    }

    #[test]
    fn sdk_prologues_match_real_game_scarlett_master_pe() {
        let Some(path) = std::env::var_os("VICTORY_TEST_TITLE_EXE") else {
            return;
        };
        let Ok(pe) = std::fs::read(path) else {
            return;
        };
        let pe_off = u32::from_le_bytes(pe[0x3c..0x40].try_into().unwrap()) as usize;
        let num_sec = u16::from_le_bytes(pe[pe_off + 6..pe_off + 8].try_into().unwrap()) as usize;
        let opt_size = u16::from_le_bytes(pe[pe_off + 20..pe_off + 22].try_into().unwrap()) as usize;
        let sec_base = pe_off + 24 + opt_size;
        let rva_to_off = |rva: usize| -> usize {
            for i in 0..num_sec {
                let s = sec_base + i * 40;
                let va = u32::from_le_bytes(pe[s + 12..s + 16].try_into().unwrap()) as usize;
                let vs = u32::from_le_bytes(pe[s + 8..s + 12].try_into().unwrap()) as usize;
                let raw = u32::from_le_bytes(pe[s + 20..s + 24].try_into().unwrap()) as usize;
                if rva >= va && rva < va + vs {
                    return raw + (rva - va);
                }
            }
            panic!("RVA {rva:#x} not in any section");
        };
        for (name, rva, expected) in [
            ("FN_WORLD_LOD_UPDATE", sdk::FN_WORLD_LOD_UPDATE, sdk::PROLOGUE_WORLD_LOD_UPDATE),
            ("FN_INIT_STREAMING_POOLS", sdk::FN_INIT_STREAMING_POOLS, sdk::PROLOGUE_INIT_STREAMING_POOLS),
            ("FN_GET_SHADOW_RES", sdk::FN_GET_SHADOW_RES, sdk::PROLOGUE_GET_SHADOW_RES),
            ("FN_SET_VOLUMETRIC_RES", sdk::FN_SET_VOLUMETRIC_RES, sdk::PROLOGUE_SET_VOLUMETRIC_RES),
            ("FN_BVH_BUILD_BATCHED_1", sdk::FN_BVH_BUILD_BATCHED_1, sdk::PROLOGUE_BVH_BUILD_BATCHED),
            ("FN_BVH_BUILD_BATCHED_2", sdk::FN_BVH_BUILD_BATCHED_2, sdk::PROLOGUE_BVH_BUILD_BATCHED),
            ("FN_BVH_REHYDRATE_1", sdk::FN_BVH_REHYDRATE_1, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_BVH_REHYDRATE_2", sdk::FN_BVH_REHYDRATE_2, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_BVH_COPY_1", sdk::FN_BVH_COPY_1, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_BVH_COPY_2", sdk::FN_BVH_COPY_2, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_BVH_SKINNING_PASSES", sdk::FN_BVH_SKINNING_PASSES, sdk::PROLOGUE_BVH_SKINNING_PASSES),
            ("FN_BVH_JOB_UPDATE", sdk::FN_BVH_JOB_UPDATE, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_INIT_RT_SR_SETTINGS", sdk::FN_INIT_RT_SR_SETTINGS, sdk::PROLOGUE_INIT_RT_SR_SETTINGS),
            ("FN_DYNRES_UPDATE", sdk::FN_DYNRES_UPDATE, sdk::PROLOGUE_DYNRES_UPDATE),
            ("FN_WAIT_QUEUE_FENCE", sdk::FN_WAIT_QUEUE_FENCE, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_DSTORAGE_POLL_COMPLETE", sdk::FN_DSTORAGE_POLL_COMPLETE, sdk::PROLOGUE_DSTORAGE_POLL_COMPLETE),
            ("FN_PGSTREAMER_SPIN_WAIT", sdk::FN_PGSTREAMER_SPIN_WAIT, sdk::PROLOGUE_PGSTREAMER_SPIN_WAIT),
            ("FN_AUD_CLEAR_SUBMIX_BUF", sdk::FN_AUD_CLEAR_SUBMIX_BUF, sdk::PROLOGUE_AUD_CLEAR_SUBMIX_BUF),
            ("FN_W6_RING_ALLOC_CORE", sdk::FN_W6_RING_ALLOC_CORE, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_W6_GFX_ARENA_SUBALLOC", sdk::FN_W6_GFX_ARENA_SUBALLOC, sdk::PROLOGUE_W6_GFX_ARENA_SUBALLOC),
            ("FN_W6_CS_ARENA_SUBALLOC", sdk::FN_W6_CS_ARENA_SUBALLOC, sdk::PROLOGUE_BVH_SKINNING_PASSES),
            ("FN_W6_DYN_VBIB_RESERVE", sdk::FN_W6_DYN_VBIB_RESERVE, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_W6_GFX_DESC_TABLE_COPY", sdk::FN_W6_GFX_DESC_TABLE_COPY, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_W6_CS_DESC_TABLE_COPY", sdk::FN_W6_CS_DESC_TABLE_COPY, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_W6_MAT_CONST_ALLOC", sdk::FN_W6_MAT_CONST_ALLOC, sdk::PROLOGUE_W6_MAT_CONST_ALLOC),
            ("FN_W6_POOL_SUBALLOC", sdk::FN_W6_POOL_SUBALLOC, sdk::PROLOGUE_W6_POOL_SUBALLOC),
            ("FN_W6_FLUSH_RINGS_390", sdk::FN_W6_FLUSH_RINGS_390, sdk::PROLOGUE_W6_FLUSH_RINGS_390),
            ("FN_W6_FLUSH_SUBMIT_ARGS_A", sdk::FN_W6_FLUSH_SUBMIT_ARGS_A, sdk::PROLOGUE_W6_FLUSH_SUBMIT_ARGS),
            ("FN_W6_FLUSH_SUBMIT_ARGS_B", sdk::FN_W6_FLUSH_SUBMIT_ARGS_B, sdk::PROLOGUE_W6_FLUSH_SUBMIT_ARGS),
            ("FN_W6_FLUSH_DRAW_LIST_BODY", sdk::FN_W6_FLUSH_DRAW_LIST_BODY, sdk::PROLOGUE_BVH_REHYDRATE_COPY),
            ("FN_W6_INST_POOL48_ALLOC", sdk::FN_W6_INST_POOL48_ALLOC, sdk::PROLOGUE_WORLD_LOD_UPDATE),
            ("FN_W6_BUMP_POOL48_ALLOC", sdk::FN_W6_BUMP_POOL48_ALLOC, sdk::PROLOGUE_W6_BUMP_POOL48_ALLOC),
            ("FN_W6_CACHE_FLUSH_RANGE", sdk::FN_W6_CACHE_FLUSH_RANGE, sdk::PROLOGUE_W6_CACHE_FLUSH_RANGE),
            ("FN_W6_WRITE_SITE_1_FN", sdk::FN_W6_WRITE_SITE_1_FN, sdk::PROLOGUE_BVH_BUILD_BATCHED),
            ("FN_W6_WRITE_SITE_2_FN", sdk::FN_W6_WRITE_SITE_2_FN, sdk::PROLOGUE_W6_WRITE_SITE_2_FN),
        ] {
            let off = rva_to_off(rva);
            assert_eq!(&pe[off..off + expected.len()], expected, "{name} @ {rva:#x} mismatch");
            let rels = find_rip_rel32_offsets(expected).unwrap_or_else(|e| panic!("scanner failed on {name}: {e}"));
            if name == "FN_INIT_STREAMING_POOLS" {
                assert_eq!(rels, vec![5], "expected E8 rel32 at offset 5 for FN_INIT_STREAMING_POOLS");
            }
            if name == "FN_W6_FLUSH_RINGS_390" {
                assert_eq!(rels, vec![6], "expected MOV EDX, [RIP+disp32] at offset 6 for FN_W6_FLUSH_RINGS_390");
            }
        }
    }

    #[test]
    fn safe_memory_reader_and_hex_formatter_work() {
        let buf = [0x41u8, 0x42, 0x00, 0x7e, 0xff];
        let got = read_safe_bytes(buf.as_ptr() as usize, buf.len()).expect("stack slice readable");
        assert_eq!(got, buf);
        assert!(read_safe_bytes(0x100, 16).is_none());
        assert!(read_safe_bytes(buf.as_ptr() as usize, 0).is_none());
        assert_eq!(format_hex_ascii(&buf), "41 42 00 7e ff |AB.~.|");
        assert_eq!(parse_u64_auto("0x2a"), Some(42));
        assert_eq!(parse_u64_auto("42"), Some(42));
    }

    #[test]
    fn skip_detour_thunk_executes_both_skip_and_fallthrough_paths() {
        static SKIP_MODE: AtomicBool = AtomicBool::new(false);
        static SEEN_ARG: AtomicU64 = AtomicU64::new(0);

        unsafe extern "C" fn gate(regs: *mut Regs) -> u8 {
            // SAFETY: valid saved register frame from skip thunk.
            let r = unsafe { &mut *regs };
            SEEN_ARG.store(r.rcx, Ordering::Relaxed);
            if SKIP_MODE.load(Ordering::Relaxed) {
                r.rax = 0x7777;
                1
            } else {
                0
            }
        }

        // SAFETY: allocating isolated RWX pages for skip-detour execution test.
        let page = unsafe { VirtualAlloc(std::ptr::null(), 8192, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) } as usize;
        assert_ne!(page, 0);
        let fn_addr = page;
        let thunk_addr = page + 4096;
        let code: [u8; 8] = [0x48, 0x89, 0xC8, 0x48, 0x83, 0xC0, 0x0A, 0xC3];
        // SAFETY: copying machine code into allocated page.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), fn_addr as *mut u8, code.len()) };

        let thunk = build_skip_detour_thunk(gate as *const () as usize, &code[..7], fn_addr, thunk_addr, None)
            .expect("build skip thunk");
        // SAFETY: writing detour jump and flushing icache on test page.
        unsafe {
            std::ptr::copy_nonoverlapping(thunk.as_ptr(), thunk_addr as *mut u8, thunk.len());
            let rel = i32::try_from(thunk_addr as i64 - (fn_addr as i64 + 5)).unwrap();
            let mut jmp = [0x90u8; 7];
            jmp[0] = 0xE9;
            jmp[1..5].copy_from_slice(&rel.to_le_bytes());
            std::ptr::copy_nonoverlapping(jmp.as_ptr(), fn_addr as *mut u8, 7);
            FlushInstructionCache(GetCurrentProcess(), page as *const c_void, 8192);
        }

        // SAFETY: transmuting verified x64 test function.
        let target: unsafe extern "C" fn(u64) -> u64 = unsafe { std::mem::transmute(fn_addr) };

        SKIP_MODE.store(false, Ordering::SeqCst);
        // SAFETY: calling test function.
        assert_eq!(unsafe { target(42) }, 52);
        assert_eq!(SEEN_ARG.load(Ordering::Relaxed), 42);

        SKIP_MODE.store(true, Ordering::SeqCst);
        // SAFETY: calling test function.
        assert_eq!(unsafe { target(99) }, 0x7777);
        assert_eq!(SEEN_ARG.load(Ordering::Relaxed), 99);

        // SAFETY: freeing test page.
        unsafe { VirtualFree(page as *mut c_void, 0, MEM_RELEASE) };
    }

    #[test]
    fn section_guard_allows_only_writable_non_exec_data_and_bss() {
        let mut pe = vec![0u8; 640];
        pe[0..2].copy_from_slice(b"MZ");
        let pe_off = 0x80usize;
        pe[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
        pe[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
        pe[pe_off + 6..pe_off + 8].copy_from_slice(&5u16.to_le_bytes());
        pe[pe_off + 20..pe_off + 22].copy_from_slice(&0xF0u16.to_le_bytes());
        let opt = pe_off + 24;
        pe[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
        pe[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
        // Exception directory (#3) at RVA 0x7000, size 0x30
        let exc_off = opt + 112 + 3 * 8;
        pe[exc_off..exc_off + 4].copy_from_slice(&0x7000u32.to_le_bytes());
        pe[exc_off + 4..exc_off + 8].copy_from_slice(&0x30u32.to_le_bytes());

        let sec = pe_off + 24 + 0xF0;
        let put_sec = |buf: &mut [u8], idx: usize, name: &[u8], va: u32, vs: u32, ch: u32| {
            let s = sec + idx * 40;
            buf[s..s + name.len()].copy_from_slice(name);
            buf[s + 8..s + 12].copy_from_slice(&vs.to_le_bytes());
            buf[s + 12..s + 16].copy_from_slice(&va.to_le_bytes());
            buf[s + 36..s + 40].copy_from_slice(&ch.to_le_bytes());
        };
        put_sec(&mut pe, 0, b".text", 0x1000, 0x2000, 0x6000_0020);
        put_sec(&mut pe, 1, b".rdata", 0x3000, 0x1000, 0x4000_0040);
        put_sec(&mut pe, 2, b".data", 0x4000, 0x2000, 0xC000_0040);
        put_sec(&mut pe, 3, b".bss", 0x6000, 0x1000, 0xC000_0080);
        put_sec(&mut pe, 4, b".data", 0x7000, 0x1000, 0xE000_0020); // RWX rejected!

        let data_ranges = parse_writable_data_sections(&pe, 0x9000).expect("parse data sections");
        assert_eq!(data_ranges, vec![(0x4000, 0x6000), (0x6000, 0x7000)]);
        let text_ranges = parse_executable_text_sections(&pe, 0x9000).expect("parse text sections");
        assert_eq!(text_ranges, vec![(0x1000, 0x3000)]);
        let exc = parse_exception_directory_rva(&pe).expect("parse exception dir");
        assert_eq!(exc, Some((0x7000, 0x30)));
    }

    #[test]
    fn ordered_hot_config_preserves_sequence_and_peek_never_sets_overrides() {
        let _guard = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        WRITABLE_DATA_RANGES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        RAGE_ACTIVE.store(false, Ordering::Release);
        BVH_SKIPPED_BATCHES.store(7, Ordering::Relaxed);
        BVH_JOB_UPDATE_SKIPPED.store(9, Ordering::Relaxed);
        let cfg = "\
            peek.u32.first = 0x4000\n\
            peek.second = 0x4004:u16\n\
            hexdump.a = 0x4000:16\n\
            hexdump.b = 0x4010:16\n\
            profile_reset = 1\n";
        let (applied, ov) = apply_hot_config_with_overrides(cfg);
        assert_eq!(applied, 5);
        assert_eq!(ov, HotOverrides::default(), "diagnostic keys must not override env/F1 globals");
        assert_eq!(BVH_SKIPPED_BATCHES.load(Ordering::Relaxed), 0);
        assert_eq!(BVH_JOB_UPDATE_SKIPPED.load(Ordering::Relaxed), 0);

        PENDING_WRITES.lock().unwrap_or_else(|e| e.into_inner()).clear();
        HAS_PENDING_WRITES.store(false, Ordering::Release);
        let (_, ov2) = apply_hot_config_with_overrides("perf_profile = 30fps\nlod_scale = 0.85\n");
        assert!(ov2.lod_scale && ov2.shadow_cascades && !ov2.sr_fallback);
        let queued = PENDING_WRITES.lock().unwrap_or_else(|e| e.into_inner());
        let last_lod = queued
            .iter()
            .rev()
            .find_map(|w| match w.value {
                ScalarValue::F32(val) if w.rva == sdk::LOD_SCALE_GLOBAL => Some(val),
                _ => None,
            })
            .expect("queued lod_scale");
        assert!((last_lod - 0.85).abs() < 1e-6);
    }

    // -----------------------------------------------------------------------
    // R9 Unit Tests: R1–R7 Verification Without the Game
    // -----------------------------------------------------------------------

    #[test]
    fn pdata_parsing_begin_validation_and_rip_binary_search() {
        let mut raw = Vec::new();
        for (b, e, u) in [
            (0x2200u32, 0x2280u32, 0x7100u32),
            (0x0000, 0x0000, 0x0000), // zero padding ignored
            (0x1040, 0x1100, 0x7000),
            (0x1800, 0x1800, 0x7050), // empty range ignored
            (0x9000, 0x9500, 0x7200), // exceeds image_size (0x8000) ignored
        ] {
            raw.extend_from_slice(&b.to_le_bytes());
            raw.extend_from_slice(&e.to_le_bytes());
            raw.extend_from_slice(&u.to_le_bytes());
        }
        let table = parse_pdata_bytes(&raw, 0x8000);
        assert_eq!(
            table,
            vec![
                RuntimeFunctionEntry { begin_rva: 0x1040, end_rva: 0x1100, unwind_rva: 0x7000 },
                RuntimeFunctionEntry { begin_rva: 0x2200, end_rva: 0x2280, unwind_rva: 0x7100 },
            ]
        );
        // Exact BeginAddress required by R1
        assert_eq!(is_pdata_function_start(&table, 0x1040).map(|e| e.end_rva), Some(0x1100));
        assert!(is_pdata_function_start(&table, 0x1044).is_none());
        assert!(is_pdata_function_start(&table, 0x2280).is_none());

        // Interior RIP -> BeginAddress binary search required by R3
        assert_eq!(lookup_pdata_function(&table, 0x103f), None);
        assert_eq!(lookup_pdata_function(&table, 0x1040).map(|e| e.begin_rva), Some(0x1040));
        assert_eq!(lookup_pdata_function(&table, 0x10ab).map(|e| e.begin_rva), Some(0x1040));
        assert_eq!(lookup_pdata_function(&table, 0x1100), None);
        assert_eq!(lookup_pdata_function(&table, 0x227f).map(|e| e.begin_rva), Some(0x2200));
    }

    #[test]
    fn prologue_scanner_handles_avx2_vex_and_rejects_short_branches_or_early_ret() {
        // Zen 2 AVX2 prologue: `push rbx; sub rsp, 0x30; vmovaps [rsp+0x20], xmm6; vmovss xmm0, [rip+0x1234]`
        let vex_prologue = [
            0x53u8, // push rbx (1B)
            0x48, 0x83, 0xec, 0x30, // sub rsp, 0x30 (4B -> 5B boundary!)
            0xc5, 0xf8, 0x29, 0x74, 0x24, 0x20, // vmovaps [rsp+0x20], xmm6 (6B)
            0xc5, 0xfa, 0x10, 0x05, 0x34, 0x12, 0x00, 0x00, // vmovss xmm0, [rip+0x1234] (disp @ 15)
        ];
        let (plen, rels) = measure_prologue(&vex_prologue, 5).expect("measure 5B");
        assert_eq!(plen, 5);
        assert!(rels.is_empty());
        assert_eq!(find_rip_rel32_offsets(&vex_prologue).unwrap(), vec![15]);

        // Early `ret` (`0xC3`) before 5 bytes must be rejected!
        let tiny_ret = [0x31u8, 0xc0, 0xc3, 0xcc, 0xcc, 0xcc];
        assert!(measure_prologue(&tiny_ret, 5).is_err());

        // Short `je rel8` (`0x74`) must be rejected!
        let short_jcc = [0x85u8, 0xc9, 0x74, 0x10, 0x48, 0x89, 0xc8];
        assert!(measure_prologue(&short_jcc, 5).is_err());
    }

    #[test]
    fn dynamic_hooks_r1_execute_preserve_xmm_and_stack_args_and_remove_atomically() {
        let pdata = vec![
            RuntimeFunctionEntry { begin_rva: 0x1100, end_rva: 0x1180, unwind_rva: 0x3000 },
            RuntimeFunctionEntry { begin_rva: 0x1200, end_rva: 0x1280, unwind_rva: 0x3010 },
            RuntimeFunctionEntry { begin_rva: 0x4100, end_rva: 0x4140, unwind_rva: 0x3020 }, // in .data, not .text!
        ];
        let img = SyntheticImageGuard::new(pdata);
        let base = img.base();

        // Function 1 at `.text` RVA `0x1100`:
        // Takes `(rcx, rdx, r8, r9, stack_arg5 @ [rsp+0x28])` -> returns `rcx + rdx + r8 + r9 + stack_arg5`.
        // Prologue (`7` bytes): `push rbx; push rsi; push rdi; sub rsp, 0x20` (`53 56 57 48 83 ec 20`)
        // Body:
        //   mov rax, [rsp + 0x20 + 0x18 + 0x28] -> `[rsp + 0x60]` (`48 8b 44 24 60`)
        //   add rax, rcx (`48 01 c8`)
        //   add rax, rdx (`48 01 d0`)
        //   add rax, r8  (`4c 01 c0`)
        //   add rax, r9  (`4c 01 c8`)
        //   add rsp, 0x20; pop rdi; pop rsi; pop rbx; ret (`48 83 c4 20 5f 5e 5b c3`)
        let fn1_code: &[u8] = &[
            0x53, 0x56, 0x57, 0x48, 0x83, 0xec, 0x20,
            0x48, 0x8b, 0x44, 0x24, 0x60,
            0x48, 0x01, 0xc8,
            0x48, 0x01, 0xd0,
            0x4c, 0x01, 0xc0,
            0x4c, 0x01, 0xc8,
            0x48, 0x83, 0xc4, 0x20, 0x5f, 0x5e, 0x5b, 0xc3,
        ];

        // Function 2 at `.text` RVA `0x1200`:
        // Takes `(xmm0: f64, xmm1: f64)` and adds a `.rdata` RIP-relative `f64` constant (`10.5`) at RVA `0x3100`!
        // Prologue (`8` bytes): `f2 0f 58 05 <disp32>` (`addsd xmm0, [rip + disp32]`)
        // Body: `f2 0f 58 c1 c3` (`addsd xmm0, xmm1; ret`)
        let rdata_const_addr = base + 0x3100;
        let fn2_addr = base + 0x1200;
        let disp_to_const = (rdata_const_addr as i64 - (fn2_addr as i64 + 8)) as i32;
        let mut fn2_code = vec![0xf2u8, 0x0f, 0x58, 0x05];
        fn2_code.extend_from_slice(&disp_to_const.to_le_bytes());
        fn2_code.extend_from_slice(&[0xf2, 0x0f, 0x58, 0xc1, 0xc3]);

        // SAFETY: populating synthetic `.text` and `.rdata` before calling.
        unsafe {
            let mut old = 0u32;
            VirtualProtect((base + 0x1000) as *const c_void, 0x3000, PAGE_EXECUTE_READWRITE, &mut old);
            std::ptr::copy_nonoverlapping(fn1_code.as_ptr(), (base + 0x1100) as *mut u8, fn1_code.len());
            std::ptr::copy_nonoverlapping(fn2_code.as_ptr(), (base + 0x1200) as *mut u8, fn2_code.len());
            std::ptr::write_unaligned(rdata_const_addr as *mut f64, 10.5f64);
            VirtualProtect((base + 0x1000) as *const c_void, 0x2000, PAGE_EXECUTE_READ, &mut old);
            VirtualProtect((base + 0x3000) as *const c_void, 0x1000, PAGE_READONLY, &mut old);
            FlushInstructionCache(GetCurrentProcess(), (base + 0x1000) as *const c_void, 0x2000);
        }

        // SAFETY: transmuting verified Win64 ABI test functions.
        let fn1: extern "C" fn(u64, u64, u64, u64, u64) -> u64 =
            unsafe { std::mem::transmute(base + 0x1100) };
        // SAFETY: transmuting verified Win64 ABI `f64` test function.
        let fn2: extern "C" fn(f64, f64) -> f64 =
            unsafe { std::mem::transmute(base + 0x1200) };

        assert_eq!(fn1(1, 2, 3, 4, 50), 60);
        assert!((fn2(2.25, 3.25) - 16.0).abs() < 1e-9);

        // Rejects non-BeginAddress (`0x1104`) and non-.text RVA (`0x4100`)!
        assert!(install_dynamic_hook(0x1104, "bad_mid", DynHookMode::Count, false).is_err());
        assert!(install_dynamic_hook(0x4100, "bad_data", DynHookMode::Count, false).is_err());

        // Install both via `rage-hooks.txt` config parser (`timing` + `count`)!
        reset_stats();
        let applied = apply_hot_config(
            "hook.add = 0x1100:sum_stack5:timing\n\
             hook.add = 0x1200:simd_rip:timing\n",
        );
        assert_eq!(applied, 2);

        // Verify 5th stack arg + `rax` return AND RIP-relocated `addsd` + `xmm0`/`xmm1` preservation!
        for _ in 0..5 {
            assert_eq!(fn1(10, 20, 30, 40, 500), 600);
            assert!((fn2(1.5, 4.0) - 16.0).abs() < 1e-9);
        }

        let snap = snapshot();
        let s1 = snap.iter().find(|h| h.name == "sum_stack5").expect("sum_stack5 in snapshot");
        let s2 = snap.iter().find(|h| h.name == "simd_rip").expect("simd_rip in snapshot");
        assert_eq!(s1.calls, 5);
        assert_eq!(s1.timed_calls, 5);
        assert_eq!(s2.calls, 5);
        assert_eq!(s2.timed_calls, 5);

        // Verify `ENGINE_SPLIT` captures both dynamic `timing` hooks!
        let split = take_engine_split(5.0).expect("ENGINE_SPLIT populated");
        assert!(split.contains("sum_stack5@0x1100="), "{split}");
        assert!(split.contains("simd_rip@0x1200="), "{split}");

        // Verify `hook.remove=sum_stack5` disables atomically WITHOUT unpatching `.text`!
        let text_first_byte_before =
            // SAFETY: reading `.text` byte at `base + 0x1100`.
            unsafe { *((base + 0x1100) as *const u8) };
        assert_eq!(text_first_byte_before, 0xE9);
        assert_eq!(apply_hot_config("hook.remove = sum_stack5\n"), 1);
        let text_first_byte_after =
            // SAFETY: verifying `.text` was NOT unpatched on live threads.
            unsafe { *((base + 0x1100) as *const u8) };
        assert_eq!(text_first_byte_after, 0xE9, "hook.remove must not rewrite .text");

        // Calls after `hook.remove` take the 2-instruction fast-path to relocated prologue!
        assert_eq!(fn1(7, 8, 9, 10, 100), 134);
        let snap_after = snapshot();
        let s1_after = snap_after.iter().find(|h| h.name == "sum_stack5").unwrap();
        assert!(!s1_after.enabled);
        assert_eq!(s1_after.calls, 5, "fast-path bypasses hook body completely");
    }

    #[test]
    fn frame_boundary_writes_r4_r5_enforce_sections_and_log_old_to_new_with_frame() {
        let img = SyntheticImageGuard::new(Vec::new());
        let base = img.base();

        // Seed initial `.data` (`0x4020` = `0.75f32`, `0x4024` = `4u32`) and `.bss` (`0x6010` = `-5i32`).
        // SAFETY: writing to `PAGE_READWRITE` `.data` and `.bss` of synthetic image.
        unsafe {
            std::ptr::write((base + 0x4020) as *mut f32, 0.75f32);
            std::ptr::write((base + 0x4024) as *mut u32, 4u32);
            std::ptr::write((base + 0x6010) as *mut i32, -5i32);
        }

        // Rejects `.text` (`0x1020`) and `.rdata` (`0x3020`), accepts `.data` & `.bss` pokes + watches!
        let cfg = "\
            poke.bad_text = 0x1020:u32:99\n\
            poke.bad_rdata = 0x3020:f32:1.5\n\
            poke.0 = 0x4020:f32:0.50\n\
            poke.1 = 0x4024:u32:2\n\
            poke.2 = 0x6010:i32:42\n\
            watch.lod = 0x4020:f32\n\
            watch.casc = 0x4024:u32\n\
            watch.bias = 0x6010:i32\n\
            watch.every = 60\n";
        let (applied, _) = apply_hot_config_with_overrides(cfg);
        // 3 valid pokes + 3 watches + 1 watch.every = 7 (`bad_text` & `bad_rdata` rejected!)
        assert_eq!(applied, 7);

        // Before `on_frame_boundary`, `.data` still holds old values!
        // SAFETY: reading synthetic `.data` globals.
        assert!((unsafe { read_global::<f32>(0x4020) }.unwrap() - 0.75).abs() < 1e-6);

        // Drain on frame boundary #120: applies atomically, updates watches, records audit!
        on_frame_boundary(120);

        // SAFETY: reading updated synthetic `.data`/`.bss` globals.
        assert!((unsafe { read_global::<f32>(0x4020) }.unwrap() - 0.50).abs() < 1e-6);
        // SAFETY: reading updated synthetic `.data`/`.bss` globals.
        assert_eq!(unsafe { read_global::<u32>(0x4024) }, Some(2));
        // SAFETY: reading updated synthetic `.data`/`.bss` globals.
        assert_eq!(unsafe { read_global::<i32>(0x6010) }, Some(42));

        let audits = take_write_audit();
        assert_eq!(audits.len(), 3);
        assert_eq!(audits[0].frame, 120);
        assert_eq!(audits[0].rva, 0x4020);
        assert_eq!(audits[0].old_value, "0.7500");
        assert_eq!(audits[0].new_value, "0.5000");

        let panel_lines = active_watch_lines();
        assert_eq!(
            panel_lines,
            vec![
                "W lod=0.5000".to_owned(),
                "W casc=2".to_owned(),
                "W bias=42".to_owned(),
            ]
        );
    }

    #[test]
    fn pointer_chain_r6_validates_virtual_query_and_decodes_structs_txt() {
        let structs_src = "\
            # Block syntax\n\
            struct CSettings {\n\
                +0x00 lod_scale: f32,\n\
                +0x04 cascades: u32,\n\
                +0x08 sub_ptr: ptr\n\
            }\n\
            // Simple line syntax\n\
            CSubInfo +0x00 magic u16\n\
            CSubInfo +0x08 exposure f64\n";
        let structs = parse_structs_text(structs_src).expect("parse both struct syntaxes");
        assert_eq!(structs.len(), 2);
        assert_eq!(structs["CSettings"].fields.len(), 3);
        assert_eq!(structs["CSubInfo"].fields.len(), 2);

        #[repr(C)]
        struct SubObj {
            magic: u16,
            _pad: [u8; 6],
            exposure: f64,
        }
        #[repr(C)]
        struct OuterObj {
            _pad: [u8; 0x10],
            mid_ptr: usize,
        }
        #[repr(C)]
        struct MidObj {
            _pad: [u8; 0x20],
            lod_scale: f32,
            cascades: u32,
            sub_ptr: usize,
        }

        let sub = Box::new(SubObj { magic: 0xBEEF, _pad: [0; 6], exposure: 1.25 });
        let sub_addr = (&*sub as *const SubObj) as usize;
        let mid = Box::new(MidObj {
            _pad: [0; 0x20],
            lod_scale: 0.85,
            cascades: 3,
            sub_ptr: sub_addr,
        });
        let mid_addr = (&*mid as *const MidObj) as usize;
        let outer = Box::new(OuterObj { _pad: [0; 0x10], mid_ptr: mid_addr });
        let root_slot: u64 = (&*outer as *const OuterObj) as usize as u64;
        let root_addr = (&raw const root_slot) as usize;

        // 1. Multi-level scalar dereference: `root -> +0x10 -> +0x20 : f32`
        let spec_f32 = parse_follow_spec("0x4000:+0x10:+0x20:f32").unwrap();
        let out_f32 = evaluate_follow_chain(root_addr, &spec_f32.offsets, &spec_f32.terminal, &structs)
            .expect("deref multi-level f32");
        assert!(out_f32.contains("0.8500"), "{out_f32}");

        // 2. Multi-level struct dereference: `root -> +0x10 -> +0x20 : struct:CSettings`
        let spec_st = parse_follow_spec("0x4000:+0x10:+0x20:struct:CSettings").unwrap();
        let out_st = evaluate_follow_chain(root_addr, &spec_st.offsets, &spec_st.terminal, &structs)
            .expect("deref struct CSettings");
        assert!(out_st.contains("lod_scale (+0x0): 0.8500"), "{out_st}");
        assert!(out_st.contains("cascades (+0x4): 3 (0x3)"), "{out_st}");

        // 3. 3-hop chain into `CSubInfo`: `root -> +0x10 -> +0x28 -> +0x0 : struct:CSubInfo`
        let spec_sub = parse_follow_spec("0x4000:+0x10:+0x28:+0x0:struct:CSubInfo").unwrap();
        let out_sub = evaluate_follow_chain(root_addr, &spec_sub.offsets, &spec_sub.terminal, &structs)
            .expect("deref 3-hop CSubInfo");
        assert!(out_sub.contains("48879 (0xbeef)") && out_sub.contains("1.250000"), "{out_sub}");

        // 4. Null pointer and `PAGE_NOACCESS` pointer are cleanly rejected without crashing!
        let null_slot: u64 = 0;
        assert!(
            evaluate_follow_chain(
                (&raw const null_slot) as usize,
                &[0x10],
                &FollowTerminal::Scalar(ScalarType::U32),
                &structs,
            )
            .is_err()
        );
        // SAFETY: reserving a `PAGE_NOACCESS` page to verify `VirtualQuery` rejection.
        unsafe {
            let noaccess = VirtualAlloc(std::ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_NOACCESS);
            assert!(!noaccess.is_null());
            let bad_slot: u64 = noaccess as usize as u64;
            let err = evaluate_follow_chain(
                (&raw const bad_slot) as usize,
                &[0x0],
                &FollowTerminal::Scalar(ScalarType::U32),
                &structs,
            );
            assert!(err.is_err(), "PAGE_NOACCESS target must be rejected");
            VirtualFree(noaccess, 0, MEM_RELEASE);
        }
    }

    #[test]
    fn snapshots_and_diffs_r7_detect_changes_and_refuse_victory_root() {
        let tmp = tempfile::tempdir().expect("tempdir outside repo");
        let mut data_a = vec![0u8; 64];
        data_a[0..4].copy_from_slice(&1.0f32.to_le_bytes());
        data_a[16..20].copy_from_slice(&4u32.to_le_bytes());

        let mut data_b = data_a.clone();
        data_b[0..4].copy_from_slice(&0.65f32.to_le_bytes());
        data_b[16..20].copy_from_slice(&2u32.to_le_bytes());

        save_snapshot_to_dir(tmp.path(), "before", 0x8000, &[(0x4000, &data_a)])
            .expect("save before snapshot");
        save_snapshot_to_dir(tmp.path(), "after", 0x8000, &[(0x4000, &data_b)])
            .expect("save after snapshot");

        let report = diff_snapshots_in_dir(tmp.path(), "before", "after", 200)
            .expect("diff before:after");
        assert_eq!(report.total_changed, 2);
        assert_eq!(report.entries[0].rva, 0x4000);
        assert!((report.entries[0].old_f32 - 1.0).abs() < 1e-6);
        assert!((report.entries[0].new_f32 - 0.65).abs() < 1e-6);
        assert_eq!(report.entries[1].rva, 0x4010);
        assert_eq!((report.entries[1].old_u32, report.entries[1].new_u32), (4, 2));

        // Enforce `.victory-root` refusal (`П1`)!
        let fake_repo = tmp.path().join("fake_repo");
        std::fs::create_dir_all(&fake_repo).unwrap();
        std::fs::write(fake_repo.join(".victory-root"), "").unwrap();
        let snaps_in_repo = fake_repo.join("snapshots");
        let refused = save_snapshot_to_dir(&snaps_in_repo, "illegal", 0x8000, &[(0x4000, &data_a)]);
        assert!(refused.is_err(), "must refuse saving snapshot inside .victory-root");
    }

    #[test]
    fn engine_split_and_engine_sample_formatters_and_thread_filter_work() {
        // Thread filter (`R3`) skips our workers and keeps RAGE title threads.
        assert!(is_non_title_thread_name("victory-submit"));
        assert!(is_non_title_thread_name("victory-list-3"));
        assert!(is_non_title_thread_name("victory-land-1"));
        assert!(is_non_title_thread_name("victory-rage-sample"));
        assert!(is_non_title_thread_name("tokio-runtime-worker"));
        assert!(is_non_title_thread_name("rayon-0"));
        assert!(!is_non_title_thread_name("RageRender"));
        assert!(!is_non_title_thread_name("RageWorker0"));
        assert!(!is_non_title_thread_name(""));

        // `ENGINE_SPLIT` top-N ordering (`R2`)
        let entries = vec![
            EngineSplitEntry {
                name: "lod_tick".into(),
                rva: 0x4fd0680,
                calls: 600,
                total_ns: 12_000_000,
                top_thread: "RageWorker0#101".into(),
                top_caller_rva: Some(0x123450),
            },
            EngineSplitEntry {
                name: "cull_pass".into(),
                rva: 0x2200100,
                calls: 60,
                total_ns: 45_000_000,
                top_thread: "RageMain#100".into(),
                top_caller_rva: Some(0x99880),
            },
        ];
        let split = format_engine_split(&entries, 30.0, 15).expect("format split");
        let pos_cull = split.find("cull_pass@0x2200100=1.50ms(2.0c,thr=RageMain#100,caller=+0x99880)").expect("cull_pass");
        let pos_lod = split.find("lod_tick@0x4fd0680=0.40ms(20.0c,thr=RageWorker0#101,caller=+0x123450)").expect("lod_tick");
        assert!(pos_cull < pos_lod, "cull_pass has higher ms/frame and must appear first");

        // `ENGINE_SAMPLE` top-N & suspend overhead (`R3`)
        let sample_hits = vec![
            (("RageRender#202".to_owned(), 0x3596520u32), 80u64),
            (("RageWorker1#205".to_owned(), 0x4fd0680u32), 20u64),
        ];
        let sample = format_engine_sample(&sample_hits, 5000, 100, 150, 22_500_000, 30);
        assert!(sample.contains("suspend_overhead_ms/frame=0.150"), "{sample}");
        assert!(sample.contains("RageRender#202@+0x3596520=80(80.0%)"), "{sample}");
        assert!(sample.contains("RageWorker1#205@+0x4fd0680=20(20.0%)"), "{sample}");

        // Verify top-15 cap on `ENGINE_SPLIT` and top-30 cap on `ENGINE_SAMPLE`
        let many_split: Vec<EngineSplitEntry> = (0..20)
            .map(|i| EngineSplitEntry {
                name: format!("fn_{i}"),
                rva: 0x1000 + i * 0x20,
                calls: 10,
                total_ns: (20 - i as u64) * 1_000_000,
                top_thread: "Main#1".into(),
                top_caller_rva: Some(0x2000),
            })
            .collect();
        let capped_split = format_engine_split(&many_split, 10.0, 15).unwrap();
        assert_eq!(capped_split.split(" | ").count(), 15);

        let many_sample: Vec<((String, u32), u64)> = (0..40)
            .map(|i| ((format!("Worker#{i}"), 0x1000 + i * 16), u64::from(40 - i)))
            .collect();
        let capped_sample = format_engine_sample(&many_sample, 100, 820, 60, 6_000_000, 30);
        // 4 metadata segments + 30 top function segments = 34 segments
        assert_eq!(capped_sample.split(" | ").count(), 34);
    }

    #[test]
    fn hot_config_end_to_end_r1_to_r7_directives_and_diff_cap() {
        // Verify everything is OFF before activation.
        let tmp = tempfile::tempdir().expect("tempdir");
        let structs_path = tmp.path().join("structs.txt");
        let snaps_dir = tmp.path().join("snapshots");
        std::fs::write(&structs_path, "struct TestNode { +0x00 val: f32, +0x04 tag: u32 }\n").unwrap();

        let img = SyntheticImageGuard::new(Vec::new());
        let base = img.base();

        #[repr(C)]
        struct Node {
            val: f32,
            tag: u32,
        }
        let node = Box::new(Node { val: 3.5, tag: 77 });
        let node_ptr = (&*node as *const Node) as usize as u64;
        // SAFETY: writing valid test pointer and scalars into synthetic `.data`.
        unsafe {
            std::ptr::write((base + 0x4000) as *mut u64, node_ptr);
            std::ptr::write((base + 0x4010) as *mut f32, 1.25f32);
            // SAFETY: single-threaded under `TEST_STATE_LOCK` inside test process.
            std::env::set_var("VICTORY_RAGE_STRUCTS_FILE", &structs_path);
            std::env::set_var("VICTORY_RAGE_SNAPSHOT_DIR", &snaps_dir);
        }

        let cfg1 = "\
            profile.interval_us = 2000\n\
            profile.sample = 0\n\
            peek.0 = 0x4010:f32\n\
            follow.node = 0x4000:+0x0:struct:TestNode\n\
            snapshot = snap_a\n\
            poke.0 = 0x4010:f32:2.75\n";
        let (applied1, ov1) = apply_hot_config_with_overrides(cfg1);
        assert_eq!(applied1, 6);
        assert_eq!(ov1, HotOverrides::default());
        assert_eq!(SAMPLE_INTERVAL_US.load(Ordering::Relaxed), 2000);
        assert!(!SAMPLE_ENABLED.load(Ordering::Relaxed));
        assert!(snaps_dir.join("snap_a.bin").is_file());

        // Apply queued `poke.0` on frame boundary #7, then take `snap_b` and run `diff=snap_a:snap_b`!
        on_frame_boundary(7);
        let cfg2 = "\
            snapshot = snap_b\n\
            diff = snap_a:snap_b\n";
        assert_eq!(apply_hot_config(cfg2), 2);
        let diff = diff_snapshots_in_dir(&snaps_dir, "snap_a", "snap_b", MAX_DIFF_REPORT_LINES).unwrap();
        assert_eq!(diff.total_changed, 1);
        assert_eq!(diff.entries[0].rva, 0x4010);
        assert!((diff.entries[0].old_f32 - 1.25).abs() < 1e-6);
        assert!((diff.entries[0].new_f32 - 2.75).abs() < 1e-6);

        // Verify 200-entry diff cap when 250 words differ.
        let buf_zero = vec![0u8; 250 * 4];
        let buf_ones = vec![1u8; 250 * 4];
        let s0 = decode_snapshot(&encode_snapshot(0x8000, &[(0x4000, &buf_zero)])).unwrap();
        let s1 = decode_snapshot(&encode_snapshot(0x8000, &[(0x4000, &buf_ones)])).unwrap();
        let big_diff = diff_snapshots(&s0, &s1, MAX_DIFF_REPORT_LINES).unwrap();
        assert_eq!(big_diff.total_changed, 250);
        assert_eq!(big_diff.entries.len(), MAX_DIFF_REPORT_LINES);

        // SAFETY: cleaning up test env vars while holding `TEST_STATE_LOCK`.
        unsafe {
            std::env::remove_var("VICTORY_RAGE_STRUCTS_FILE");
            std::env::remove_var("VICTORY_RAGE_SNAPSHOT_DIR");
        }
    }

    #[test]
    fn rt_structures_needed_disables_bvh_skips_for_software_or_hardware_rt() {
        use std::ffi::OsStr;
        assert!(!rt_structures_needed_from(None, None));
        assert!(!rt_structures_needed_from(Some(OsStr::new("0")), Some(OsStr::new("0"))));
        assert!(rt_structures_needed_from(Some(OsStr::new("1")), None));
        assert!(rt_structures_needed_from(None, Some(OsStr::new("1"))));
        assert!(rt_structures_needed_from(Some(OsStr::new("0")), Some(OsStr::new("1"))));
    }

    #[test]
    fn w2_switches_parse_default_off_and_fence_gate_wakes_on_address() {
        use windows_sys::Win32::System::Threading::WakeByAddressAll;

        assert_eq!(parse_w2_subrender_workers(None), None);
        assert_eq!(parse_w2_subrender_workers(Some("")), None);
        assert_eq!(parse_w2_subrender_workers(Some("0")), None);
        assert_eq!(parse_w2_subrender_workers(Some("off")), None);
        assert_eq!(parse_w2_subrender_workers(Some("false")), None);
        assert_eq!(parse_w2_subrender_workers(Some("stock")), None);
        assert_eq!(parse_w2_subrender_workers(Some("bogus")), None);
        // TRAP-03 hard guard: values > 5 MUST clamp to `Some(5)` (never > 5!).
        assert_eq!(parse_w2_subrender_workers(Some("6")), Some(5));
        assert_eq!(parse_w2_subrender_workers(Some("99")), Some(5));
        assert_eq!(parse_w2_subrender_workers(Some("1")), Some(1));
        assert_eq!(parse_w2_subrender_workers(Some("2")), Some(2));
        assert_eq!(parse_w2_subrender_workers(Some("3")), Some(3));
        assert_eq!(parse_w2_subrender_workers(Some("5")), Some(5));

        assert_eq!(parse_cap_fence_spin(None), None);
        assert_eq!(parse_cap_fence_spin(Some("")), None);
        assert_eq!(parse_cap_fence_spin(Some("0")), None);
        assert_eq!(parse_cap_fence_spin(Some("off")), None);
        assert_eq!(parse_cap_fence_spin(Some("stock")), None);
        assert_eq!(parse_cap_fence_spin(Some("on")), Some(64));
        assert_eq!(parse_cap_fence_spin(Some("1")), Some(1));
        assert_eq!(parse_cap_fence_spin(Some("64")), Some(64));
        assert_eq!(parse_cap_fence_spin(Some("1000")), Some(1000));
        assert_eq!(parse_cap_fence_spin(Some("5000")), Some(1000));

        assert_eq!(parse_w2_fence_wait_mode(None), 0);
        assert_eq!(parse_w2_fence_wait_mode(Some("")), 0);
        assert_eq!(parse_w2_fence_wait_mode(Some("0")), 0);
        assert_eq!(parse_w2_fence_wait_mode(Some("1")), 1);
        assert_eq!(parse_w2_fence_wait_mode(Some("2")), 2);
        assert_eq!(parse_w2_fence_wait_mode(Some("spin")), 2);

        // Exact 56-bit wrap-safe predicate (`+0x10a330`: bit 55 of `cur.wrapping_sub(target)` is 0).
        assert!(rage_fence_reached(10, 10));
        assert!(rage_fence_reached(15, 10));
        assert!(!rage_fence_reached(9, 10));
        // Wrap across 56-bit boundary (`0x00FF_FFFF_FFFF_FFFE` -> `0x0000_0000_0000_0003`).
        let near_wrap = (1u64 << 56) - 2;
        let wrapped = 3u64;
        assert!(!rage_fence_reached(near_wrap, wrapped));
        assert!(rage_fence_reached((1u64 << 56) + wrapped, (1u64 << 56) - 2));

        // End-to-end synthetic `ID3D12FenceX` + `on_wait_queue_fence_gate` + subrender patch test.
        #[repr(C)]
        struct FakeFence {
            vtable: usize,
            value: AtomicU64,
        }
        static BAD_GPU_VA: AtomicU64 = AtomicU64::new(0);
        unsafe extern "system" fn fake_get_gpu_va(this: usize) -> u64 {
            let bad = BAD_GPU_VA.load(Ordering::Relaxed);
            if bad != 0 {
                return bad;
            }
            // SAFETY: `this` points to `FakeFence`.
            unsafe { &raw const (*(this as *const FakeFence)).value as u64 }
        }
        let mut vtbl = [0usize; 16];
        vtbl[12] = fake_get_gpu_va as *const () as usize; // `+0x60`
        let fence = std::sync::Arc::new(FakeFence {
            vtable: vtbl.as_ptr() as usize,
            value: AtomicU64::new(40),
        });

        let img = SyntheticImageGuard::new(Vec::new());
        let base = img.base();
        for slot in &VERIFIED_FENCE_PAGES {
            slot.store(0, Ordering::Relaxed);
        }

        // Verify `apply_subrender_workers_init_patch_at` on synthetic `.text` (`0x1500` -> `.bss` `0x6200`).
        let site_rva = 0x1500usize;
        let bss_rva = 0x6200usize;
        let disp = (bss_rva as i64 - (site_rva as i64 + 10)) as i32;
        let mut synth_insn = [0u8; 10];
        synth_insn[0] = 0xC7;
        synth_insn[1] = 0x05;
        synth_insn[2..6].copy_from_slice(&disp.to_le_bytes());
        synth_insn[6..10].copy_from_slice(&5u32.to_le_bytes());
        // SAFETY: writing test bytes into synthetic `.text` page with temporary RWX protection.
        unsafe {
            let mut old = 0u32;
            assert_ne!(VirtualProtect((base + site_rva) as *const c_void, 10, PAGE_EXECUTE_READWRITE, &mut old), 0);
            std::ptr::copy_nonoverlapping(synth_insn.as_ptr(), (base + site_rva) as *mut u8, 10);
            assert_ne!(VirtualProtect((base + site_rva) as *const c_void, 10, old, &mut old), 0);
            // Wrong target global RVA must be rejected without modifying the `5u32` immediate.
            assert!(apply_subrender_workers_init_patch_at(base, site_rva, bss_rva + 4, 3).is_err());
            assert_eq!(std::ptr::read_unaligned((base + site_rva + 6) as *const u32), 5);
            // Matching site + `5u32` immediate patches cleanly to `3u32`, and a second call fails (`!= 5`).
            apply_subrender_workers_init_patch_at(base, site_rva, bss_rva, 3).expect("patch subrender imm 5 -> 3");
            assert_eq!(std::ptr::read_unaligned((base + site_rva + 6) as *const u32), 3);
            assert!(apply_subrender_workers_init_patch_at(base, site_rva, bss_rva, 2).is_err());
        }

        let default_pred = [0u64, (base + sdk::FN_FENCE_DEFAULT_PRED) as u64];
        let custom_pred = [1u64, (base + sdk::FN_FENCE_DEFAULT_PRED) as u64];
        reset_stats();

        let mut regs = Regs {
            rax: 0,
            rcx: std::sync::Arc::as_ptr(&fence) as usize as u64,
            rdx: 40,
            r8: default_pred.as_ptr() as usize as u64,
            r9: 1, // spin_only = 1
            r10: 0,
            r11: 0,
            flags: 0,
            ret: (base + 0x1200) as u64,
        };

        // Mode 0 (default OFF): must fall through (`0`).
        W2_FENCE_WAIT_MODE.store(0, Ordering::Release);
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 0);

        // Mode 1 + already reached (`40 >= 40`): fast-done (`1`).
        W2_FENCE_WAIT_MODE.store(1, Ordering::Release);
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 1);
        assert_eq!(W2_FENCE_FAST_DONE.load(Ordering::Relaxed), 1);

        // Mode 2 + `spin_only == 0`: falls through (`0`).
        W2_FENCE_WAIT_MODE.store(2, Ordering::Release);
        regs.r9 = 0;
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 0);

        // Custom predicate (`ctx != 0`): falls through (`0`).
        W2_FENCE_WAIT_MODE.store(1, Ordering::Release);
        regs.r9 = 1;
        regs.r8 = custom_pred.as_ptr() as usize as u64;
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 0);

        // Non-canonical / unmapped `GetGpuVirtualAddress` VA must be rejected cleanly (`0`)!
        regs.r8 = default_pred.as_ptr() as usize as u64;
        BAD_GPU_VA.store(0x0000_8000_0000_0000, Ordering::Release);
        // SAFETY: valid stack `Regs`; `BAD_GPU_VA` exercises canonical-VA & `VirtualQuery` guard.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 0);
        BAD_GPU_VA.store(0, Ordering::Release);

        // Blocking wait (`cur = 40`, `target = 42`) woken by `WakeByAddressAll` from background thread!
        regs.rdx = 42;
        let fence_bg = fence.clone();
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            fence_bg.value.store(42, Ordering::Release);
            // SAFETY: waking `WaitOnAddress` on `&fence_bg.value`.
            unsafe {
                WakeByAddressAll((&raw const fence_bg.value).cast::<c_void>());
            }
        });
        // SAFETY: valid stack `Regs` and live `FakeFence`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 1);
        waker.join().unwrap();
        assert_eq!(W2_FENCE_WAITED_CALLS.load(Ordering::Relaxed), 1);

        // High 56-bit `target = (1 << 55) + 5` where `rage_fence_reached(u64::MAX, target)` would be `true`:
        // both immediate `cur == u64::MAX` AND async `u64::MAX` arriving mid-`WaitOnAddress` MUST return `0`!
        let high_target = (1u64 << 55) + 5;
        assert!(rage_fence_reached(u64::MAX, high_target), "confirm edge case exists without u64::MAX guard");
        regs.rdx = high_target;
        fence.value.store((1u64 << 55) + 1, Ordering::Release);
        let fence_dev_removed = fence.clone();
        let remover = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            fence_dev_removed.value.store(u64::MAX, Ordering::Release);
            // SAFETY: waking `WaitOnAddress` on `&fence_dev_removed.value`.
            unsafe {
                WakeByAddressAll((&raw const fence_dev_removed.value).cast::<c_void>());
            }
        });
        // SAFETY: valid stack `Regs` and live `FakeFence`.
        assert_eq!(
            unsafe { on_wait_queue_fence_gate(&raw mut regs) },
            0,
            "mid-wait device-removed u64::MAX at target >= 2^55 must fall through to native handler"
        );
        remover.join().unwrap();

        // Immediate `u64::MAX` at `target >= 2^55` also falls through (`0`).
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 0);

        // Live `VICTORY_AB` toggle `1 -> 0` mid-wait must immediately return `0` (native fallback)!
        regs.rdx = 999;
        fence.value.store(100, Ordering::Release);
        W2_FENCE_WAIT_MODE.store(1, Ordering::Release);
        let toggler = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(5));
            W2_FENCE_WAIT_MODE.store(0, Ordering::Release);
        });
        let started_live_off = Instant::now();
        // SAFETY: valid stack `Regs` and live `FakeFence`.
        assert_eq!(
            unsafe { on_wait_queue_fence_gate(&raw mut regs) },
            0,
            "live toggling W2_FENCE_WAIT_MODE -> 0 must fall back cleanly to native loop"
        );
        toggler.join().unwrap();
        assert!(started_live_off.elapsed() < Duration::from_millis(150));

        // `[LIM-05]` + `TRAP-03` pure byte-patch builders on exact real RVA bytes:
        // `+0x43c38dc`: `C7 05 7A 9D 87 05 05 00 00 00` (`0x43c38dc + 10 + 0x05879d7a == 0x9c3d660`).
        let real_subrender_init: [u8; 10] =
            [0xc7, 0x05, 0x7a, 0x9d, 0x87, 0x05, 0x05, 0x00, 0x00, 0x00];
        assert!(
            build_subrender_workers_init_patch(
                sdk::SUBRENDER_WORKER_INIT_SITE,
                sdk::SUBRENDER_WORKER_COUNT_GLOBAL,
                &real_subrender_init,
                0,
            )
            .is_err()
        );
        let built_3 = build_subrender_workers_init_patch(
            sdk::SUBRENDER_WORKER_INIT_SITE,
            sdk::SUBRENDER_WORKER_COUNT_GLOBAL,
            &real_subrender_init,
            3,
        )
        .expect("valid 3 workers patch");
        assert_eq!(&built_3[..6], &real_subrender_init[..6]);
        assert_eq!(&built_3[6..10], &3u32.to_le_bytes());

        // `TRAP-03` defense-in-depth: passing `> 5` directly to builder MUST clamp to `5u32`!
        let built_clamped = build_subrender_workers_init_patch(
            sdk::SUBRENDER_WORKER_INIT_SITE,
            sdk::SUBRENDER_WORKER_COUNT_GLOBAL,
            &real_subrender_init,
            12,
        )
        .expect("TRAP-03 clamp >5 -> 5");
        assert_eq!(&built_clamped[6..10], &5u32.to_le_bytes());

        // `+0x43c3977`: `C7 44 24 20 00 1F 00 00` -> `C7 44 24 20 FF FF FF FF`.
        let built_mask =
            build_subrender_affinity_mask_patch(&sdk::SUBRENDER_AFFINITY_MASK_STOCK)
                .expect("stock 0x1F00 affinity mask");
        assert_eq!(built_mask, [0xc7, 0x44, 0x24, 0x20, 0xff, 0xff, 0xff, 0xff]);
        let mut wrong_mask = sdk::SUBRENDER_AFFINITY_MASK_STOCK;
        wrong_mask[5] = 0x0f;
        assert!(build_subrender_affinity_mask_patch(&wrong_mask).is_err());

        // Transactional `apply_subrender_workers_and_affinity_patches_at` on synthetic `.text`:
        let pair_init_rva = 0x1600usize;
        let pair_mask_rva = 0x1640usize;
        let pair_disp = (bss_rva as i64 - (pair_init_rva as i64 + 10)) as i32;
        let mut pair_init_insn = [0u8; 10];
        pair_init_insn[0] = 0xC7;
        pair_init_insn[1] = 0x05;
        pair_init_insn[2..6].copy_from_slice(&pair_disp.to_le_bytes());
        pair_init_insn[6..10].copy_from_slice(&5u32.to_le_bytes());
        // SAFETY: writing synthetic `.text` test bytes under `SyntheticImageGuard`.
        unsafe {
            let mut old = 0u32;
            assert_ne!(
                VirtualProtect(
                    (base + pair_init_rva) as *const c_void,
                    0x80,
                    PAGE_EXECUTE_READWRITE,
                    &mut old,
                ),
                0
            );
            std::ptr::copy_nonoverlapping(pair_init_insn.as_ptr(), (base + pair_init_rva) as *mut u8, 10);
            // Put mismatched mask first: `init_site` MUST remain `5u32` (all-or-nothing)!
            std::ptr::copy_nonoverlapping(wrong_mask.as_ptr(), (base + pair_mask_rva) as *mut u8, 8);
            assert_ne!(
                VirtualProtect((base + pair_init_rva) as *const c_void, 0x80, old, &mut old),
                0
            );
            assert!(
                apply_subrender_workers_and_affinity_patches_at(
                    base,
                    pair_init_rva,
                    bss_rva,
                    pair_mask_rva,
                    4,
                )
                .is_err()
            );
            assert_eq!(std::ptr::read_unaligned((base + pair_init_rva + 6) as *const u32), 5);

            // Restore exact stock `0x1F00` mask: `target_workers = 9` clamps to `5` (`TRAP-03`) and writes `0xFFFFFFFF`.
            assert_ne!(
                VirtualProtect(
                    (base + pair_mask_rva) as *const c_void,
                    8,
                    PAGE_EXECUTE_READWRITE,
                    &mut old,
                ),
                0
            );
            std::ptr::copy_nonoverlapping(
                sdk::SUBRENDER_AFFINITY_MASK_STOCK.as_ptr(),
                (base + pair_mask_rva) as *mut u8,
                8,
            );
            assert_ne!(
                VirtualProtect((base + pair_mask_rva) as *const c_void, 8, old, &mut old),
                0
            );
            let applied_clamp = apply_subrender_workers_and_affinity_patches_at(
                base,
                pair_init_rva,
                bss_rva,
                pair_mask_rva,
                9,
            )
            .expect("TRAP-03 clamped subrender + affinity patch");
            assert_eq!(applied_clamp, 5);
            assert_eq!(std::ptr::read_unaligned((base + pair_init_rva + 6) as *const u32), 5);
            assert_eq!(
                std::ptr::read_unaligned((base + pair_mask_rva + 4) as *const u32),
                0xFFFF_FFFF
            );

            // Reset mask to stock `0x1F00` (`init_site` is still `5` from clamp!) and apply `4` workers:
            assert_ne!(
                VirtualProtect(
                    (base + pair_mask_rva) as *const c_void,
                    8,
                    PAGE_EXECUTE_READWRITE,
                    &mut old,
                ),
                0
            );
            std::ptr::copy_nonoverlapping(
                sdk::SUBRENDER_AFFINITY_MASK_STOCK.as_ptr(),
                (base + pair_mask_rva) as *mut u8,
                8,
            );
            assert_ne!(
                VirtualProtect((base + pair_mask_rva) as *const c_void, 8, old, &mut old),
                0
            );
            let applied_4 = apply_subrender_workers_and_affinity_patches_at(
                base,
                pair_init_rva,
                bss_rva,
                pair_mask_rva,
                4,
            )
            .expect("4 subrender workers + 0xFFFFFFFF affinity mask");
            assert_eq!(applied_4, 4);
            assert_eq!(std::ptr::read_unaligned((base + pair_init_rva + 6) as *const u32), 4);
            assert_eq!(
                std::ptr::read_unaligned((base + pair_mask_rva + 4) as *const u32),
                0xFFFF_FFFF
            );
        }

        // `[LIM-09]` `VICTORY_CAP_FENCE_SPIN=64` with `VICTORY_W2_FENCE_WAIT=0`:
        // falls through (`0`) on `spin_only == 0`, intercepts & wakes (`1`) on `spin_only == 1`.
        W2_FENCE_WAIT_MODE.store(0, Ordering::Release);
        W2_CAP_FENCE_SPIN_ON_VAL.store(64, Ordering::Relaxed);
        assert!(apply_rage_ab_switch_transition("VICTORY_CAP_FENCE_SPIN", true));
        assert_eq!(W2_CAP_FENCE_SPIN.load(Ordering::Relaxed), 64);

        fence.value.store(50, Ordering::Release);
        regs.rdx = 52;
        regs.r9 = 0; // spin_only == 0 -> native `Sleep(1)` fallthrough when W2_FENCE_WAIT_MODE == 0
        // SAFETY: valid stack `Regs` and live `FakeFence`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 0);

        regs.r9 = 1; // spin_only == 1 -> capped to 64 polls then `WaitOnAddress`
        let fence_cap = fence.clone();
        let cap_waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(5));
            fence_cap.value.store(52, Ordering::Release);
            // SAFETY: waking `WaitOnAddress` on `&fence_cap.value`.
            unsafe {
                WakeByAddressAll((&raw const fence_cap.value).cast::<c_void>());
            }
        });
        // SAFETY: valid stack `Regs` and live `FakeFence`.
        assert_eq!(unsafe { on_wait_queue_fence_gate(&raw mut regs) }, 1);
        cap_waker.join().unwrap();

        assert!(apply_rage_ab_switch_transition("VICTORY_CAP_FENCE_SPIN", false));
        assert_eq!(W2_CAP_FENCE_SPIN.load(Ordering::Relaxed), 0);
        W2_FENCE_WAIT_MODE.store(0, Ordering::Release);
    }

    #[test]
    fn victory_ab_parser_clock_and_w5_switches_verify_prologues_and_live_toggle() {
        // 1. `parse_rage_ab_spec` & `rage_ab_phase_bits` match `victory_gpu::ab` semantics.
        let spec = parse_rage_ab_spec("15, VICTORY_W2_FENCE_WAIT, VICTORY_W5_WORKER_WAIT , VICTORY_W5_AUDIO_NTCLEAR")
            .expect("valid AB spec");
        assert_eq!(spec.seconds, 15.0);
        assert_eq!(
            spec.switches,
            vec![
                "VICTORY_W2_FENCE_WAIT".to_string(),
                "VICTORY_W5_WORKER_WAIT".to_string(),
                "VICTORY_W5_AUDIO_NTCLEAR".to_string(),
            ]
        );
        assert!(parse_rage_ab_spec("").is_none());
        assert!(parse_rage_ab_spec("15").is_none());
        assert!(parse_rage_ab_spec("1.0,VICTORY_W2_FENCE_WAIT").is_none());
        assert!(parse_rage_ab_spec("0,VICTORY_W2_FENCE_WAIT").is_none());
        assert!(parse_rage_ab_spec("abc,VICTORY_W2_FENCE_WAIT").is_none());
        assert!(parse_rage_ab_spec("15,S1,S2,S3,S4,S5,S6,S7,S8,S9").is_none());
        assert_eq!(rage_ab_phase_bits(0, 2), 0b00);
        assert_eq!(rage_ab_phase_bits(1, 2), 0b01);
        assert_eq!(rage_ab_phase_bits(2, 2), 0b10);
        assert_eq!(rage_ab_phase_bits(3, 2), 0b11);
        assert_eq!(rage_ab_phase_bits(4, 2), 0b00);

        // 2. Default-OFF switch parsers (`=0` by default).
        assert_eq!(parse_w5_worker_wait_mode(None), 0);
        assert_eq!(parse_w5_worker_wait_mode(Some("")), 0);
        assert_eq!(parse_w5_worker_wait_mode(Some("0")), 0);
        assert_eq!(parse_w5_worker_wait_mode(Some("off")), 0);
        assert_eq!(parse_w5_worker_wait_mode(Some("1")), 1);
        assert_eq!(parse_w5_worker_wait_mode(Some("2")), 2);
        assert_eq!(parse_w5_worker_wait_mode(Some("sleep")), 2);

        assert_eq!(parse_w5_audio_ntclear_mode(None), 0);
        assert_eq!(parse_w5_audio_ntclear_mode(Some("")), 0);
        assert_eq!(parse_w5_audio_ntclear_mode(Some("0")), 0);
        assert_eq!(parse_w5_audio_ntclear_mode(Some("1")), 1);
        assert_eq!(parse_w5_audio_ntclear_mode(Some("on")), 1);

        // 3. Prologue decoders accept all W5 SDK prologues with zero RIP-rel offsets.
        for (name, pro) in [
            ("PROLOGUE_DSTORAGE_POLL_COMPLETE", sdk::PROLOGUE_DSTORAGE_POLL_COMPLETE),
            ("PROLOGUE_PGSTREAMER_SPIN_WAIT", sdk::PROLOGUE_PGSTREAMER_SPIN_WAIT),
            ("PROLOGUE_AUD_CLEAR_SUBMIX_BUF", sdk::PROLOGUE_AUD_CLEAR_SUBMIX_BUF),
        ] {
            let (len, rels) = measure_prologue(pro, 5)
                .unwrap_or_else(|e| panic!("measure_prologue failed for {name}: {e}"));
            assert!(len >= 5 && len <= pro.len());
            assert!(rels.is_empty(), "{name} must have zero RIP-rel offsets, got {rels:?}");
            assert!(find_rip_rel32_offsets(pro).unwrap().is_empty());
        }

        // 4. `.pdata` + `.text` verification before detour installation + live `VICTORY_AB` toggling
        //    + `on_aud_clear_submix_gate` + `on_dstorage_poll_before/after` execution.
        let pdata = vec![
            RuntimeFunctionEntry {
                begin_rva: 0x1200,
                end_rva: 0x1240,
                unwind_rva: 0x3100,
            },
            RuntimeFunctionEntry {
                begin_rva: 0x1300,
                end_rva: 0x1306,
                unwind_rva: 0x3110,
            },
        ];
        let img = SyntheticImageGuard::new(pdata);
        let base = img.base();
        for slot in &VERIFIED_AUD_PAGES {
            slot.store(0, Ordering::Relaxed);
        }

        // Exact `.pdata` start in `.text` (`0x1200..0x1240`) succeeds; mid-function, too-short, and `.data` fail!
        assert!(verify_pdata_and_text_for_detour(0x1200, 10).is_ok());
        assert!(verify_pdata_and_text_for_detour(0x1204, 8).is_err(), "mid-function RVA must fail");
        assert!(verify_pdata_and_text_for_detour(0x1300, 10).is_err(), "span < prologue_len must fail");
        assert!(verify_pdata_and_text_for_detour(0x4000, 8).is_err(), ".data RVA must fail");

        // Verify `RageAbClock` + `step_rage_ab_with_spec` lockstep transitions across phases 0..=4.
        let ab2 = parse_rage_ab_spec("10,VICTORY_W2_FENCE_WAIT,VICTORY_W5_WORKER_WAIT").unwrap();
        let mut clock = RageAbClock::new();
        let t0 = Instant::now();
        W2_FENCE_WAIT_ON_MODE.store(2, Ordering::Relaxed);
        W5_WORKER_WAIT_ON_MODE.store(1, Ordering::Relaxed);
        W2_FENCE_WAIT_MODE.store(0, Ordering::Release);
        W5_WORKER_WAIT_MODE.store(0, Ordering::Release);
        RAGE_AB_BITS.store(0, Ordering::Relaxed);

        // First Present initializes Phase 0 (`bits = 0`, all OFF).
        assert_eq!(step_rage_ab_with_spec(&mut clock, &ab2, t0, 1), None);
        assert_eq!((W2_FENCE_WAIT_MODE.load(Ordering::Relaxed), W5_WORKER_WAIT_MODE.load(Ordering::Relaxed)), (0, 0));

        // +10.5s -> Phase 1 (`bits = 0b01`: W2 ON=2, W5 OFF=0).
        assert_eq!(step_rage_ab_with_spec(&mut clock, &ab2, t0 + Duration::from_millis(10_500), 2), Some(0b01));
        assert_eq!((W2_FENCE_WAIT_MODE.load(Ordering::Relaxed), W5_WORKER_WAIT_MODE.load(Ordering::Relaxed)), (2, 0));

        // +20.5s -> Phase 2 (`bits = 0b10`: W2 OFF=0, W5 ON=1).
        assert_eq!(step_rage_ab_with_spec(&mut clock, &ab2, t0 + Duration::from_millis(20_500), 3), Some(0b10));
        assert_eq!((W2_FENCE_WAIT_MODE.load(Ordering::Relaxed), W5_WORKER_WAIT_MODE.load(Ordering::Relaxed)), (0, 1));

        // +30.5s -> Phase 3 (`bits = 0b11`: W2 ON=2, W5 ON=1).
        assert_eq!(step_rage_ab_with_spec(&mut clock, &ab2, t0 + Duration::from_millis(30_500), 4), Some(0b11));
        assert_eq!((W2_FENCE_WAIT_MODE.load(Ordering::Relaxed), W5_WORKER_WAIT_MODE.load(Ordering::Relaxed)), (2, 1));

        // +40.5s -> Phase 4 (`bits = 0b00`: wraps both back to OFF=0!).
        assert_eq!(step_rage_ab_with_spec(&mut clock, &ab2, t0 + Duration::from_millis(40_500), 5), Some(0b00));
        assert_eq!((W2_FENCE_WAIT_MODE.load(Ordering::Relaxed), W5_WORKER_WAIT_MODE.load(Ordering::Relaxed)), (0, 0));

        // Verify `apply_hot_config` live directives for `w5_worker_wait` and `w5_audio_ntclear`.
        assert_eq!(apply_hot_config("w5_worker_wait = 1\nw5_audio_ntclear = 1\n"), 2);
        assert_eq!(W5_WORKER_WAIT_MODE.load(Ordering::Relaxed), 1);
        assert_eq!(W5_AUDIO_NTCLEAR_MODE.load(Ordering::Relaxed), 1);

        // Verify `on_aud_clear_submix_gate`:
        // Synthetic `.data` `0x4000..0x5000` is RW & page-aligned; `.rdata` `0x3000..0x4000` is RO.
        reset_stats();
        let pool_rw = base + 0x4000;
        // SAFETY: filling synthetic `.data` buffers `[0..3072)` with `0xAA` sentinel bytes.
        unsafe { std::ptr::write_bytes(pool_rw as *mut u8, 0xAA, 3072) };

        let mut aud_regs = Regs {
            rax: 0x1111,
            rcx: pool_rw as u64,
            rdx: 1, // buffer index 1 -> `pool_rw + 1024..pool_rw + 2048`
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            flags: 0,
            ret: (base + 0x1210) as u64,
        };

        // Mode 0 (OFF): falls through (`0`) without touching buffer bytes.
        W5_AUDIO_NTCLEAR_MODE.store(0, Ordering::Release);
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_aud_clear_submix_gate(&raw mut aud_regs) }, 0);
        // SAFETY: reading synthetic `.data`.
        assert_eq!(unsafe { *((pool_rw + 1024) as *const u8) }, 0xAA);

        // Mode 1 + read-only `.rdata` (`base + 0x3000`): rejected (`0`)!
        W5_AUDIO_NTCLEAR_MODE.store(1, Ordering::Release);
        aud_regs.rcx = (base + 0x3000) as u64;
        aud_regs.rdx = 0;
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_aud_clear_submix_gate(&raw mut aud_regs) }, 0);

        // Mode 1 + `edx > 0xFFFE` (`0xFFFF` sentinel): handled no-op (`1`).
        aud_regs.rcx = pool_rw as u64;
        aud_regs.rdx = 0xFFFF;
        // SAFETY: valid stack `Regs`.
        assert_eq!(unsafe { on_aud_clear_submix_gate(&raw mut aud_regs) }, 1);
        // SAFETY: reading synthetic `.data`.
        assert_eq!(unsafe { *(pool_rw as *const u8) }, 0xAA);

        // Mode 1 + valid `edx = 1`: zeroes `[1024..2048)` and leaves `[0..1024)` & `[2048..3072)` `0xAA`!
        aud_regs.rdx = 1;
        // SAFETY: valid stack `Regs` and writable `pool_rw`.
        assert_eq!(unsafe { on_aud_clear_submix_gate(&raw mut aud_regs) }, 1);
        assert_eq!(aud_regs.rax, (pool_rw + 1024) as u64);
        // SAFETY: reading synthetic `.data` slices.
        let slice = unsafe { std::slice::from_raw_parts(pool_rw as *const u8, 3072) };
        assert!(slice[..1024].iter().all(|&b| b == 0xAA));
        assert!(slice[1024..2048].iter().all(|&b| b == 0x00));
        assert!(slice[2048..3072].iter().all(|&b| b == 0xAA));

        // Verify `on_dstorage_poll_before` / `on_dstorage_poll_after` fast-window & backoff counters.
        W5_DSTORAGE_POLL_RET_STUB.store(base + 0x1220, Ordering::Release);
        W5_WORKER_WAIT_MODE.store(1, Ordering::Release);
        DSTORAGE_CONSEC_MISSES.with(|c| c.set(0));
        DSTORAGE_POLL_STACK.with(|s| s.borrow_mut().clear());
        let mut poll_regs = aud_regs;
        let orig_caller = (base + 0x1230) as u64;
        let mut ret_slot = 0u64;
        let mut rax_val = 0u64; // `al == 0` (pending)
        for step in 1..=35u32 {
            poll_regs.ret = orig_caller;
            // SAFETY: valid stack `Regs` and slots.
            unsafe {
                on_dstorage_poll_before(&raw mut poll_regs);
                assert_eq!(poll_regs.ret, (base + 0x1220) as u64);
                on_dstorage_poll_after(&raw mut rax_val, &raw mut ret_slot);
            }
            assert_eq!(ret_slot, orig_caller);
            if step <= 32 {
                assert_eq!(W5_WORKER_BACKOFF_STEPS.load(Ordering::Relaxed), 0);
            } else {
                assert_eq!(W5_WORKER_BACKOFF_STEPS.load(Ordering::Relaxed), u64::from(step - 32));
            }
        }
        // Completion (`al == 1`) resets `DSTORAGE_CONSEC_MISSES` to `0`!
        rax_val = 1;
        poll_regs.ret = orig_caller;
        // SAFETY: valid stack `Regs` and slots.
        unsafe {
            on_dstorage_poll_before(&raw mut poll_regs);
            on_dstorage_poll_after(&raw mut rax_val, &raw mut ret_slot);
        }
        assert_eq!(DSTORAGE_CONSEC_MISSES.with(Cell::get), 0);

        W2_FENCE_WAIT_ON_MODE.store(1, Ordering::Relaxed);
        W5_WORKER_WAIT_MODE.store(0, Ordering::Release);
        W5_AUDIO_NTCLEAR_MODE.store(0, Ordering::Release);
        W5_DSTORAGE_POLL_RET_STUB.store(0, Ordering::Release);
    }

    #[test]
    fn w6_writer_hook_parsing_and_callbacks_track_dirty_chunks_only_when_recording() {
        let _lock = TEST_STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!parse_w6_engine_dirty_flag(None));
        assert!(!parse_w6_engine_dirty_flag(Some("0")));
        assert!(parse_w6_engine_dirty_flag(Some("1")));
        assert!(parse_w6_engine_dirty_flag(Some("true")));
        assert!(parse_w6_engine_dirty_flag(Some("ON")));

        let tracker = &dirty_hints::GLOBAL_TRACKER;
        let base_reseed = tracker.reseed_epoch();

        // Prepare aligned test buffers cleanly inside committed heap memory.
        let mut ring_buf = vec![0u8; 4096];
        let mut vbib_buf = vec![0u8; 4096];
        let mut submit_ctx = [0u8; 0x70];
        let mut submit_args = [0u8; 1024];
        submit_ctx[0x14..0x18].copy_from_slice(&16u32.to_le_bytes()); // 16 dwords = 64 B
        submit_ctx[0x50..0x58].copy_from_slice(&1u64.to_le_bytes());
        submit_ctx[0x68..0x70].copy_from_slice(&(submit_args.as_mut_ptr() as usize as u64).to_le_bytes());

        // When recording is OFF (`0`), entry hooks return early with zero stub mutation.
        tracker.set_phase_state(false, false);
        W6_RING_ALLOC_RET_STUB.store(0x7777_0000, Ordering::Release);
        W6_DYN_VBIB_RET_STUB.store(0x7777_1000, Ordering::Release);
        W6_FLUSH_SUBMIT_A_RET_STUB.store(0x7777_2000, Ordering::Release);

        let orig_caller = 0x1111_2222u64;
        // SAFETY: `Regs` is a plain `#[repr(C)]` integer register frame.
        let mut regs: Regs = unsafe { std::mem::zeroed() };
        regs.ret = orig_caller;
        regs.rcx = 256;
        // SAFETY: isolated test `Regs` frame.
        unsafe { on_w6_ring_alloc_before(&raw mut regs) };
        assert_eq!(regs.ret, orig_caller, "OFF phase must not rewrite return address");

        // Turning recording ON bumps `reseed_epoch` and tracks allocations & flushes.
        tracker.set_phase_state(true, false);
        assert!(tracker.reseed_epoch() > base_reseed);
        let baseline_seq = tracker.begin_submit();
        let epoch_now = tracker.reseed_epoch();

        // 1. RingAlloc_Core: `ecx = 256`, return `rax = ring_buf`.
        let mut rax_val = ring_buf.as_mut_ptr() as usize as u64;
        let mut ret_slot = 0u64;
        regs.ret = orig_caller;
        regs.rcx = 256;
        // SAFETY: isolated test `Regs` frame & slots.
        unsafe {
            on_w6_ring_alloc_before(&raw mut regs);
            assert_eq!(regs.ret, 0x7777_0000);
            on_w6_ring_alloc_after(&raw mut rax_val, &raw mut ret_slot);
        }
        assert_eq!(ret_slot, orig_caller);
        assert!(!tracker.is_range_clean(rax_val as usize, 256, baseline_seq, epoch_now));

        // 2. DynVbIbStream_Reserve: `edx = 4`, `r8d = 48` -> 192 B at `vbib_buf`.
        let mut vb_rax = vbib_buf.as_mut_ptr() as usize as u64;
        regs.ret = orig_caller;
        regs.rdx = 4;
        regs.r8 = 48;
        // SAFETY: isolated test `Regs` frame & slots.
        unsafe {
            on_w6_dyn_vbib_before(&raw mut regs);
            assert_eq!(regs.ret, 0x7777_1000);
            on_w6_dyn_vbib_after(&raw mut vb_rax, &raw mut ret_slot);
        }
        assert_eq!(ret_slot, orig_caller);
        assert!(!tracker.is_range_clean(vb_rax as usize, 192, baseline_seq, epoch_now));

        // 3. FlushSubmitArgs_A: `rdx = &submit_ctx` -> marks `submit_args[..64]`.
        regs.ret = orig_caller;
        regs.rdx = submit_ctx.as_ptr() as usize as u64;
        // SAFETY: isolated test `Regs` frame & slots.
        unsafe {
            on_w6_flush_submit_args_a_before(&raw mut regs);
            assert_eq!(regs.ret, 0x7777_2000);
            on_w6_flush_submit_args_a_after(&raw mut rax_val, &raw mut ret_slot);
        }
        assert_eq!(ret_slot, orig_caller);
        assert!(!tracker.is_range_clean(submit_args.as_ptr() as usize, 64, baseline_seq, epoch_now));

        // 4. Leaf-gap CacheFlushRange (`0x4e4b670`) + WRITE_SITE_1 (`r9+0x9e` bit 0):
        let mut flush_buf = [0u8; 256];
        regs.ret = orig_caller;
        regs.rcx = flush_buf.as_mut_ptr() as usize as u64;
        regs.rdx = 128;
        // SAFETY: isolated test `Regs` frame.
        unsafe { on_w6_cache_flush_range_before(&raw mut regs) };
        assert!(!tracker.is_range_clean(flush_buf.as_ptr() as usize, 128, baseline_seq, epoch_now));

        let mut ws1_obj = [0u8; 0x100];
        let ws1_seq = tracker.begin_submit();
        regs.ret = orig_caller;
        regs.r9 = ws1_obj.as_mut_ptr() as usize as u64;
        // First time bit 0 is clear -> marks `[obj+0x9e, 1)` dirty.
        // SAFETY: isolated test `Regs` frame & buffer.
        unsafe { on_w6_write_site_1_before(&raw mut regs) };
        assert!(!tracker.is_range_clean(ws1_obj.as_ptr() as usize + 0x9e, 1, ws1_seq, epoch_now));

        W6_RING_ALLOC_RET_STUB.store(0, Ordering::Release);
        W6_DYN_VBIB_RET_STUB.store(0, Ordering::Release);
        W6_FLUSH_SUBMIT_A_RET_STUB.store(0, Ordering::Release);
        tracker.set_phase_state(false, false);
        drop(_lock);

        // Leaf-gap verifier accepts clean gap and rejects overlapping `.pdata` ranges.
        {
            let _img = SyntheticImageGuard::new(vec![
                RuntimeFunctionEntry { begin_rva: 0x1000, end_rva: 0x1100, unwind_rva: 0 },
                RuntimeFunctionEntry { begin_rva: 0x1200, end_rva: 0x1400, unwind_rva: 0 },
            ]);
            assert!(verify_pdata_leaf_gap_and_text(0x1100, 0x1140, 9).is_ok());
            assert!(verify_pdata_leaf_gap_and_text(0x10f0, 0x1140, 9).is_err());
            assert!(verify_pdata_leaf_gap_and_text(0x1100, 0x1210, 9).is_err());
        }
    }

    #[test]
    fn w4_skip_bvh_cpu_mode_respects_subflag_and_hw_rt_interlocks() {
        use std::ffi::OsStr;
        assert_eq!(w4_skip_bvh_cpu_mode_from(None, None, None, None), 0);
        assert_eq!(w4_skip_bvh_cpu_mode_from(Some("0"), None, None, None), 0);
        assert_eq!(w4_skip_bvh_cpu_mode_from(Some("1"), None, None, None), 1);
        assert_eq!(w4_skip_bvh_cpu_mode_from(Some("2"), None, None, None), 2);
        assert_eq!(w4_skip_bvh_cpu_mode_from(Some("3"), None, None, None), 3);
        assert_eq!(w4_skip_bvh_cpu_mode_from(Some("engine_rt_off"), None, None, None), 3);
        // `VICTORY_SKIP_BVH_CPU=0` cleanly separates GPU-only skip from CPU `rage_hook` skip:
        assert_eq!(
            w4_skip_bvh_cpu_mode_from(Some("1"), Some(OsStr::new("0")), None, None),
            0
        );
        // Hard interlocks: `VICTORY_HW_RT=1` or `VICTORY_BVH_BUILDER=1` ALWAYS force CPU skip off:
        assert_eq!(
            w4_skip_bvh_cpu_mode_from(Some("3"), None, None, Some(OsStr::new("1"))),
            0
        );
        assert_eq!(
            w4_skip_bvh_cpu_mode_from(Some("1"), None, Some(OsStr::new("1")), None),
            0
        );
    }

    #[test]
    fn b4_shadow_helpers_and_stream_prefetch_tex_dist_bias() {
        // Half-flag-aware shadow resolution override prevents doubling secondary atlas.
        assert_eq!(shadow_override_for_call(1536, false), 1536);
        assert_eq!(shadow_override_for_call(1536, true), 768);
        assert_eq!(shadow_override_for_call(2048, true), 1024);
        assert_eq!(shadow_override_for_call(256, true), 256);

        // Inverse shadow scale matches 1024 / primary_res.
        assert!((compute_b4_expected_inv_scale(1536) - (1024.0 / 1536.0)).abs() < 1e-5);
        assert!((compute_b4_expected_inv_scale(2048) - 0.5).abs() < 1e-5);

        // Stream prefetch g_TexStreamDist bias: stock below 8 m/s or Yellow/Red, boosted on Green >= 8 m/s.
        assert_eq!(compute_tex_stream_dist_bias(0.0, 2, 25.0), 25.0);
        assert_eq!(compute_tex_stream_dist_bias(7.9, 2, 25.0), 25.0);
        assert_eq!(compute_tex_stream_dist_bias(38.0, 1, 25.0), 25.0);
        assert_eq!(compute_tex_stream_dist_bias(38.0, 0, 25.0), 25.0);
        let mid = compute_tex_stream_dist_bias(23.0, 2, 25.0);
        assert!((mid - 40.0).abs() < 0.1, "mid={mid}");
        assert_eq!(compute_tex_stream_dist_bias(38.0, 2, 25.0), 55.0);
        assert_eq!(compute_tex_stream_dist_bias(80.0, 2, 25.0), 55.0);
    }

    #[test]
    fn vehicle_pool_env_flag_defaults_on_and_respects_disable_values() {
        assert!(parse_vehicle_pool_log_env(None));
        assert!(parse_vehicle_pool_log_env(Some("")));
        assert!(parse_vehicle_pool_log_env(Some("1")));
        assert!(parse_vehicle_pool_log_env(Some("on")));
        assert!(parse_vehicle_pool_log_env(Some("true")));
        assert!(!parse_vehicle_pool_log_env(Some("0")));
        assert!(!parse_vehicle_pool_log_env(Some(" 0 ")));
        assert!(!parse_vehicle_pool_log_env(Some("off")));
        assert!(!parse_vehicle_pool_log_env(Some("OFF")));
        assert!(!parse_vehicle_pool_log_env(Some("false")));
        assert!(!parse_vehicle_pool_log_env(Some("no")));
    }

    #[test]
    fn vehicle_pool_flags_classification_and_transition_diffing() {
        // 1. `fwBasePool::m_aFlags[i]` occupancy (`0x14540440A`) & 10-bit generation (`0x144EB382B`).
        let occ_mask = 0x0001_ffffu32;
        assert!(!is_fw_pool_slot_occupied(0x0002_0001, occ_mask)); // free link to slot 1
        assert!(!is_fw_pool_slot_occupied(0x0003_fffe, occ_mask)); // end-of-freelist sentinel
        assert!(!is_fw_pool_slot_occupied(0x0001_ffff, 0)); // zero mask rejected
        let occupied_gen1 = (1u32 << 17) | occ_mask;
        let occupied_gen2 = (2u32 << 17) | occ_mask;
        assert!(is_fw_pool_slot_occupied(occupied_gen1, occ_mask));
        assert_eq!(fw_pool_slot_generation(occupied_gen1), 1u32 << 17);
        assert_eq!(fw_pool_slot_generation(occupied_gen2), 2u32 << 17);
        // Bits above bit 26 do not perturb the 10-bit generation tag (`0x07FE_0000`).
        assert_eq!(
            fw_pool_slot_generation(0xf800_0000 | occupied_gen2),
            2u32 << 17
        );

        // 2. `CVehicleAiLodComponent + 0x28` LOD classification (`0x14540448B..0x145404504`).
        assert_eq!(classify_vehicle_ai_lod_flags(0x00), VehicleLodState::Real);
        assert_eq!(classify_vehicle_ai_lod_flags(0x01), VehicleLodState::Real);
        assert_eq!(classify_vehicle_ai_lod_flags(0x02), VehicleLodState::Dummy);
        assert_eq!(classify_vehicle_ai_lod_flags(0x04), VehicleLodState::SuperDummy);
        // Bit 1 (`0x02`) takes precedence over bit 2 (`0x04`) per `test al, 2; jne -> 2`.
        assert_eq!(classify_vehicle_ai_lod_flags(0x06), VehicleLodState::Dummy);

        // 3. Per-slot 1s transition diffing: spawn, delete, ABA realloc, and all LOD transitions.
        let slot = |gen_n: u32, state: VehicleLodState| {
            Some(VehicleSlotEntry {
                generation: gen_n << 17,
                state,
                lod_flags: None,
                pop_flags: 0,
                is_traffic: false,
                pos: None,
            })
        };
        let prev = vec![
            slot(1, VehicleLodState::Real),       // 0: Real -> Dummy (`r->d`)
            slot(1, VehicleLodState::Real),       // 1: Real -> SuperDummy (`r->sd`)
            slot(1, VehicleLodState::Dummy),      // 2: Dummy -> Real (`d->r`)
            slot(1, VehicleLodState::SuperDummy), // 3: SuperDummy -> Real (`sd->r`)
            slot(1, VehicleLodState::Dummy),      // 4: Dummy -> SuperDummy (`d->sd`)
            slot(1, VehicleLodState::SuperDummy), // 5: SuperDummy -> Dummy (`sd->d`)
            slot(1, VehicleLodState::Real),       // 6: deleted (`-del`)
            None,                                 // 7: spawned (`+spawn`)
            slot(3, VehicleLodState::Real),       // 8: ABA realloc (`-del` + `+spawn`, NOT `r->sd`!)
            slot(1, VehicleLodState::SuperDummy), // 9: unchanged
        ];
        let cur = vec![
            slot(1, VehicleLodState::Dummy),
            slot(1, VehicleLodState::SuperDummy),
            slot(1, VehicleLodState::Real),
            slot(1, VehicleLodState::Real),
            slot(1, VehicleLodState::SuperDummy),
            slot(1, VehicleLodState::Dummy),
            None,
            slot(1, VehicleLodState::Real),
            slot(4, VehicleLodState::SuperDummy),
            slot(1, VehicleLodState::SuperDummy),
        ];
        let tr = diff_vehicle_pool_slots(&prev, &cur);
        assert!(tr.any());
        assert_eq!(tr.spawned, 2); // slot 7 + ABA realloc at slot 8
        assert_eq!(tr.deleted, 2); // slot 6 + ABA realloc at slot 8
        assert_eq!(tr.r_to_d, 1);
        assert_eq!(tr.r_to_sd, 1);
        assert_eq!(tr.d_to_r, 1);
        assert_eq!(tr.sd_to_r, 1);
        assert_eq!(tr.d_to_sd, 1);
        assert_eq!(tr.sd_to_d, 1);

        let line = format_vehicle_pool_log_line(
            VehiclePoolCounts {
                cap: 700,
                total: 64,
                real: 10,
                dummy: 5,
                superdummy: 48,
                other: 1,
                traffic: 6,
            },
            tr,
        );
        assert_eq!(
            line,
            "rage_hook: VEHICLE pool total=64 real=10 dummy=5 superdummy=48 other=1 | 1s: +spawn=2 -del=2 r->d=1 r->sd=1 d->r=1 sd->r=1 (cap=700 traffic=6 d->sd=1 sd->d=1)"
        );
    }

    #[test]
    fn vehicle_pool_synthetic_memory_walk_validates_bounds_and_tracks_live_transitions() {
        const CAP: usize = 8;
        const VEH_STRIDE: usize = 0x100;
        const COMP_STRIDE: usize = 0x20;
        const AI_LOD_STRIDE: usize = 0x40;
        const OCC_MASK: u32 = 0x0001_ffff;

        let mut fake_image = vec![0u8; 0x200];
        let mut pool_hdr = [0u8; sdk::FW_POOL_HEADER_SIZE];
        let mut flags = [0x0002_0001u32; CAP]; // all free initially
        let mut storage = vec![0u8; CAP * VEH_STRIDE];
        let mut comp_map = vec![u16::MAX; CAP * COMP_STRIDE];
        let mut comp_pools = vec![0u8; (sdk::VEH_COMP_ID_TRAFFIC + 1) * 16];
        let mut ai_lod_pool = vec![0u8; CAP * AI_LOD_STRIDE];
        let traffic_dummy_pool = [0u8; 64];

        let rvas = VehiclePoolLayoutRvas {
            pool_rva: 0x00,
            fallback_pool_rva: 0x08,
            stride_rva: 0x10,
            map_rva: 0x18,
            pools_rva: 0x20,
            xform_entry_rva: None,
            xform_id_mode_rva: None,
            xform_std_getpos_rva: None,
        };

        let mut slots_a = Vec::new();
        let mut slots_b = Vec::new();

        // 1. Null pool pointer (before world load) cleanly returns structured `pool_ptr_null`.
        let null_err = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots_a,
            None,
        )
        .expect_err("null pool pointer must fail with diagnostic detail");
        assert_eq!(null_err.step, "pool_ptr_null");
        assert_eq!(null_err.pool_ptr, 0);

        // Wire ECS descriptor table: comp 6 = `CVehicleAiLodComponent`, comp 0x11 = traffic pool.
        let ai_off = sdk::VEH_COMP_ID_AI_LOD * 16;
        comp_pools[ai_off..ai_off + 8]
            .copy_from_slice(&(ai_lod_pool.as_ptr() as usize as u64).to_le_bytes());
        comp_pools[ai_off + 8..ai_off + 16].copy_from_slice(&(AI_LOD_STRIDE as u64).to_le_bytes());
        let tr_off = sdk::VEH_COMP_ID_TRAFFIC * 16;
        comp_pools[tr_off..tr_off + 8]
            .copy_from_slice(&(traffic_dummy_pool.as_ptr() as usize as u64).to_le_bytes());

        // Wire `fwBasePool` header.
        pool_hdr[sdk::FW_POOL_STORAGE_OFF..sdk::FW_POOL_STORAGE_OFF + 8]
            .copy_from_slice(&(storage.as_ptr() as usize as u64).to_le_bytes());
        pool_hdr[sdk::FW_POOL_ELEM_SIZE_OFF..sdk::FW_POOL_ELEM_SIZE_OFF + 4]
            .copy_from_slice(&(VEH_STRIDE as u32).to_le_bytes());
        pool_hdr[sdk::FW_POOL_CAPACITY_OFF..sdk::FW_POOL_CAPACITY_OFF + 4]
            .copy_from_slice(&(CAP as u32).to_le_bytes());
        pool_hdr[sdk::FW_POOL_USED_COUNT_OFF..sdk::FW_POOL_USED_COUNT_OFF + 4]
            .copy_from_slice(&5u32.to_le_bytes());
        pool_hdr[sdk::FW_POOL_FLAGS_OFF..sdk::FW_POOL_FLAGS_OFF + 8]
            .copy_from_slice(&(flags.as_ptr() as usize as u64).to_le_bytes());
        pool_hdr[sdk::FW_POOL_OCC_MASK_OFF..sdk::FW_POOL_OCC_MASK_OFF + 4]
            .copy_from_slice(&OCC_MASK.to_le_bytes());

        // Wire globals via fallback (`pool_rva` = 0, `fallback_pool_rva` = `&pool_hdr`).
        fake_image[rvas.fallback_pool_rva..rvas.fallback_pool_rva + 8]
            .copy_from_slice(&(pool_hdr.as_ptr() as usize as u64).to_le_bytes());
        fake_image[rvas.stride_rva..rvas.stride_rva + 4]
            .copy_from_slice(&(COMP_STRIDE as u32).to_le_bytes());
        fake_image[rvas.map_rva..rvas.map_rva + 8]
            .copy_from_slice(&(comp_map.as_ptr() as usize as u64).to_le_bytes());
        fake_image[rvas.pools_rva..rvas.pools_rva + 8]
            .copy_from_slice(&(comp_pools.as_ptr() as usize as u64).to_le_bytes());

        // Populate 5 occupied slots at t=0:
        // slot 0: Real + traffic
        // slot 1: Real (non-traffic)
        // slot 2: Dummy
        // slot 3: SuperDummy
        // slot 4: Other (no AiLodComp: slot == 0xFFFF)
        for slot_idx in 0..5usize {
            flags[slot_idx] = (1u32 << 17) | OCC_MASK;
            let handle = sdk::VEHICLE_HANDLE_TYPE_VEH | (slot_idx as u32);
            let h_off = slot_idx * VEH_STRIDE + sdk::VEHICLE_HANDLE_OFF;
            storage[h_off..h_off + 4].copy_from_slice(&handle.to_le_bytes());
        }
        // Assign AI LOD components for slots 0..4.
        for (slot_idx, lod_bits) in [(0usize, 0x00u32), (1, 0x00), (2, 0x02), (3, 0x04)] {
            comp_map[slot_idx * COMP_STRIDE + sdk::VEH_COMP_ID_AI_LOD] = slot_idx as u16;
            let f_off = slot_idx * AI_LOD_STRIDE + sdk::VEH_AI_LOD_FLAGS_OFF;
            ai_lod_pool[f_off..f_off + 4].copy_from_slice(&lod_bits.to_le_bytes());
        }
        // Mark slot 0 as traffic.
        comp_map[sdk::VEH_COMP_ID_TRAFFIC] = 0;

        let c0 = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots_a,
            None,
        )
        .expect("valid synthetic vehicle pool");
        assert_eq!(
            c0,
            VehiclePoolCounts {
                cap: CAP as u32,
                total: 5,
                real: 2,
                dummy: 1,
                superdummy: 1,
                other: 1,
                traffic: 1,
            }
        );

        // Mutate pool at t=1s:
        // - slot 0: Real -> SuperDummy (`r->sd = 1`)
        // - slot 2: Dummy -> Real (`d->r = 1`)
        // - slot 4: deleted (`-del = 1`)
        // - slot 5: newly spawned as Dummy (`+spawn = 1`)
        let s0_off = sdk::VEH_AI_LOD_FLAGS_OFF;
        ai_lod_pool[s0_off..s0_off + 4].copy_from_slice(&sdk::VEH_AI_LOD_FLAG_SUPERDUMMY.to_le_bytes());
        let s2_off = 2 * AI_LOD_STRIDE + sdk::VEH_AI_LOD_FLAGS_OFF;
        ai_lod_pool[s2_off..s2_off + 4].copy_from_slice(&0u32.to_le_bytes());
        flags[4] = 0x0002_0005; // freed
        flags[5] = (1u32 << 17) | OCC_MASK;
        let h5 = sdk::VEHICLE_HANDLE_TYPE_VEH | 5u32;
        storage[5 * VEH_STRIDE + sdk::VEHICLE_HANDLE_OFF..5 * VEH_STRIDE + sdk::VEHICLE_HANDLE_OFF + 4]
            .copy_from_slice(&h5.to_le_bytes());
        comp_map[5 * COMP_STRIDE + sdk::VEH_COMP_ID_AI_LOD] = 5;
        let s5_off = 5 * AI_LOD_STRIDE + sdk::VEH_AI_LOD_FLAGS_OFF;
        ai_lod_pool[s5_off..s5_off + 4].copy_from_slice(&sdk::VEH_AI_LOD_FLAG_DUMMY.to_le_bytes());

        let c1 = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots_b,
            None,
        )
        .expect("mutated synthetic vehicle pool");
        assert_eq!(
            c1,
            VehiclePoolCounts {
                cap: CAP as u32,
                total: 5,
                real: 2,
                dummy: 1,
                superdummy: 2,
                other: 0,
                traffic: 0,
            }
        );
        let tr = diff_vehicle_pool_slots(&slots_a, &slots_b);
        assert_eq!(tr.spawned, 1);
        assert_eq!(tr.deleted, 1);
        assert_eq!(tr.r_to_sd, 1);
        assert_eq!(tr.d_to_r, 1);
        assert_eq!(tr.r_to_d, 0);
        assert_eq!(tr.sd_to_r, 0);

        // Corrupt capacity (`> VEHICLE_POOL_MAX_CAP`) cleanly rejected with structured header detail.
        let bad_cap = VEHICLE_POOL_MAX_CAP + 1;
        pool_hdr[sdk::FW_POOL_CAPACITY_OFF..sdk::FW_POOL_CAPACITY_OFF + 4]
            .copy_from_slice(&bad_cap.to_le_bytes());
        let cap_err = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots_b,
            None,
        )
        .expect_err("corrupt capacity must fail with structured error");
        assert_eq!(cap_err.step, "cap_out_of_range");
        assert_eq!(cap_err.pool_ptr, pool_hdr.as_ptr() as usize);
        assert_eq!(cap_err.storage_ptr, storage.as_ptr() as usize);
        assert_eq!(cap_err.flags_ptr, flags.as_ptr() as usize);
        assert_eq!(cap_err.cap, bad_cap);
        assert_eq!(cap_err.elem_size, VEH_STRIDE as u32);
        assert_eq!(cap_err.occ_mask, OCC_MASK);
        assert_eq!(cap_err.used_count, 5);
    }

    #[test]
    fn vehicle_pool_demand_committed_sparse_storage_and_structured_errors() {
        const PAGE_64K: usize = 64 * 1024;
        const NUM_PAGES: usize = 4;
        const TOTAL_STORAGE_BYTES: usize = NUM_PAGES * PAGE_64K;
        const VEH_STRIDE: usize = 0x100;
        const CAP: usize = TOTAL_STORAGE_BYTES / VEH_STRIDE; // 1024 slots across 4x 64 KiB pages
        const COMP_STRIDE: usize = 0x20;
        const AI_LOD_STRIDE: usize = 0x40;
        const OCC_MASK: u32 = 0x0001_ffff;

        struct SparseAllocGuard(*mut c_void);
        impl Drop for SparseAllocGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: releasing our own `VirtualAlloc` reservation.
                    unsafe {
                        VirtualFree(self.0, 0, MEM_RELEASE);
                    }
                }
            }
        }

        // Reproduce RAGE 9 `fwBasePool::Init` (`0x1416CC053..0x1416CC0A5`): reserve 4x 64 KiB
        // virtual storage and commit ONLY pages 0 and 2 while leaving pages 1 and 3 `MEM_RESERVE`.
        // SAFETY: reserving private virtual address space for an isolated unit test.
        let raw_base = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                TOTAL_STORAGE_BYTES,
                MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        assert!(!raw_base.is_null(), "VirtualAlloc(MEM_RESERVE) failed");
        let _guard = SparseAllocGuard(raw_base);
        let storage_base = raw_base as usize;

        for page_idx in [0usize, 2usize] {
            let page_va = storage_base + page_idx * PAGE_64K;
            // SAFETY: committing a 64 KiB page inside our own reservation.
            let committed = unsafe {
                VirtualAlloc(
                    page_va as *const c_void,
                    PAGE_64K,
                    MEM_COMMIT,
                    PAGE_READWRITE,
                )
            };
            assert!(!committed.is_null(), "VirtualAlloc(MEM_COMMIT) page {page_idx} failed");
        }

        // Verify the sparse layout reproduces the exact full-span failure: full-span
        // `ensure_readable` MUST fail while committed pages 0 & 2 succeed and page 1 stays reserved.
        let mut probe_cache = ReadableRegionCache::new();
        assert!(
            !probe_cache.ensure_readable(storage_base, TOTAL_STORAGE_BYTES),
            "sparse MEM_RESERVE pool must fail full-span ensure_readable"
        );
        assert!(probe_cache.ensure_readable(storage_base, PAGE_64K));
        assert!(!probe_cache.ensure_readable(storage_base + PAGE_64K, 4));
        assert!(probe_cache.ensure_readable(storage_base + 2 * PAGE_64K, PAGE_64K));

        let mut fake_image = vec![0u8; 0x200];
        let mut pool_hdr = [0u8; sdk::FW_POOL_HEADER_SIZE];
        let mut flags = vec![0x0002_0001u32; CAP];
        let mut comp_map = vec![u16::MAX; 4 * COMP_STRIDE];
        let mut comp_pools = vec![0u8; (sdk::VEH_COMP_ID_TRAFFIC + 1) * 16];
        let mut ai_lod_pool = vec![0u8; 4 * AI_LOD_STRIDE];
        let traffic_dummy_pool = [0u8; 64];

        let rvas = VehiclePoolLayoutRvas {
            pool_rva: 0x00,
            fallback_pool_rva: 0x08,
            stride_rva: 0x10,
            map_rva: 0x18,
            pools_rva: 0x20,
            xform_entry_rva: None,
            xform_id_mode_rva: None,
            xform_std_getpos_rva: None,
        };

        let ai_off = sdk::VEH_COMP_ID_AI_LOD * 16;
        comp_pools[ai_off..ai_off + 8]
            .copy_from_slice(&(ai_lod_pool.as_ptr() as usize as u64).to_le_bytes());
        comp_pools[ai_off + 8..ai_off + 16].copy_from_slice(&(AI_LOD_STRIDE as u64).to_le_bytes());
        let tr_off = sdk::VEH_COMP_ID_TRAFFIC * 16;
        comp_pools[tr_off..tr_off + 8]
            .copy_from_slice(&(traffic_dummy_pool.as_ptr() as usize as u64).to_le_bytes());

        pool_hdr[sdk::FW_POOL_STORAGE_OFF..sdk::FW_POOL_STORAGE_OFF + 8]
            .copy_from_slice(&(storage_base as u64).to_le_bytes());
        pool_hdr[sdk::FW_POOL_ELEM_SIZE_OFF..sdk::FW_POOL_ELEM_SIZE_OFF + 4]
            .copy_from_slice(&(VEH_STRIDE as u32).to_le_bytes());
        pool_hdr[sdk::FW_POOL_CAPACITY_OFF..sdk::FW_POOL_CAPACITY_OFF + 4]
            .copy_from_slice(&(CAP as u32).to_le_bytes());
        pool_hdr[sdk::FW_POOL_USED_COUNT_OFF..sdk::FW_POOL_USED_COUNT_OFF + 4]
            .copy_from_slice(&2u32.to_le_bytes());
        pool_hdr[sdk::FW_POOL_FLAGS_OFF..sdk::FW_POOL_FLAGS_OFF + 8]
            .copy_from_slice(&(flags.as_ptr() as usize as u64).to_le_bytes());
        pool_hdr[sdk::FW_POOL_OCC_MASK_OFF..sdk::FW_POOL_OCC_MASK_OFF + 4]
            .copy_from_slice(&OCC_MASK.to_le_bytes());

        fake_image[rvas.pool_rva..rvas.pool_rva + 8]
            .copy_from_slice(&(pool_hdr.as_ptr() as usize as u64).to_le_bytes());
        fake_image[rvas.stride_rva..rvas.stride_rva + 4]
            .copy_from_slice(&(COMP_STRIDE as u32).to_le_bytes());
        fake_image[rvas.map_rva..rvas.map_rva + 8]
            .copy_from_slice(&(comp_map.as_ptr() as usize as u64).to_le_bytes());
        fake_image[rvas.pools_rva..rvas.pools_rva + 8]
            .copy_from_slice(&(comp_pools.as_ptr() as usize as u64).to_le_bytes());

        // Populate slot 0 (committed page 0, Real + traffic) and slot 512 (committed page 2, SuperDummy).
        flags[0] = (1u32 << 17) | OCC_MASK;
        flags[512] = (2u32 << 17) | OCC_MASK;
        let h0 = sdk::VEHICLE_HANDLE_TYPE_VEH | 0u32;
        let h512 = sdk::VEHICLE_HANDLE_TYPE_VEH | 1u32;
        // SAFETY: page 0 and page 2 (`512 * 0x100 = 2 * 64 KiB`) are committed `PAGE_READWRITE`.
        unsafe {
            std::ptr::write_unaligned((storage_base + sdk::VEHICLE_HANDLE_OFF) as *mut u32, h0);
            std::ptr::write_unaligned(
                (storage_base + 512 * VEH_STRIDE + sdk::VEHICLE_HANDLE_OFF) as *mut u32,
                h512,
            );
        }
        comp_map[sdk::VEH_COMP_ID_AI_LOD] = 0;
        comp_map[sdk::VEH_COMP_ID_TRAFFIC] = 0;
        comp_map[COMP_STRIDE + sdk::VEH_COMP_ID_AI_LOD] = 1;
        ai_lod_pool[sdk::VEH_AI_LOD_FLAGS_OFF..sdk::VEH_AI_LOD_FLAGS_OFF + 4]
            .copy_from_slice(&0u32.to_le_bytes());
        ai_lod_pool[AI_LOD_STRIDE + sdk::VEH_AI_LOD_FLAGS_OFF..AI_LOD_STRIDE + sdk::VEH_AI_LOD_FLAGS_OFF + 4]
            .copy_from_slice(&sdk::VEH_AI_LOD_FLAG_SUPERDUMMY.to_le_bytes());

        let mut slots = Vec::new();
        let mut meta = VehiclePoolSampleMeta::default();
        let counts = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            Some(&mut meta),
        )
        .expect("sparse demand-committed storage must succeed without full-span ensure_readable");
        assert_eq!(
            counts,
            VehiclePoolCounts {
                cap: CAP as u32,
                total: 2,
                real: 1,
                dummy: 0,
                superdummy: 1,
                other: 0,
                traffic: 1,
            }
        );
        assert_eq!(meta.pool_ptr, pool_hdr.as_ptr() as usize);
        assert_eq!(meta.storage_ptr, storage_base);
        assert_eq!(meta.flags_ptr, flags.as_ptr() as usize);
        assert_eq!(meta.elem_size, VEH_STRIDE as u32);
        assert_eq!(meta.occ_mask, OCC_MASK);
        assert_eq!(meta.used_count, 2);
        assert_eq!(meta.ecs_diag, None);

        // Simulate a concurrent page-decommit race: slot 256 lives in uncommitted `MEM_RESERVE`
        // page 1 (`256 * 0x100 = 0x10000`). Per-slot `mem.read_u32` safely classifies it as `Other`.
        flags[256] = (1u32 << 17) | OCC_MASK;
        let raced = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            None,
        )
        .expect("uncommitted slot page must not fault");
        assert_eq!(raced.total, 3);
        assert_eq!(raced.other, 1);
        flags[256] = 0x0002_0001;

        // ECS failure degrades gracefully to `other` while exposing raw ECS globals in `meta.ecs_diag`.
        fake_image[rvas.stride_rva..rvas.stride_rva + 4].copy_from_slice(&0u32.to_le_bytes());
        let no_ecs = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            Some(&mut meta),
        )
        .expect("missing ECS must still count occupied vehicles as other");
        assert_eq!(no_ecs.total, 2);
        assert_eq!(no_ecs.other, 2);
        let ecs_diag = meta.ecs_diag.expect("missing ECS must populate diagnostic payload");
        assert_eq!(ecs_diag.reason, "comp_stride_out_of_range");
        assert_eq!(ecs_diag.comp_stride, 0);
        assert_eq!(ecs_diag.comp_map, comp_map.as_ptr() as usize);
        assert_eq!(ecs_diag.comp_pools, comp_pools.as_ptr() as usize);
        fake_image[rvas.stride_rva..rvas.stride_rva + 4]
            .copy_from_slice(&(COMP_STRIDE as u32).to_le_bytes());

        // Structured header failure diagnostics (`VehiclePoolSampleError`).
        let uncomm_va = storage_base + PAGE_64K;
        pool_hdr[sdk::FW_POOL_FLAGS_OFF..sdk::FW_POOL_FLAGS_OFF + 8]
            .copy_from_slice(&(uncomm_va as u64).to_le_bytes());
        let e_flags = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            None,
        )
        .expect_err("uncommitted flags_ptr must fail");
        assert_eq!(e_flags.step, "flags_unreadable");
        assert_eq!(e_flags.flags_ptr, uncomm_va);
        assert_eq!(e_flags.used_count, 2);
        pool_hdr[sdk::FW_POOL_FLAGS_OFF..sdk::FW_POOL_FLAGS_OFF + 8]
            .copy_from_slice(&(flags.as_ptr() as usize as u64).to_le_bytes());

        pool_hdr[sdk::FW_POOL_STORAGE_OFF..sdk::FW_POOL_STORAGE_OFF + 8]
            .copy_from_slice(&0u64.to_le_bytes());
        let e_storage = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            None,
        )
        .expect_err("null storage_ptr must fail");
        assert_eq!(e_storage.step, "storage_va_invalid");
        assert_eq!(e_storage.storage_ptr, 0);
        assert_eq!(e_storage.used_count, 2);
        pool_hdr[sdk::FW_POOL_STORAGE_OFF..sdk::FW_POOL_STORAGE_OFF + 8]
            .copy_from_slice(&(storage_base as u64).to_le_bytes());

        pool_hdr[sdk::FW_POOL_OCC_MASK_OFF..sdk::FW_POOL_OCC_MASK_OFF + 4]
            .copy_from_slice(&0u32.to_le_bytes());
        let e_mask = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            None,
        )
        .expect_err("zero occ_mask must fail");
        assert_eq!(e_mask.step, "occ_mask_zero");
        assert_eq!(e_mask.used_count, 2);
        pool_hdr[sdk::FW_POOL_OCC_MASK_OFF..sdk::FW_POOL_OCC_MASK_OFF + 4]
            .copy_from_slice(&OCC_MASK.to_le_bytes());

        pool_hdr[sdk::FW_POOL_ELEM_SIZE_OFF..sdk::FW_POOL_ELEM_SIZE_OFF + 4]
            .copy_from_slice(&0x10u32.to_le_bytes());
        let e_stride = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            None,
        )
        .expect_err("too-small elem_size must fail");
        assert_eq!(e_stride.step, "elem_size_out_of_range");
        assert_eq!(e_stride.elem_size, 0x10);
        pool_hdr[sdk::FW_POOL_ELEM_SIZE_OFF..sdk::FW_POOL_ELEM_SIZE_OFF + 4]
            .copy_from_slice(&(VEH_STRIDE as u32).to_le_bytes());

        fake_image[rvas.pool_rva..rvas.pool_rva + 8]
            .copy_from_slice(&(uncomm_va as u64).to_le_bytes());
        let e_hdr = sample_vehicle_pool_with_rvas(
            fake_image.as_ptr() as usize,
            fake_image.len(),
            rvas,
            &mut slots,
            None,
        )
        .expect_err("uncommitted pool header must fail");
        assert_eq!(e_hdr.step, "pool_header_unreadable");
        assert_eq!(e_hdr.pool_ptr, uncomm_va);

        // Protection check accepts `PAGE_EXECUTE_WRITECOPY` (`0x80`) and rejects guard/noaccess/exec-only.
        assert!(is_readable_page_protect(PAGE_READONLY));
        assert!(is_readable_page_protect(PAGE_READWRITE));
        assert!(is_readable_page_protect(PAGE_WRITECOPY));
        assert!(is_readable_page_protect(PAGE_EXECUTE_READ));
        assert!(is_readable_page_protect(PAGE_EXECUTE_READWRITE));
        assert!(is_readable_page_protect(PAGE_EXECUTE_WRITECOPY));
        assert!(!is_readable_page_protect(PAGE_NOACCESS));
        assert!(!is_readable_page_protect(0x10)); // PAGE_EXECUTE
        assert!(!is_readable_page_protect(PAGE_READWRITE | PAGE_GUARD));

        // Failure rate-limiter (ticks 1, 5, 15, then every 30s) & empty-pool heartbeat (first tick + every 10s).
        for tick in [1u64, 5, 15, 30, 60, 90] {
            assert!(should_log_vehicle_pool_failure(tick), "expected log on fail_tick={tick}");
        }
        for tick in [0u64, 2, 3, 4, 6, 14, 16, 29, 31, 59] {
            assert!(!should_log_vehicle_pool_failure(tick), "expected quiet on fail_tick={tick}");
        }
        let empty = VehiclePoolCounts::default();
        let non_empty = VehiclePoolCounts {
            total: 1,
            ..VehiclePoolCounts::default()
        };
        let no_tr = VehiclePoolTransitions::default();
        let del_tr = VehiclePoolTransitions {
            deleted: 1,
            ..VehiclePoolTransitions::default()
        };
        assert!(should_emit_vehicle_pool_line(non_empty, no_tr, false, 0));
        assert!(should_emit_vehicle_pool_line(empty, del_tr, false, 0));
        assert!(should_emit_vehicle_pool_line(empty, no_tr, true, 1));
        assert!(should_emit_vehicle_pool_line(empty, no_tr, false, 1));
        for t in 2..=9u64 {
            assert!(!should_emit_vehicle_pool_line(empty, no_tr, false, t));
        }
        assert!(should_emit_vehicle_pool_line(empty, no_tr, false, 10));
        assert!(!should_emit_vehicle_pool_line(empty, no_tr, false, 11));
        assert!(should_emit_vehicle_pool_line(empty, no_tr, false, 20));
    }

    #[test]
    fn vehicle_near_camera_events_and_synthetic_transform_walk() {
        const CAP: usize = 6;
        const VEH_STRIDE: usize = 0x100;
        const COMP_STRIDE: usize = 0x20;
        const AI_LOD_STRIDE: usize = 0x40;
        const XFORM_COMP_ID: usize = 3;
        const XFORM_STRIDE: usize = 0x240;
        const OCC_MASK: u32 = 0x0001_ffff;
        const STD_GETPOS_RVA: usize = 0x180;

        let mut fake_image = vec![0u8; 0x300];
        let mut pool_hdr = [0u8; sdk::FW_POOL_HEADER_SIZE];
        let mut flags = [0x0002_0001u32; CAP];
        let mut storage = vec![0u8; CAP * VEH_STRIDE];
        let mut comp_map = vec![u16::MAX; CAP * COMP_STRIDE];
        let mut comp_pools = vec![0u8; (sdk::VEH_COMP_ID_TRAFFIC + 1) * 16];
        let mut ai_lod_pool = vec![0u8; CAP * AI_LOD_STRIDE];
        let mut xform_map = vec![u16::MAX; CAP * COMP_STRIDE];
        let mut xform_pools = vec![0u8; (XFORM_COMP_ID + 1) * 16];
        let mut xform_pool = vec![0u8; CAP * XFORM_STRIDE];
        let mut std_vtable = [0u8; 0x80];
        let mut custom_vtable = [0u8; 0x80];
        let traffic_dummy_pool = [0u8; 64];

        let base = fake_image.as_ptr() as usize;
        std_vtable[sdk::ENTITY_TRANSFORM_VTABLE_GETPOS_OFF
            ..sdk::ENTITY_TRANSFORM_VTABLE_GETPOS_OFF + 8]
            .copy_from_slice(&((base + STD_GETPOS_RVA) as u64).to_le_bytes());
        custom_vtable[sdk::ENTITY_TRANSFORM_VTABLE_GETPOS_OFF
            ..sdk::ENTITY_TRANSFORM_VTABLE_GETPOS_OFF + 8]
            .copy_from_slice(&((base + STD_GETPOS_RVA + 0x40) as u64).to_le_bytes());

        let rvas = VehiclePoolLayoutRvas {
            pool_rva: 0x00,
            fallback_pool_rva: 0x08,
            stride_rva: 0x10,
            map_rva: 0x18,
            pools_rva: 0x20,
            xform_entry_rva: Some(0x80),
            xform_id_mode_rva: Some(0x40),
            xform_std_getpos_rva: Some(STD_GETPOS_RVA),
        };

        // Wire ECS AI-LOD + traffic pools.
        let ai_off = sdk::VEH_COMP_ID_AI_LOD * 16;
        comp_pools[ai_off..ai_off + 8]
            .copy_from_slice(&(ai_lod_pool.as_ptr() as usize as u64).to_le_bytes());
        comp_pools[ai_off + 8..ai_off + 16].copy_from_slice(&(AI_LOD_STRIDE as u64).to_le_bytes());
        let tr_off = sdk::VEH_COMP_ID_TRAFFIC * 16;
        comp_pools[tr_off..tr_off + 8]
            .copy_from_slice(&(traffic_dummy_pool.as_ptr() as usize as u64).to_le_bytes());

        // Wire `sub_144D9FA60` transform entry (`id_mode = 1` -> comp_id at `entry + 0x38`).
        let xf_desc_off = XFORM_COMP_ID * 16;
        xform_pools[xf_desc_off..xf_desc_off + 8]
            .copy_from_slice(&(xform_pool.as_ptr() as usize as u64).to_le_bytes());
        xform_pools[xf_desc_off + 8..xf_desc_off + 16]
            .copy_from_slice(&(XFORM_STRIDE as u64).to_le_bytes());
        let entry = rvas.xform_entry_rva.unwrap();
        fake_image[rvas.xform_id_mode_rva.unwrap()] = 1u8;
        fake_image[entry + sdk::ENTITY_TRANSFORM_COMP_STRIDE_OFF
            ..entry + sdk::ENTITY_TRANSFORM_COMP_STRIDE_OFF + 4]
            .copy_from_slice(&(COMP_STRIDE as u32).to_le_bytes());
        fake_image[entry + sdk::ENTITY_TRANSFORM_COMP_MAP_OFF
            ..entry + sdk::ENTITY_TRANSFORM_COMP_MAP_OFF + 8]
            .copy_from_slice(&(xform_map.as_ptr() as usize as u64).to_le_bytes());
        fake_image[entry + sdk::ENTITY_TRANSFORM_COMP_POOLS_OFF
            ..entry + sdk::ENTITY_TRANSFORM_COMP_POOLS_OFF + 8]
            .copy_from_slice(&(xform_pools.as_ptr() as usize as u64).to_le_bytes());
        fake_image[entry + sdk::ENTITY_TRANSFORM_COMP_ID_OFF] = XFORM_COMP_ID as u8;

        // Wire `fwBasePool` header & fake image globals.
        pool_hdr[sdk::FW_POOL_STORAGE_OFF..sdk::FW_POOL_STORAGE_OFF + 8]
            .copy_from_slice(&(storage.as_ptr() as usize as u64).to_le_bytes());
        pool_hdr[sdk::FW_POOL_ELEM_SIZE_OFF..sdk::FW_POOL_ELEM_SIZE_OFF + 4]
            .copy_from_slice(&(VEH_STRIDE as u32).to_le_bytes());
        pool_hdr[sdk::FW_POOL_CAPACITY_OFF..sdk::FW_POOL_CAPACITY_OFF + 4]
            .copy_from_slice(&(CAP as u32).to_le_bytes());
        pool_hdr[sdk::FW_POOL_USED_COUNT_OFF..sdk::FW_POOL_USED_COUNT_OFF + 4]
            .copy_from_slice(&6u32.to_le_bytes());
        pool_hdr[sdk::FW_POOL_FLAGS_OFF..sdk::FW_POOL_FLAGS_OFF + 8]
            .copy_from_slice(&(flags.as_ptr() as usize as u64).to_le_bytes());
        pool_hdr[sdk::FW_POOL_OCC_MASK_OFF..sdk::FW_POOL_OCC_MASK_OFF + 4]
            .copy_from_slice(&OCC_MASK.to_le_bytes());

        fake_image[rvas.pool_rva..rvas.pool_rva + 8]
            .copy_from_slice(&(pool_hdr.as_ptr() as usize as u64).to_le_bytes());
        fake_image[rvas.stride_rva..rvas.stride_rva + 4]
            .copy_from_slice(&(COMP_STRIDE as u32).to_le_bytes());
        fake_image[rvas.map_rva..rvas.map_rva + 8]
            .copy_from_slice(&(comp_map.as_ptr() as usize as u64).to_le_bytes());
        fake_image[rvas.pools_rva..rvas.pools_rva + 8]
            .copy_from_slice(&(comp_pools.as_ptr() as usize as u64).to_le_bytes());

        // Camera at origin looking +Y (`[0, 1, 0]`):
        // - slot 0: 25 m straight ahead (`front`), Real + traffic -> will demote `r->sd`
        // - slot 1: 40 m behind (`behind`), Real -> will be freed (`slot_freed`)
        // - slot 2: 15 m to the right (`side`), SuperDummy -> will be reallocated (`slot_reallocated`)
        // - slot 3: 120 m ahead (> 80 m) -> deleted, MUST be filtered out!
        // - slot 4: invalid transform bit (`+0x216 & 8 != 0`) -> pos must be `None`
        // - slot 5: non-standard transform vtable -> skipped safely & counted in `meta.non_std_xform`
        let setups: [(usize, u32, u32, [f32; 3], u8, bool); 6] = [
            (0, 0x00, 0x0018_0000, [0.0, 25.0, 0.0], 0, true),
            (1, 0x00, 0x0008_0000, [0.0, -40.0, 0.0], 0, true),
            (2, 0x04, 0x0010_0000, [15.0, 0.0, 0.0], 0, true),
            (3, 0x00, 0x0000_0000, [0.0, 120.0, 0.0], 0, true),
            (4, 0x00, 0x0000_0000, [5.0, 5.0, 0.0], sdk::ENTITY_TRANSFORM_INVALID_BIT, true),
            (5, 0x00, 0x0000_0000, [10.0, 10.0, 0.0], 0, false),
        ];
        for &(i, lod_bits, pop, pos, inv_bit, std_vt) in &setups {
            flags[i] = (1u32 << 17) | OCC_MASK;
            let h = sdk::VEHICLE_HANDLE_TYPE_VEH | (i as u32);
            let s_off = i * VEH_STRIDE;
            storage[s_off + sdk::VEHICLE_HANDLE_OFF..s_off + sdk::VEHICLE_HANDLE_OFF + 4]
                .copy_from_slice(&h.to_le_bytes());
            storage[s_off + sdk::VEHICLE_POP_FLAGS_OFF..s_off + sdk::VEHICLE_POP_FLAGS_OFF + 4]
                .copy_from_slice(&pop.to_le_bytes());
            comp_map[i * COMP_STRIDE + sdk::VEH_COMP_ID_AI_LOD] = i as u16;
            let a_off = i * AI_LOD_STRIDE + sdk::VEH_AI_LOD_FLAGS_OFF;
            ai_lod_pool[a_off..a_off + 4].copy_from_slice(&lod_bits.to_le_bytes());

            xform_map[i * COMP_STRIDE + XFORM_COMP_ID] = i as u16;
            let x_off = i * XFORM_STRIDE;
            let vt_ptr = if std_vt {
                std_vtable.as_ptr() as usize as u64
            } else {
                custom_vtable.as_ptr() as usize as u64
            };
            xform_pool[x_off..x_off + 8].copy_from_slice(&vt_ptr.to_le_bytes());
            for (k, c) in pos.iter().enumerate() {
                let p_off = x_off + sdk::ENTITY_TRANSFORM_POS_OFF + k * 4;
                xform_pool[p_off..p_off + 4].copy_from_slice(&c.to_le_bytes());
            }
            xform_pool[x_off + sdk::ENTITY_TRANSFORM_INVALID_FLAGS_OFF] = inv_bit;
        }
        comp_map[sdk::VEH_COMP_ID_TRAFFIC] = 0;

        let mut prev_slots = Vec::new();
        let mut meta0 = VehiclePoolSampleMeta::default();
        let c0 = sample_vehicle_pool_with_rvas(
            base,
            fake_image.len(),
            rvas,
            &mut prev_slots,
            Some(&mut meta0),
        )
        .expect("t0 sample with transform table");
        assert_eq!(c0.total, 6);
        assert!(meta0.xform_diag.is_none());
        assert_eq!(meta0.non_std_xform, 1);
        assert_eq!(meta0.first_non_std_vfunc, base + STD_GETPOS_RVA + 0x40);
        assert_eq!(prev_slots[0].unwrap().pos, Some([0.0, 25.0, 0.0]));
        assert_eq!(prev_slots[0].unwrap().pop_flags, 0x0018_0000);
        assert!(prev_slots[0].unwrap().is_traffic);
        assert_eq!(prev_slots[4].unwrap().pos, None, "+0x216 bit 3 must invalidate pos");
        assert_eq!(prev_slots[5].unwrap().pos, None, "non-std vtable must skip pos safely");

        // Mutate at t1:
        // - slot 0: Real -> SuperDummy (`lod_demote_r_to_sd`)
        // - slot 1: freed (`slot_freed`)
        // - slot 2: ABA generation bump (`slot_reallocated`)
        // - slot 3: freed at 120 m (> 80 m -> must NOT appear in near events)
        ai_lod_pool[sdk::VEH_AI_LOD_FLAGS_OFF..sdk::VEH_AI_LOD_FLAGS_OFF + 4]
            .copy_from_slice(&sdk::VEH_AI_LOD_FLAG_SUPERDUMMY.to_le_bytes());
        flags[1] = 0x0002_0005;
        flags[2] = (2u32 << 17) | OCC_MASK;
        flags[3] = 0x0002_0005;

        let mut cur_slots = Vec::new();
        let c1 = sample_vehicle_pool_with_rvas(base, fake_image.len(), rvas, &mut cur_slots, None)
            .expect("t1 sample");
        let events = collect_near_camera_vehicle_events(
            &prev_slots,
            &cur_slots,
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            VEHICLE_NEAR_CAMERA_MAX_DIST_M,
        );
        // Sorted closest-first: slot 2 (15 m side), slot 0 (25 m front), slot 1 (40 m behind); slot 3 (120 m) excluded.
        assert_eq!(events.len(), 3);
        assert_eq!((events[0].slot, events[0].kind, events[0].reason), (2, VehicleNearEventKind::Deleted, "slot_reallocated"));
        assert_eq!(classify_vehicle_near_vis(events[0].vis_dot), "side");
        assert_eq!((events[1].slot, events[1].kind, events[1].reason), (0, VehicleNearEventKind::DemotedRealToSuperDummy, "lod_demote_r_to_sd"));
        assert_eq!(classify_vehicle_near_vis(events[1].vis_dot), "front");
        assert_eq!((events[1].prev_lod_flags, events[1].next_lod_flags), (Some(0x00), Some(0x04)));
        assert_eq!((events[2].slot, events[2].kind, events[2].reason), (1, VehicleNearEventKind::Deleted, "slot_freed"));
        assert_eq!(classify_vehicle_near_vis(events[2].vis_dot), "behind");

        let line = format_vehicle_near_event_line(
            &events[1],
            c1,
            [0.0, 0.0, 0.0],
            5120 * 1024 * 1024,
            0,
        );
        assert!(line.contains("VEHICLE_NEAR event=r->sd slot=0 dist=25.0m vis=front(+1.00)"));
        assert!(line.contains("reason=lod_demote_r_to_sd lod_flags=0x0->0x4 pop_flags=0x00180000 traffic=true"));
        assert!(line.contains("stream_used_mb=5120.0 oom=0"));
    }
}
