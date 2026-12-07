//! Ported `Gimzzy-Larp` (`larp.exe`, GPL-3.0 private adaptation) hooks & patches
//! for RAGE 9 (`game_scarlett_master.exe` `1.0.2.1`), derived from Hex-Rays C pseudocode.
//!
//! Every group is gated behind its own default-OFF `VICTORY_LARP_*` / `VICTORY_REC_THREADS` flag:
//! - Group A (`VICTORY_LARP_HEAP_EVENTS=1`): all 17 Group-20 heap-event detours.
//! - Group D (`VICTORY_LARP_REFLEX_TOKEN=1`): Group-15 Reflex sim markers + frame token.
//! - Group E-1 (`VICTORY_LARP_NO_ASYNC_COMPUTE=1`): 1-byte patch at `0x019f4f78` (`1 -> 0`).
//! - Group E-2 (`VICTORY_REC_THREADS=5..=8` / `VICTORY_LARP_RECORDING_THREADS=5..=8`): Group-19 5 -> N title recording threads.
//! - Group F-1 (`VICTORY_LARP_STREAM_BUDGET_MB=<MB>`): Group-3 `xmem_pager_init` budget scaling.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::System::{
    Diagnostics::Debug::FlushInstructionCache,
    Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect},
    Threading::GetCurrentProcess,
};

use crate::rage_hook::{
    HookKind, HookSlot, install_wrapper_detour, is_rva_hooked_in_registry, is_writable_data_rva,
    verify_pdata_and_text_for_detour, verify_pdata_leaf_gap_and_text,
};
use victory_core::larp_bus;

const MIN_USER_VA: usize = 0x1_0000;
const MAX_USER_VA: usize = 1usize << 47;

#[inline]
fn valid_ptr(p: usize) -> bool {
    (MIN_USER_VA..MAX_USER_VA).contains(&p)
}

#[inline]
unsafe fn rd_u8(addr: usize) -> u8 {
    unsafe { *(addr as *const u8) }
}
#[inline]
unsafe fn rd_u16(addr: usize) -> u16 {
    unsafe { *(addr as *const u16) }
}
#[inline]
unsafe fn rd_u32(addr: usize) -> u32 {
    unsafe { *(addr as *const u32) }
}
#[inline]
unsafe fn rd_i32(addr: usize) -> i32 {
    unsafe { *(addr as *const i32) }
}
#[inline]
unsafe fn rd_i64(addr: usize) -> i64 {
    unsafe { *(addr as *const i64) }
}
#[inline]
unsafe fn rd_usize(addr: usize) -> usize {
    unsafe { *(addr as *const usize) }
}

static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static IMAGE_SIZE: AtomicUsize = AtomicUsize::new(0);

// ---------------------------------------------------------------------------
// Verified RAGE 9 `1.0.2.1` RVAs & Prologues (`BT+0xF88`, `BT+0x548`, `g03`, `g19`)
// ---------------------------------------------------------------------------

// Group 20 (17 Heap-Events hooks)
const RVA_CACHE_WB: usize = 0x04e4_b670;
const RVA_CACHE_WB_END: usize = 0x04e4_b68e;
const PRO_CACHE_WB: &[u8] = &[0x48, 0x8d, 0x44, 0x0a, 0xff, 0x48, 0x83, 0xe1, 0xc0];

const RVA_FRAMEHEAP_FLIP: usize = 0x0267_84b0;
const RVA_FRAMEHEAP_FLIP_END: usize = 0x0267_85e0; // verified .pdata gap 0x26784ab..0x26785e0 (leaf fn)
const PRO_FRAMEHEAP_FLIP: &[u8] = &[0x0f, 0xb6, 0x05, 0x4d, 0x5e, 0x13, 0x05]; // rel32 at 3

const RVA_ENQUEUE_LISTS: usize = 0x002a_42d0;
const PRO_ENQUEUE_LISTS: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

const RVA_ENQUEUE_BATCH: usize = 0x0060_7530;
const PRO_ENQUEUE_BATCH: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

const RVA_DISCARD_BATCH: usize = 0x001f_6130;
const PRO_DISCARD_BATCH: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

const RVA_GCTX_KICK: usize = 0x0005_7300;
const PRO_GCTX_KICK: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28];

const RVA_CCTX_KICK_ASYNC: usize = 0x0009_4460;
const PRO_CCTX_KICK_ASYNC: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x48];

const RVA_GCTX_END_PHASE: usize = 0x0006_0780;
const PRO_GCTX_END_PHASE: &[u8] = &[0x56, 0x53, 0x48, 0x83, 0xec, 0x28];

const RVA_MAT_CB_CREATE: usize = 0x04f9_66a0;
const PRO_MAT_CB_CREATE: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

const RVA_MAT_SET_CB: usize = 0x04f9_6890;
const PRO_MAT_SET_CB: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53];

const RVA_MAT_COPY_PARAM: usize = 0x0128_08c0;
const PRO_MAT_COPY_PARAM: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53];

const RVA_MAT_SET_TEX: usize = 0x04f6_69b0;
const PRO_MAT_SET_TEX: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53];

const RVA_MAT_REBUILD_TEX: usize = 0x0249_a790;
const PRO_MAT_REBUILD_TEX: &[u8] = &[0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53];

const RVA_MAT_BIND_INST: usize = 0x04da_8bd0;
const PRO_MAT_BIND_INST: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

const RVA_GPUPOOL_REC48: usize = 0x04f3_f640;
const PRO_GPUPOOL_REC48: &[u8] = &[0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28];

const RVA_DRAWPACKET_BUILD: usize = 0x035a_3b80;
const PRO_DRAWPACKET_BUILD: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

const RVA_VIEW_FINISH_FILL: usize = 0x0003_1890;
const PRO_VIEW_FINISH_FILL: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53];

// Group 15 (Reflex + Frame Token)
const RVA_INGAME_TICK: usize = 0x0081_2620;
const PRO_INGAME_TICK: &[u8] = &[0x56, 0x48, 0x83, 0xec, 0x30, 0x48, 0x89, 0xce];

const RVA_POST_FRAME_TOKEN: usize = 0x0248_44d0;
const PRO_POST_FRAME_TOKEN: &[u8] = &[0x48, 0x83, 0xec, 0x58, 0x48, 0x8b, 0x05, 0x2d, 0x9e, 0x86, 0x04]; // rel32 at 7

// Group 19-part1 (Async Compute OFF): verified `"async compute's switch"` at `0x019f4f78`
// (`mov byte [title+0x0a943959], 1 -> 0`). Distinct from `0x043c41db` (`PATCH_SLOT_TLS_WRITER`,
// `mov byte [rax+0x1110], 1`), which Group 19 keeps intact while remapping TLS slot bytes.
const RVA_ASYNC_COMPUTE_FLAG: usize = 0x019f_4f78;
const EXPECT_ASYNC_COMPUTE_ON: &[u8] = &[0xc6, 0x05, 0xda, 0xe9, 0xf4, 0x08, 0x01];
const PATCH_ASYNC_COMPUTE_OFF: &[u8] = &[0xc6, 0x05, 0xda, 0xe9, 0xf4, 0x08, 0x00];

// Group 3 (Stream Pager Budget)
const RVA_XMEM_PAGER_INIT: usize = 0x01e6_c110;
const PRO_XMEM_PAGER_INIT: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x40];
const RVA_STREAM_POOL_BUDGET: usize = 0x09c3_e060;
const RVA_STREAM_CAT_BUDGETS: usize = 0x098d_26e0; // 10 * u64

// Group 17 / Group 5 (Buffer Object lifecycle: `gbuf_create_resource` & `gbuf_release`)
const RVA_GBUF_CREATE: usize = 0x0006_dc20;
const PRO_GBUF_CREATE: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x98, 0x00, 0x00, 0x00];
const RVA_GBUF_RELEASE: usize = 0x04fa_fdb0;
const PRO_GBUF_RELEASE: &[u8] = &[0x56, 0x48, 0x83, 0xec, 0x40, 0x48, 0x8b, 0x41, 0x20];

// P2 Texture Events (`VICTORY_TEXEVENTS=1`): Group-17 `tex_lock` & Group-5 `tex_unlock`
const RVA_TEX_LOCK: usize = 0x0512_1690;
const PRO_TEX_LOCK: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55]; // 6 B, .pdata 0x05121690..0x05121973
const RVA_TEX_UNLOCK: usize = 0x04e8_abe0;
const LEAF_END_TEX_UNLOCK: usize = 0x04e8_ac4c; // pure leaf before 4x 0xCC + .pdata 0x04e8ac50
const PRO_TEX_UNLOCK: &[u8] = &[0x49, 0x89, 0xc8, 0x48, 0x8b, 0x49, 0x10]; // 7 B, stops before `test rcx,rcx; jne +1; ret`

// Group 11 (Descriptor Table Fill: `descriptor_table_fill` & `cctx_descriptor_table_fill_impl`)
// Verified against `game_scarlett_master.exe` `1.0.2.1` and `larp.exe` `0x1400AE5F0`.
const RVA_DESC_FILL_GFX: usize = 0x04d9_efd0;
const RVA_DESC_FILL_CS: usize = 0x04ee_c8e0;
const PRO_DESC_FILL: &[u8] = &[
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54,
    0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x28,
];
const RVA_PERSISTENT_TABLES_1: usize = 0x0765_0d90;
const PERSISTENT_TABLES_1_LEN: usize = 0x7c;
const RVA_PERSISTENT_TABLES_MADE: usize = 0x0765_118c;
const PERSISTENT_TABLE_LAYOUT_AT: usize = 0x08;
const PERSISTENT_TABLE_ADDR_AT: usize = 0x10;

// S0.2 (`VICTORY_LS_SLOTFREE=1`): `desc_view_pool_free(slot)` (verified from
// `larp-game/src/hooks.rs:1709`, RAGE 9 `1.0.2.1` BLAKE3 `b99f876b74d4a77f`).
// Entry: `mov rax, rcx; sub rax, [rip + 0x02636F5E]` (rel32 disp at offset 6).
const RVA_DESC_VIEW_POOL_FREE: usize = 0x04fb_0580;
const PRO_DESC_VIEW_POOL_FREE: &[u8] = &[
    0x48, 0x89, 0xc8, 0x48, 0x2b, 0x05, 0x5e, 0x6f, 0x63, 0x02,
];

// S12 (`VICTORY_LS_PIPELINES=1`): `frame_render_phases_create()` and watchdog
// heartbeat address (verified from `larp-game/src/hooks.rs:1474` and
// `larp-loader/src/hooks.rs:18`, RAGE 9 `1.0.2.1` BLAKE3 `b99f876b74d4a77f`).
// Entry: `push r15; push r14; push rsi; push rdi` (6 B, no RIP-relative).
const RVA_FRAME_RENDER_PHASES_CREATE: usize = 0x01d8_7ef0;
const PRO_FRAME_RENDER_PHASES_CREATE: &[u8] = &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57];
const RVA_WATCHDOG_HEARTBEAT: usize = 0x071b_6338;

// Group 20 `.data` globals (`BT+0x1268..0x1478`)
const G_VIEW_FILL_TABLE: usize = 0x0856_3f08;
const G_RING_ACTIVE_BASES: usize = 0x077a_e310;
const G_RING_STATES: usize = 0x077a_e340;
const G_R2_POOL_BASE: usize = 0x075d_f1b8;
const G_R2_CHUNK_COUNT: usize = 0x075d_f1c8;
const G_R2_CHUNK_SIZE: usize = 0x075d_f1cc;
const G_GPUPOOL48_PTR: usize = 0x08f2_37c8;

// Hook slots + original trampoline pointers
static SLOT_CACHE_WB: HookSlot = HookSlot::new("larp_g20_cache_wb", RVA_CACHE_WB, HookKind::Entry, true);
static SLOT_FLIP: HookSlot = HookSlot::new("larp_g20_frameheap_flip", RVA_FRAMEHEAP_FLIP, HookKind::Entry, true);
static SLOT_ENQ_LISTS: HookSlot = HookSlot::new("larp_g20_enqueue_lists", RVA_ENQUEUE_LISTS, HookKind::Entry, true);
static SLOT_ENQ_BATCH: HookSlot = HookSlot::new("larp_g20_enqueue_batch", RVA_ENQUEUE_BATCH, HookKind::Entry, true);
static SLOT_DISCARD_BATCH: HookSlot = HookSlot::new("larp_g20_discard_batch", RVA_DISCARD_BATCH, HookKind::Entry, true);
static SLOT_GCTX_KICK: HookSlot = HookSlot::new("larp_g20_gctx_kick", RVA_GCTX_KICK, HookKind::Entry, true);
static SLOT_CCTX_KICK: HookSlot = HookSlot::new("larp_g20_cctx_kick_async", RVA_CCTX_KICK_ASYNC, HookKind::Entry, true);
static SLOT_GCTX_END_PHASE: HookSlot = HookSlot::new("larp_g20_gctx_end_phase", RVA_GCTX_END_PHASE, HookKind::Entry, true);
static SLOT_MAT_CREATE: HookSlot = HookSlot::new("larp_g20_mat_cb_create", RVA_MAT_CB_CREATE, HookKind::Entry, true);
static SLOT_MAT_SET_CB: HookSlot = HookSlot::new("larp_g20_mat_set_cb", RVA_MAT_SET_CB, HookKind::Entry, true);
static SLOT_MAT_COPY_PARAM: HookSlot = HookSlot::new("larp_g20_mat_copy_param", RVA_MAT_COPY_PARAM, HookKind::Entry, true);
static SLOT_MAT_SET_TEX: HookSlot = HookSlot::new("larp_g20_mat_set_tex", RVA_MAT_SET_TEX, HookKind::Entry, true);
static SLOT_MAT_REBUILD_TEX: HookSlot = HookSlot::new("larp_g20_mat_rebuild_tex", RVA_MAT_REBUILD_TEX, HookKind::Entry, true);
static SLOT_MAT_BIND: HookSlot = HookSlot::new("larp_g20_mat_bind_inst", RVA_MAT_BIND_INST, HookKind::Entry, true);
static SLOT_REC48: HookSlot = HookSlot::new("larp_g20_gpupool_rec48", RVA_GPUPOOL_REC48, HookKind::Entry, true);
static SLOT_DRAWPACKET: HookSlot = HookSlot::new("larp_g20_drawpacket_build", RVA_DRAWPACKET_BUILD, HookKind::Entry, true);
static SLOT_VIEW_FINISH: HookSlot = HookSlot::new("larp_g20_view_finish_fill", RVA_VIEW_FINISH_FILL, HookKind::Entry, true);

static SLOT_INGAME_TICK: HookSlot = HookSlot::new("larp_g15_ingame_tick", RVA_INGAME_TICK, HookKind::Entry, true);
static SLOT_POST_TOKEN: HookSlot = HookSlot::new("larp_g15_post_frame_token", RVA_POST_FRAME_TOKEN, HookKind::Entry, true);
static SLOT_PAGER_INIT: HookSlot = HookSlot::new("larp_g03_xmem_pager_init", RVA_XMEM_PAGER_INIT, HookKind::Entry, true);
static SLOT_GBUF_CREATE: HookSlot = HookSlot::new("larp_g17_gbuf_create", RVA_GBUF_CREATE, HookKind::Entry, true);
static SLOT_GBUF_RELEASE: HookSlot = HookSlot::new("larp_g05_gbuf_release", RVA_GBUF_RELEASE, HookKind::Entry, true);
static SLOT_TEX_LOCK: HookSlot = HookSlot::new("larp_g17_tex_lock", RVA_TEX_LOCK, HookKind::Entry, true);
static SLOT_TEX_UNLOCK: HookSlot = HookSlot::new("larp_g05_tex_unlock", RVA_TEX_UNLOCK, HookKind::Entry, true);
static SLOT_DESC_FILL_GFX: HookSlot = HookSlot::new("larp_g11_desc_fill_gfx", RVA_DESC_FILL_GFX, HookKind::Entry, true);
static SLOT_DESC_FILL_CS: HookSlot = HookSlot::new("larp_g11_desc_fill_cs", RVA_DESC_FILL_CS, HookKind::Entry, true);
static SLOT_VIEW_POOL_FREE: HookSlot = HookSlot::new("larp_s0_desc_view_pool_free", RVA_DESC_VIEW_POOL_FREE, HookKind::Entry, true);
static SLOT_PHASES_CREATE: HookSlot = HookSlot::new("larp_s12_frame_render_phases_create", RVA_FRAME_RENDER_PHASES_CREATE, HookKind::Entry, true);

static ORIG_CACHE_WB: AtomicUsize = AtomicUsize::new(0);
static ORIG_FLIP: AtomicUsize = AtomicUsize::new(0);
static ORIG_ENQ_LISTS: AtomicUsize = AtomicUsize::new(0);
static ORIG_ENQ_BATCH: AtomicUsize = AtomicUsize::new(0);
static ORIG_DISCARD_BATCH: AtomicUsize = AtomicUsize::new(0);
static ORIG_GCTX_KICK: AtomicUsize = AtomicUsize::new(0);
static ORIG_CCTX_KICK: AtomicUsize = AtomicUsize::new(0);
static ORIG_GCTX_END_PHASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_MAT_CREATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_MAT_SET_CB: AtomicUsize = AtomicUsize::new(0);
static ORIG_MAT_COPY_PARAM: AtomicUsize = AtomicUsize::new(0);
static ORIG_MAT_SET_TEX: AtomicUsize = AtomicUsize::new(0);
static ORIG_MAT_REBUILD_TEX: AtomicUsize = AtomicUsize::new(0);
static ORIG_MAT_BIND: AtomicUsize = AtomicUsize::new(0);
static ORIG_REC48: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAWPACKET: AtomicUsize = AtomicUsize::new(0);
static ORIG_VIEW_FINISH: AtomicUsize = AtomicUsize::new(0);

static ORIG_INGAME_TICK: AtomicUsize = AtomicUsize::new(0);
static ORIG_POST_TOKEN: AtomicUsize = AtomicUsize::new(0);
static ORIG_PAGER_INIT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GBUF_CREATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GBUF_RELEASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_TEX_LOCK: AtomicUsize = AtomicUsize::new(0);
static ORIG_TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static ORIG_DESC_FILL_GFX: AtomicUsize = AtomicUsize::new(0);
static ORIG_DESC_FILL_CS: AtomicUsize = AtomicUsize::new(0);
static ORIG_VIEW_POOL_FREE: AtomicUsize = AtomicUsize::new(0);
static ORIG_PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);

static G20_EMITS: AtomicU64 = AtomicU64::new(0);
static G20_INSTALLED: AtomicBool = AtomicBool::new(false);
static G11_INSTALLED: AtomicBool = AtomicBool::new(false);
static SLOTFREE_INSTALLED: AtomicBool = AtomicBool::new(false);
static PHASES_CREATE_INSTALLED: AtomicBool = AtomicBool::new(false);

pub fn any_requested() -> bool {
    larp_bus::heap_events_on()
        || larp_bus::bufobj_on()
        || larp_bus::texevents_on()
        || larp_bus::reflex_token_on()
        || larp_bus::no_async_compute_on()
        || larp_bus::stream_budget_mb() > 0
        || larp_bus::recording_threads() >= 5
        || larp_bus::table_fill_on()
        || larp_bus::ls_stage_on()
        || larp_bus::ls_slotfree_on()
        || larp_bus::ls_pipelines_on()
        || larp_bus::ls_fixes_on()
}

pub fn g20_installed() -> bool {
    G20_INSTALLED.load(Ordering::Acquire)
}

pub fn g11_installed() -> bool {
    G11_INSTALLED.load(Ordering::Acquire)
}

#[inline]
fn emit(addr: usize, len: usize, kind: u8) {
    if len == 0 || !valid_ptr(addr) {
        return;
    }
    G20_EMITS.fetch_add(1, Ordering::Relaxed);
    larp_bus::note_g20_emit(kind, len);
    larp_bus::notify_buf_write(addr, len, kind);
}

// ---------------------------------------------------------------------------
// Group 20 Shared State: Region-2 Chunk Tail Table, Ring 1-3 Cursors, TLS Kick
// ---------------------------------------------------------------------------

struct R2Pool {
    base: usize,
    count: usize,
    chunk_sz: usize,
    tails: Box<[AtomicUsize]>,
}

static R2_POOL: OnceLock<R2Pool> = OnceLock::new();

fn r2_pool() -> Option<&'static R2Pool> {
    if let Some(p) = R2_POOL.get() {
        return Some(p);
    }
    let img = IMAGE_BASE.load(Ordering::Acquire);
    if img == 0 {
        return None;
    }
    // SAFETY: verified writable `.data` globals in `game_scarlett_master.exe` `1.0.2.1`.
    let (raw_b8, raw_38, count, chunk_sz) = unsafe {
        (
            rd_usize(img + G_R2_POOL_BASE),
            rd_usize(img + 0x075d_f138),
            rd_u32(img + G_R2_CHUNK_COUNT) as usize,
            rd_u32(img + G_R2_CHUNK_SIZE) as usize,
        )
    };
    let base = if valid_ptr(raw_b8) { raw_b8 } else { raw_38 };
    static R2_LOGGED: AtomicBool = AtomicBool::new(false);
    if !R2_LOGGED.swap(true, Ordering::AcqRel) {
        tracing::info!(
            "[NIGHT:FED_R2] g_b8={raw_b8:#x} g_reg2={raw_38:#x} chosen={base:#x} count={count} chunk_sz={chunk_sz:#x}"
        );
    }
    if !valid_ptr(base) || count == 0 || chunk_sz == 0 || count > 65536 {
        return None;
    }
    let pool = R2_POOL.get_or_init(|| {
        let tails: Vec<AtomicUsize> = (0..count).map(|_| AtomicUsize::new(0)).collect();
        R2Pool { base, count, chunk_sz, tails: tails.into_boxed_slice() }
    });
    Some(pool)
}

#[inline]
fn r2_chunk_index(pool: &R2Pool, chunk_va: usize) -> Option<usize> {
    if chunk_va < pool.base {
        return None;
    }
    let diff = chunk_va - pool.base;
    if !diff.is_multiple_of(pool.chunk_sz) {
        return None;
    }
    let idx = diff / pool.chunk_sz;
    (idx < pool.count).then_some(idx)
}

#[derive(Clone, Copy, Default)]
struct KickTls {
    active: bool,
    mode: u8,
    ctx: usize,
    chunk_obj: usize,
    chunk_va: usize,
    cur: usize,
    off: usize,
}

thread_local! {
    static KICK_TLS: Cell<KickTls> = const {
        Cell::new(KickTls {
            active: false,
            mode: 0,
            ctx: 0,
            chunk_obj: 0,
            chunk_va: 0,
            cur: 0,
            off: 0,
        })
    };
}

/// Mirrors `unk_140DB06C0` in `sub_1400E44C0`: remembers `(last_chunk_va, last_cur)` per `ctx`
/// so chunk switches between kicks still flush any un-emitted tail with `kind = 4`.
static CTX_PREV_CHUNK: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

unsafe fn update_ctx_prev_chunk(ctx: usize, chunk_va: usize, cur: usize) -> Option<(usize, usize)> {
    let mut map = CTX_PREV_CHUNK.lock().unwrap_or_else(|e| e.into_inner());
    for entry in map.iter_mut() {
        if entry.0 == ctx {
            let prev = (entry.1, entry.2);
            entry.1 = chunk_va;
            entry.2 = cur;
            return Some(prev);
        }
    }
    if map.len() < 256 {
        map.push((ctx, chunk_va, cur));
    }
    None
}

/// Shared Region-2 tail emitter (`sub_1400E5D30`), safe to call from both Group-20 kicks and
/// `fed_heap_hooks::mark_arena_active_chunk` because `R2_POOL.tails[idx]` deduplicates ranges.
pub(crate) unsafe fn emit_active_ctx_tail(ctx: usize) -> Option<(usize, usize, usize, usize)> {
    unsafe { emit_ctx_tail(ctx) }
}

/// Mirrors `sub_1400E5D30` (`g20_helper_emit_ctx_tail`): emits `[cur, prev_end)` for an active
/// Region-2 chunk attached to graphics/compute context `ctx` (`+0x88` chunk, `+0x90` cur, `+0x98` off).
unsafe fn emit_ctx_tail(ctx: usize) -> Option<(usize, usize, usize, usize)> {
    if crate::fed_heap_hooks::zero_watch_enabled()
        && crate::fed_heap_hooks::reg2_watch_owns_buffer()
    {
        return None;
    }
    if !valid_ptr(ctx) {
        return None;
    }
    let chunk_obj = unsafe { rd_usize(ctx + 0x88) };
    if !valid_ptr(chunk_obj) {
        return None;
    }
    let chunk_va = unsafe { rd_usize(chunk_obj + 0x10) };
    let cur = unsafe { rd_usize(ctx + 0x90) };
    let off = unsafe { rd_u32(ctx + 0x98) as usize };
    let pool = r2_pool()?;
    if !valid_ptr(chunk_va) || cur < chunk_va || cur > chunk_va.saturating_add(pool.chunk_sz) {
        return None;
    }
    let chunk_end = chunk_va + pool.chunk_sz;
    let prev = if let Some(idx) = r2_chunk_index(pool, chunk_va) {
        let p = pool.tails[idx].swap(cur, Ordering::AcqRel);
        if p >= cur && p <= chunk_end { p } else { chunk_end }
    } else {
        chunk_end
    };
    if prev > cur {
        emit(cur, prev - cur, 3);
    }
    Some((chunk_obj, chunk_va, cur, off))
}

unsafe fn emit_chunk_chain_primary(list_head: usize, seen_vas: Option<&mut Vec<usize>>) {
    let mut seen = seen_vas;
    let pool = r2_pool();
    let img = IMAGE_BASE.load(Ordering::Acquire);
    let fallback_sz = if let Some(p) = pool {
        p.chunk_sz
    } else if img != 0 {
        unsafe { rd_u32(img + G_R2_CHUNK_SIZE) as usize }
    } else {
        0
    };
    if fallback_sz == 0 {
        return;
    }
    let max_chunks = pool.map_or(0x10000, |p| p.count);
    let mut node = list_head;
    let mut list_n = 0usize;
    let mut chunk_n = 0usize;
    while valid_ptr(node) && list_n < 0x10000 {
        let mut c = unsafe { rd_usize(node + 0x68) };
        while valid_ptr(c) {
            chunk_n += 1;
            if chunk_n > max_chunks {
                return;
            }
            let va = unsafe { rd_usize(c + 0x10) };
            if let Some(ref mut v) = seen {
                v.push(va);
            }
            if valid_ptr(va) {
                let end = if let Some(p) = pool {
                    let full_end = va + p.chunk_sz;
                    if let Some(idx) = r2_chunk_index(p, va) {
                        let prev = p.tails[idx].swap(0, Ordering::AcqRel);
                        if prev >= va && prev <= full_end { prev } else { full_end }
                    } else {
                        full_end
                    }
                } else {
                    va + fallback_sz
                };
                if end > va {
                    emit(va, end - va, 2);
                }
            }
            c = unsafe { rd_usize(c + 0x38) };
        }
        list_n += 1;
        node = unsafe { rd_usize(node + 0x70) };
    }
}

unsafe fn emit_chunk_chain_secondary(list_head: usize, seen: &[usize], skip_va: usize) {
    let pool = r2_pool();
    let img = IMAGE_BASE.load(Ordering::Acquire);
    let chunk_sz = if let Some(p) = pool {
        p.chunk_sz
    } else if img != 0 {
        unsafe { rd_u32(img + G_R2_CHUNK_SIZE) as usize }
    } else {
        0
    };
    if chunk_sz == 0 {
        return;
    }
    let max_chunks = pool.map_or(0x10000, |p| p.count);
    let mut node = list_head;
    let mut list_n = 0usize;
    let mut chunk_n = 0usize;
    while valid_ptr(node) && list_n < 0x10000 {
        let mut c = unsafe { rd_usize(node + 0x60) };
        while valid_ptr(c) {
            chunk_n += 1;
            if chunk_n > max_chunks {
                return;
            }
            let va = unsafe { rd_usize(c + 0x10) };
            if valid_ptr(va) && va != skip_va && !seen.contains(&va) {
                emit(va, chunk_sz, 4);
            }
            c = unsafe { rd_usize(c + 0x30) };
        }
        list_n += 1;
        node = unsafe { rd_usize(node + 0x70) };
    }
}

// ---------------------------------------------------------------------------
// Group 20 Wrapper Detours (17 exact hooks)
// ---------------------------------------------------------------------------

type Fn2 = unsafe extern "C" fn(usize, usize) -> usize;
type Fn4 = unsafe extern "C" fn(usize, usize, usize, usize) -> usize;
type Fn6 = unsafe extern "C" fn(usize, usize, usize, usize, usize, usize) -> usize;

unsafe extern "C" fn wrap_cache_wb(ptr: usize, len: usize) -> usize {
    if len != 0 && valid_ptr(ptr) {
        let img = IMAGE_BASE.load(Ordering::Acquire);
        let skip_g390 = if img != 0 && crate::fed_heap_hooks::g390_watch_owns_buffer() {
            let g390_ptr = unsafe { rd_usize(img + 0x077a_e390) };
            let g390_sz = unsafe { rd_usize(img + 0x077a_e398) };
            g390_ptr != 0 && ptr == g390_ptr && len == g390_sz
        } else {
            false
        };
        if !skip_g390 {
            let mut matched_ring = false;
            if img != 0 {
                for r in 0usize..6 {
                    let active_base = unsafe { rd_usize(img + G_RING_ACTIVE_BASES + r * 8) };
                    if active_base != 0 && active_base == ptr {
                        matched_ring = true;
                        // Claim delta under unified `HARVEST_STATE`, then emit OUTSIDE the lock
                        // so `HARVEST_STATE` and `fed.state` never nest.
                        if let Some((emit_lo, emit_len)) =
                            crate::fed_heap_hooks::claim_ring_bottom_span(r, ptr, len)
                        {
                            emit(emit_lo, emit_len, 0);
                        }
                        break;
                    }
                }
            }
            if !matched_ring {
                emit(ptr, len, 0);
            }
        }
    }
    let orig: Fn2 = unsafe { std::mem::transmute(ORIG_CACHE_WB.load(Ordering::Acquire)) };
    unsafe { orig(ptr, len) }
}

unsafe extern "C" fn wrap_frameheap_flip(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let img = IMAGE_BASE.load(Ordering::Acquire);
    if img != 0 {
        for r in 0usize..6 {
            let active_base = unsafe { rd_usize(img + G_RING_ACTIVE_BASES + r * 8) };
            let state = unsafe { rd_usize(img + G_RING_STATES + r * 8) } as u64;
            let bottom = (state & 0xFFFF_FFFF) as usize;
            let top = (state >> 32) as usize;
            let cap = unsafe { rd_u32(img + 0x077a_e260 + r * 4) as usize };
            if valid_ptr(active_base) && cap > 0 {
                // Claim only un-emitted deltas under unified `HARVEST_STATE` and mark `flipped_base`
                // so `harvest_rings_and_48b_pools` will not re-emit the retiring bank.
                let (b_span, t_span) = crate::fed_heap_hooks::claim_ring_flip_spans(
                    r,
                    active_base,
                    bottom,
                    top,
                    cap,
                );
                if let Some((addr, len)) = b_span {
                    emit(addr, len, 1);
                }
                if let Some((addr, len)) = t_span {
                    emit(addr, len, 1);
                }
                if r == 1 {
                    crate::fed_heap_hooks::note_ring1_pre_flip(active_base);
                }
            }
        }
    }
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_FLIP.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2, a3, a4) }
}

unsafe extern "C" fn wrap_gctx_kick(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    crate::fed_heap_hooks::register_ctx_arena(a1);
    let snap = unsafe { emit_ctx_tail(a1) };
    let tls = match snap {
        Some((chunk_obj, chunk_va, cur, off)) => KickTls {
            active: true,
            mode: 3,
            ctx: a1,
            chunk_obj,
            chunk_va,
            cur,
            off,
        },
        None => KickTls { active: true, mode: 3, ctx: a1, ..KickTls::default() },
    };
    let prev = KICK_TLS.with(|t| t.replace(tls));
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_GCTX_KICK.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    KICK_TLS.with(|t| t.set(prev));
    ret
}

unsafe extern "C" fn wrap_gctx_end_phase(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_GCTX_END_PHASE.load(Ordering::Acquire)) };
    if valid_ptr(a1) && unsafe { rd_u8(a1 + 0x0c) } == 1 {
        let ctx = a1 + 0x12780;
        crate::fed_heap_hooks::register_ctx_arena(ctx);
        let snap = unsafe { emit_ctx_tail(ctx) };
        let tls = match snap {
            Some((chunk_obj, chunk_va, cur, off)) => KickTls {
                active: true,
                mode: 4,
                ctx,
                chunk_obj,
                chunk_va,
                cur,
                off,
            },
            None => KickTls { active: true, mode: 4, ctx, ..KickTls::default() },
        };
        let prev = KICK_TLS.with(|t| t.replace(tls));
        let ret = unsafe { orig(a1, a2, a3, a4) };
        KICK_TLS.with(|t| t.set(prev));
        return ret;
    }
    unsafe { orig(a1, a2, a3, a4) }
}

unsafe extern "C" fn wrap_cctx_kick_async(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    crate::fed_heap_hooks::register_ctx_arena(a1);
    let before = unsafe { emit_ctx_tail(a1) };
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_CCTX_KICK.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    if let Some((chunk_obj, chunk_va, prev_cur, prev_off)) = before
        && valid_ptr(a1)
    {
        let cur_chunk = unsafe { rd_usize(a1 + 0x88) };
        let new_cur = unsafe { rd_usize(a1 + 0x90) };
        let rem = (prev_cur % 0x80).min(prev_off);
        if cur_chunk == chunk_obj && prev_cur.saturating_sub(rem) > new_cur && new_cur >= chunk_va {
            emit(new_cur, prev_cur - new_cur, 3);
            if let Some(pool) = r2_pool()
                && let Some(idx) = r2_chunk_index(pool, chunk_va)
            {
                pool.tails[idx].store(new_cur, Ordering::Release);
            }
        }
    }
    ret
}

unsafe extern "C" fn wrap_enqueue_lists(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let tls = KICK_TLS.with(|t| t.replace(KickTls::default()));
    let mut skip_va = 0usize;
    let mut changed_old_tail: Option<(usize, usize)> = None;
    if tls.active {
        if let Some((_, cur_va, cur_pos, _)) = unsafe { emit_ctx_tail(tls.ctx) } {
            skip_va = cur_va;
            if let Some((old_va, old_cur)) = unsafe { update_ctx_prev_chunk(tls.ctx, cur_va, cur_pos) }
                && old_va != cur_va
                && valid_ptr(old_va)
            {
                changed_old_tail = Some((old_va, old_cur));
            }
        } else if valid_ptr(tls.chunk_va) {
            // Context was already retired by `GfxFlushCmd`/`0x144da9e70` before `enqueue_lists`;
            // preserve pre-kick `chunk_va` as `skip_va` so secondary chain does not re-emit it blind.
            skip_va = tls.chunk_va;
        }
    }
    if valid_ptr(a1) {
        let head = unsafe { rd_usize(a1 + 0x58) };
        if valid_ptr(head) {
            let mut seen = Vec::with_capacity(16);
            unsafe { emit_chunk_chain_primary(head, Some(&mut seen)) };
            unsafe { emit_chunk_chain_secondary(head, &seen, skip_va) };
        }
    }
    if let Some((old_va, old_cur)) = changed_old_tail
        && let Some(pool) = r2_pool()
        && let Some(idx) = r2_chunk_index(pool, old_va)
    {
        let tail = pool.tails[idx].load(Ordering::Acquire);
        if tail == old_cur && old_cur > old_va {
            emit(old_va, old_cur - old_va, 4);
            pool.tails[idx].store(0, Ordering::Release);
        }
    }
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_ENQ_LISTS.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2, a3, a4) }
}

unsafe extern "C" fn wrap_enqueue_batch(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    if valid_ptr(a2) {
        let head = unsafe { rd_usize(a2 + 0x58) };
        if valid_ptr(head) {
            unsafe { emit_chunk_chain_primary(head, None) };
        }
    }
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_ENQ_BATCH.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2, a3, a4) }
}

unsafe extern "C" fn wrap_discard_batch(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    if valid_ptr(a2)
        && let Some(pool) = r2_pool()
    {
        let mut node = unsafe { rd_usize(a2 + 0x58) };
        let mut list_n = 0usize;
        let mut chunk_n = 0usize;
        while valid_ptr(node) && list_n < 0x10000 {
            let mut c = unsafe { rd_usize(node + 0x68) };
            while valid_ptr(c) {
                chunk_n += 1;
                if chunk_n > pool.count {
                    break;
                }
                let va = unsafe { rd_usize(c + 0x10) };
                if let Some(idx) = r2_chunk_index(pool, va) {
                    pool.tails[idx].store(0, Ordering::Release);
                }
                c = unsafe { rd_usize(c + 0x38) };
            }
            list_n += 1;
            node = unsafe { rd_usize(node + 0x70) };
        }
    }
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_DISCARD_BATCH.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2, a3, a4) }
}

unsafe fn emit_mat_cb_slot(hdr: usize, insts: usize, cb_idx: usize) {
    let sizes = unsafe { rd_usize(hdr + 0x18) };
    if !valid_ptr(sizes) {
        return;
    }
    let sz = unsafe { rd_u16(sizes + cb_idx * 2) as usize };
    if sz == 0 {
        return;
    }
    let va = unsafe { rd_usize(insts + cb_idx * 0x10) };
    emit(va, sz, 5);
}

unsafe fn emit_mat_tex_slot(hdr: usize, insts: usize, n_cb: usize, n_tex: usize) {
    let _ = hdr;
    if n_tex == 0 {
        return;
    }
    let va = unsafe { rd_usize(insts + n_cb * 0x10) };
    emit(va, n_tex * 4, 5);
}

unsafe extern "C" fn wrap_mat_cb_create(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_MAT_CREATE.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    if valid_ptr(a1) {
        let v6 = unsafe { rd_usize(a1) };
        let insts = unsafe { rd_usize(a1 + 0x30) };
        if valid_ptr(v6) && valid_ptr(insts) {
            let hdr = unsafe { rd_usize(v6) };
            if valid_ptr(hdr) {
                let n_cb = unsafe { rd_u8(hdr) as usize };
                let n_tex = unsafe { rd_u8(v6 + 0xcfd) as usize };
                for i in 0..n_cb {
                    unsafe { emit_mat_cb_slot(hdr, insts, i) };
                }
                unsafe { emit_mat_tex_slot(hdr, insts, n_cb, n_tex) };
            }
        }
    }
    ret
}

unsafe extern "C" fn wrap_mat_set_cb(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_MAT_SET_CB.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    let idx_1 = (a2 & 0xff) as usize;
    if idx_1 != 0 && valid_ptr(a1) {
        let v6 = unsafe { rd_usize(a1) };
        let insts = unsafe { rd_usize(a1 + 0x30) };
        if valid_ptr(v6) && valid_ptr(insts) {
            let hdr = unsafe { rd_usize(v6) };
            if valid_ptr(hdr) {
                let params = unsafe { rd_usize(hdr + 0x50) };
                if valid_ptr(params) {
                    let cb_i = unsafe { rd_u16(params + (idx_1 - 1) * 0x10 + 0x8) as usize };
                    let n_cb = unsafe { rd_u8(hdr) as usize };
                    if cb_i < n_cb {
                        unsafe { emit_mat_cb_slot(hdr, insts, cb_i) };
                    }
                }
            }
        }
    }
    ret
}

unsafe extern "C" fn wrap_mat_copy_param(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_MAT_COPY_PARAM.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    let idx_1 = (a2 & 0xff) as usize;
    if idx_1 != 0 && valid_ptr(a1) {
        let v6 = unsafe { rd_usize(a1) };
        let insts = unsafe { rd_usize(a1 + 0x30) };
        if valid_ptr(v6) && valid_ptr(insts) {
            let hdr = unsafe { rd_usize(v6) };
            if valid_ptr(hdr) {
                let params = unsafe { rd_usize(hdr + 0x50) };
                if valid_ptr(params) {
                    let p_entry = params + (idx_1 - 1) * 0x10;
                    if unsafe { rd_u8(p_entry + 0xc) } == 3 {
                        let cb_i = unsafe { rd_u16(p_entry + 0x8) as usize };
                        let n_cb = unsafe { rd_u8(hdr) as usize };
                        if cb_i < n_cb {
                            unsafe { emit_mat_cb_slot(hdr, insts, cb_i) };
                        }
                    }
                }
            }
        }
    }
    ret
}

unsafe extern "C" fn wrap_mat_set_tex(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_MAT_SET_TEX.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    if valid_ptr(a1) {
        let v6 = unsafe { rd_usize(a1) };
        let insts = unsafe { rd_usize(a1 + 0x30) };
        if valid_ptr(v6) && valid_ptr(insts) {
            let hdr = unsafe { rd_usize(v6) };
            if valid_ptr(hdr) {
                let n_cb = unsafe { rd_u8(hdr) as usize };
                let n_tex = unsafe { rd_u8(v6 + 0xcfd) as usize };
                unsafe { emit_mat_tex_slot(hdr, insts, n_cb, n_tex) };
            }
        }
    }
    ret
}

unsafe extern "C" fn wrap_mat_rebuild_tex(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_MAT_REBUILD_TEX.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    if valid_ptr(a1) {
        let v6 = unsafe { rd_usize(a1) };
        let insts = unsafe { rd_usize(a1 + 0x30) };
        if valid_ptr(v6) && valid_ptr(insts) {
            let hdr = unsafe { rd_usize(v6) };
            if valid_ptr(hdr) {
                let n_cb = unsafe { rd_u8(hdr) as usize };
                let n_tex = unsafe { rd_u8(v6 + 0xcfd) as usize };
                unsafe { emit_mat_tex_slot(hdr, insts, n_cb, n_tex) };
            }
        }
    }
    ret
}

unsafe extern "C" fn wrap_mat_bind_inst(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    if valid_ptr(a1) && valid_ptr(a3) {
        let v6 = unsafe { rd_usize(a1) };
        let insts = unsafe { rd_usize(a1 + 0x30) };
        if valid_ptr(v6) && valid_ptr(insts) {
            let hdr = unsafe { rd_usize(v6) };
            if valid_ptr(hdr) {
                let n_cb = unsafe { rd_u8(hdr) as usize };
                let n_tex = unsafe { rd_u8(v6 + 0xcfd) as usize };
                let f0 = unsafe { rd_u8(a3) };
                let f1 = unsafe { rd_u8(a3 + 1) };
                if (f1 | (0xff ^ f0)) != 0
                    && n_tex != 0
                    && unsafe { rd_usize(insts + n_cb * 0x10 + 0x8) } == 0
                {
                    unsafe { emit_mat_tex_slot(hdr, insts, n_cb, n_tex) };
                }
                let list_off = unsafe { rd_u8(a3 + 2) as usize };
                let cb_list_ptr = a3 + 3 + list_off;
                let cb_count = unsafe { rd_u8(cb_list_ptr) as usize };
                for i in 0..cb_count {
                    let cb_i = unsafe { rd_u8(cb_list_ptr + 1 + i) as usize };
                    if cb_i < n_cb && unsafe { rd_usize(insts + cb_i * 0x10 + 0x8) } == 0 {
                        unsafe { emit_mat_cb_slot(hdr, insts, cb_i) };
                    }
                }
            }
        }
    }
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_MAT_BIND.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2, a3, a4) }
}

unsafe extern "C" fn wrap_gpupool_rec48(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let pre = if valid_ptr(a1) { unsafe { rd_i64(a1 + 0x10) } } else { 0 };
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_REC48.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    if pre < 0 {
        let img = IMAGE_BASE.load(Ordering::Acquire);
        if img != 0 {
            let pool = unsafe { rd_usize(img + G_GPUPOOL48_PTR) };
            if valid_ptr(pool) {
                let base = unsafe { rd_usize(pool + 0x10) };
                let stride = unsafe { rd_u32(pool + 0x20) as usize };
                if valid_ptr(base) && stride != 0 {
                    let idx = ret & 0x3f_ffff;
                    emit(base.saturating_add(idx.saturating_mul(stride)), 0x30, 6);
                }
            }
        }
    }
    ret
}

unsafe extern "C" fn wrap_drawpacket_build(
    a1: usize,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
) -> usize {
    let orig: Fn6 = unsafe { std::mem::transmute(ORIG_DRAWPACKET.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4, a5, a6) };
    if valid_ptr(a1) {
        let va = unsafe { rd_usize(a1 + 0x60) };
        emit(va, 0x5c, 0);
    }
    ret
}

unsafe extern "C" fn wrap_view_finish_fill(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_VIEW_FINISH.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    let img = IMAGE_BASE.load(Ordering::Acquire);
    if !valid_ptr(a1) || img == 0 {
        return ret;
    }
    let slot = unsafe { rd_i32(a1 + 0x184) };
    if slot < 0 || slot > 0x400 {
        return ret;
    }
    let entry = img + G_VIEW_FILL_TABLE + (slot as usize) * 0x10;
    let count = (unsafe { rd_u32(entry + 4) } as usize).min(0x10000);
    let arr = unsafe { rd_usize(entry + 8) };
    if count == 0 || !valid_ptr(arr) {
        return ret;
    }
    let mut prev_obj = 0usize;
    let mut prev_item = 0usize;
    for i in 0..count {
        let obj = unsafe { rd_usize(arr + i * 0x18 + 8) };
        if !valid_ptr(obj) || obj == prev_obj {
            continue;
        }
        prev_obj = obj;
        if (unsafe { rd_u8(obj + 0x33c) } & 4) != 0 {
            continue;
        }
        let sub_n = (unsafe { rd_u32(obj + 0x2b0) } as usize).min(0x17);
        for s in 0..sub_n {
            let item = unsafe { rd_usize(obj + 0x160 + s * 8) };
            if !valid_ptr(item) {
                continue;
            }
            let tag = unsafe { rd_u32(item + 0xa0) };
            if (tag >> 0x19) == (slot as u32) && ((tag >> 0x17) & 3) == 0 {
                if item != prev_item {
                    prev_item = item;
                    let desc = unsafe { rd_usize(item + 0x60) };
                    if valid_ptr(desc) {
                        let bytes = (unsafe { rd_u32(desc + 0x20) } as usize).saturating_mul(4);
                        if bytes != 0 {
                            for k in 0..4usize {
                                let va = unsafe { rd_usize(item + 0x28 + k * 8) };
                                emit(va, bytes, 7);
                            }
                        }
                    }
                }
                break;
            }
        }
    }
    ret
}

// ---------------------------------------------------------------------------
// Group 15: NVIDIA Reflex Simulation Markers + Frame Token
// ---------------------------------------------------------------------------

unsafe extern "C" fn wrap_ingame_tick(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    larp_bus::notify_reflex_sim_start();
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_INGAME_TICK.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    larp_bus::notify_reflex_sim_end();
    ret
}

unsafe extern "C" fn wrap_post_frame_token(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    larp_bus::notify_reflex_post_token(a1 as u64);
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_POST_TOKEN.load(Ordering::Acquire)) };
    unsafe { orig(a1, a2, a3, a4) }
}

// ---------------------------------------------------------------------------
// Group 3: Stream Pager Pool Budget Cap (`VICTORY_LARP_STREAM_BUDGET_MB`)
// ---------------------------------------------------------------------------

unsafe fn apply_stream_budget_if_ready() {
    if larp_bus::stream_budget_applied() {
        return;
    }
    let req_mb = larp_bus::stream_budget_mb();
    if req_mb == 0 {
        return;
    }
    let img = IMAGE_BASE.load(Ordering::Acquire);
    if img == 0 {
        return;
    }
    let req_bytes = ((u64::from(req_mb)) << 20) & !0xFFFFu64;
    if req_bytes == 0 {
        return;
    }
    let pool_ptr = (img + RVA_STREAM_POOL_BUDGET) as *mut u64;
    let old_pool = unsafe { *pool_ptr };
    if old_pool == 0 || req_bytes >= old_pool {
        return;
    }
    let cats_ptr = (img + RVA_STREAM_CAT_BUDGETS) as *mut u64;
    let mut old_sum = 0u64;
    let mut new_sum = 0u64;
    for i in 0..10usize {
        let old_c = unsafe { *cats_ptr.add(i) };
        let new_c = (((u128::from(old_c) * u128::from(req_bytes)) / u128::from(old_pool)) as u64) & !0xFFFFu64;
        unsafe { *cats_ptr.add(i) = new_c };
        old_sum = old_sum.saturating_add(old_c);
        new_sum = new_sum.saturating_add(new_c);
    }
    unsafe { *pool_ptr = req_bytes };
    larp_bus::set_stream_budget_applied();
    tracing::info!(
        old_mb = old_pool >> 20,
        new_mb = req_bytes >> 20,
        old_cats_mb = old_sum >> 20,
        new_cats_mb = new_sum >> 20,
        "VICTORY_LARP_STREAM_BUDGET_MB: scaled engine pool + 10 category budgets"
    );
}

unsafe extern "C" fn wrap_xmem_pager_init(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    unsafe { apply_stream_budget_if_ready() };
    let req_mb = larp_bus::stream_budget_mb();
    let eff_a1 = if req_mb > 0 {
        let req_bytes = ((u64::from(req_mb)) << 20) & !0xFFFFu64;
        if req_bytes > 0 && (a1 as u64) > req_bytes {
            req_bytes as usize
        } else {
            a1
        }
    } else {
        a1
    };
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_PAGER_INIT.load(Ordering::Acquire)) };
    let ret = unsafe { orig(eff_a1, a2, a3, a4) };
    unsafe { apply_stream_budget_if_ready() };
    ret
}

// ---------------------------------------------------------------------------
// Group 17 / Group 5: Buffer Object Lifecycle (`gbuf_create_resource`, `gbuf_release`)
// ---------------------------------------------------------------------------

type Fn1 = unsafe extern "C" fn(usize) -> usize;

#[inline]
fn is_gbuf_gpu_owned_no_cpu_read(flags_0e: u16, flags_10: u16, no_ext_backing: bool) -> bool {
    // Exact IDA condition from `larp.exe` (`0001400c7fb0_g17_cb_gbuf_create.c` L19 +
    // `0001402f0af0_sub.c` L126 & L326):
    // - `a2 == null || a2[2] == 0` (no caller-supplied external backing RAM)
    // - `(flags_10 & 0x0006) == 0x0004` (bit 2 = GPU-owned AND bit 1 == 0 = NOT CPU-readable)
    // - `(flags_10 & 0x1f80) != 0x0980` and `flags_0e != 260|264` (not staging/readback)
    no_ext_backing
        && (flags_10 & 0x0006) == 0x0004
        && (flags_10 & 0x1f80) != 0x0980
        && flags_0e != 260
        && flags_0e != 264
}

unsafe extern "C" fn wrap_gbuf_create(a1: usize, a2: usize) -> usize {
    let no_ext_backing = !valid_ptr(a2) || unsafe { rd_usize(a2 + 0x10) } == 0;
    let orig: Fn2 = unsafe { std::mem::transmute(ORIG_GBUF_CREATE.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2) };
    if (ret & 0xff) != 0 && valid_ptr(a1) {
        let va = unsafe { rd_usize(a1 + 0x18) } as u64;
        let count = unsafe { rd_u32(a1 + 0x08) } as u64;
        let stride = (unsafe { rd_u16(a1 + 0x0c) } & 0x0fff) as u64;
        let byte_len = count.saturating_mul(stride);
        let post_0e = unsafe { rd_u16(a1 + 0x0e) };
        let post_10 = unsafe { rd_u16(a1 + 0x10) };
        let is_readback = !is_gbuf_gpu_owned_no_cpu_read(post_0e, post_10, no_ext_backing);
        if va != 0 && byte_len != 0 {
            larp_bus::register_gbuf(va, byte_len, is_readback);
        }
    }
    ret
}

unsafe extern "C" fn wrap_gbuf_release(a1: usize) -> usize {
    if valid_ptr(a1) {
        let va = unsafe { rd_usize(a1 + 0x18) } as u64;
        if va != 0 {
            larp_bus::unregister_gbuf(va);
            larp_bus::notify_buf_release(va as usize, 0);
        }
    }
    let orig: Fn1 = unsafe { std::mem::transmute(ORIG_GBUF_RELEASE.load(Ordering::Acquire)) };
    unsafe { orig(a1) }
}

// ---------------------------------------------------------------------------
// P2 Texture Events: Group-17 `tex_lock` & Group-5 `tex_unlock`
// ---------------------------------------------------------------------------

unsafe fn decode_lock_info(lock_info: usize) -> Option<larp_bus::TexLockEvent> {
    if !valid_ptr(lock_info) {
        return None;
    }
    let locked_ptr = unsafe { rd_usize(lock_info + 0x00) };
    let row_pitch = unsafe { rd_u32(lock_info + 0x08) };
    let slice_pitch = unsafe { rd_u32(lock_info + 0x0c) };
    let resource = unsafe { rd_usize(lock_info + 0x10) };
    let locked_len = unsafe { rd_u32(lock_info + 0x18) };
    let range_begin = unsafe { rd_usize(lock_info + 0x20) } as u64;
    let range_end = unsafe { rd_usize(lock_info + 0x28) } as u64;
    let gbuf = unsafe { rd_usize(lock_info + 0x30) };
    let subresource = unsafe { rd_u32(lock_info + 0x38) };
    let lock_mode = unsafe { rd_u8(lock_info + 0x3c) };
    let (is_texture_lock, gbuf_va) = if valid_ptr(gbuf) {
        let flags_10 = unsafe { rd_u16(gbuf + 0x10) };
        let va = unsafe { rd_usize(gbuf + 0x18) };
        ((flags_10 & 0x1f80) == 0x0980, va)
    } else {
        (false, 0)
    };
    Some(larp_bus::TexLockEvent {
        resource,
        locked_ptr,
        locked_len,
        row_pitch,
        slice_pitch,
        range_begin,
        range_end,
        gbuf,
        gbuf_va,
        subresource,
        lock_mode,
        is_texture_lock,
    })
}

unsafe extern "C" fn wrap_tex_lock(lock_info: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_TEX_LOCK.load(Ordering::Acquire)) };
    let ret = unsafe { orig(lock_info, a2, a3, a4) };
    larp_bus::note_tex_lock_call();
    if let Some(ev) = unsafe { decode_lock_info(lock_info) } {
        larp_bus::notify_tex_lock_done(&ev);
    }
    ret
}

unsafe extern "C" fn wrap_tex_unlock(lock_info: usize) -> usize {
    let orig: Fn1 = unsafe { std::mem::transmute(ORIG_TEX_UNLOCK.load(Ordering::Acquire)) };
    if let Some(ev) = unsafe { decode_lock_info(lock_info) } {
        let has_map = ev.resource != 0;
        larp_bus::note_tex_unlock_call(has_map);
        if has_map {
            let _guard = larp_bus::enter_tex_unlock_mode(ev.lock_mode);
            return unsafe { orig(lock_info) };
        }
        // When `LockInfo+0x10 == NULL`, `orig_tex_unlock` returns immediately at 0x144E8ABEC
        // without calling `ID3D12Resource::Unmap`. Notify `victory-gpu` so any event-managed
        // texture matching the unlocked VA still receives its dirty event.
        if ev.lock_mode == larp_bus::TEX_LOCK_MODE_WRITE && ev.is_texture_lock {
            larp_bus::notify_tex_unlock_pre(&ev);
        }
        return unsafe { orig(lock_info) };
    }
    larp_bus::note_tex_unlock_call(false);
    unsafe { orig(lock_info) }
}

// ---------------------------------------------------------------------------
// Group 11: Descriptor Table Fill (`descriptor_table_fill`, `cctx_descriptor_table_fill_impl`)
// ---------------------------------------------------------------------------

/// Post-fill notification helper; exposed so any future chained hook at `0x04d9efd0` / `0x04eec8e0`
/// can invoke the same Group 11 bus delivery without double-hooking.
#[inline]
pub(crate) fn on_desc_fill_post(table_handle: usize, layout_ptr: usize) {
    if table_handle != 0 && valid_ptr(layout_ptr) {
        larp_bus::notify_table_fill(table_handle as u64, layout_ptr as u64);
    }
}

/// Detour for `descriptor_table_fill` (`0x04d9efd0`):
/// `rcx = &gctx[+0x12780]`, `rdx = *const TableFillLayout`, `r8 = dest_table_handle`.
unsafe extern "C" fn wrap_desc_fill_gfx(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_DESC_FILL_GFX.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    on_desc_fill_post(a3, a2);
    ret
}

/// Detour for `cctx_descriptor_table_fill_impl` (`0x04eec8e0`):
/// `rcx = &cctx[+0x12300]`, `rdx = *const TableFillLayout`, `r8 = dest_table_handle`.
unsafe extern "C" fn wrap_desc_fill_cs(a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    let orig: Fn4 = unsafe { std::mem::transmute(ORIG_DESC_FILL_CS.load(Ordering::Acquire)) };
    let ret = unsafe { orig(a1, a2, a3, a4) };
    on_desc_fill_post(a3, a2);
    ret
}

/// In place of `desc_view_pool_free(slot)` (`0x04fb0580`): tells the layer that
/// the slot is no texture's any more, clears its first word and defers the
/// pool return by 3 frames + GPU submission stamp (`victory_gpu::slotfree`),
/// then tells the layer the slot holds no buffer view. The original function's
/// `rax` was its compare-and-exchange leftover, unread by all callers.
unsafe extern "system" fn wrap_desc_view_pool_free(slot: u64) -> u64 {
    larp_bus::notify_view_pool_free(slot);
    0
}

pub fn slotfree_installed() -> bool {
    SLOTFREE_INSTALLED.load(Ordering::Acquire)
}

/// In place of `frame_render_phases_create()` (`0x01d87ef0`): runs the original
/// function (which creates the title's second batch of ~23,500 pipelines and
/// waits for console PSO jobs), then invokes `victory_gpu::pipeline::wait_until_all_made()`
/// via `larp_bus` so the world does not enter while pipelines are still compiling.
unsafe extern "system" fn wrap_frame_render_phases_create() -> u64 {
    let orig: extern "system" fn() -> u64 =
        unsafe { std::mem::transmute(ORIG_PHASES_CREATE.load(Ordering::Acquire)) };
    let ret = orig();
    larp_bus::notify_render_phases_created();
    ret
}

pub fn phases_create_installed() -> bool {
    PHASES_CREATE_INSTALLED.load(Ordering::Acquire)
}

// ---------------------------------------------------------------------------
// Single-Threaded Startup Installer
// ---------------------------------------------------------------------------

unsafe fn try_hook(
    base: usize,
    slot: &'static HookSlot,
    rva: usize,
    leaf_end: Option<usize>,
    prologue: &[u8],
    rel32_offs: Option<&[usize]>,
    wrapper: usize,
    orig_slot: &'static AtomicUsize,
) -> bool {
    if is_rva_hooked_in_registry(rva) {
        tracing::warn!(name = slot.name, rva = format_args!("{rva:#x}"), "larp_hooks: RVA already hooked; skipping");
        return false;
    }
    let ok_pdata = match leaf_end {
        Some(end) => verify_pdata_leaf_gap_and_text(rva, end, prologue.len()),
        None => verify_pdata_and_text_for_detour(rva, prologue.len()).map(|_| ()),
    };
    if let Err(e) = ok_pdata {
        tracing::warn!(name = slot.name, rva = format_args!("{rva:#x}"), error = %e, "larp_hooks: .pdata/.text check failed");
        return false;
    }
    match unsafe { install_wrapper_detour(slot, base + rva, prologue, rel32_offs, wrapper, orig_slot) } {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!(name = slot.name, rva = format_args!("{rva:#x}"), error = %e, "larp_hooks: install failed");
            false
        }
    }
}

unsafe fn apply_no_async_compute_patch(base: usize, size: usize) -> bool {
    if RVA_ASYNC_COMPUTE_FLAG + EXPECT_ASYNC_COMPUTE_ON.len() > size {
        return false;
    }
    let at = base + RVA_ASYNC_COMPUTE_FLAG;
    let cur = unsafe { std::slice::from_raw_parts(at as *const u8, EXPECT_ASYNC_COMPUTE_ON.len()) };
    if cur != EXPECT_ASYNC_COMPUTE_ON {
        tracing::warn!(
            rva = format_args!("{RVA_ASYNC_COMPUTE_FLAG:#x}"),
            got = format_args!("{cur:02x?}"),
            "VICTORY_LARP_NO_ASYNC_COMPUTE: bytes differ; left untouched"
        );
        return false;
    }
    let mut old = 0u32;
    unsafe {
        if VirtualProtect(at as *const c_void, PATCH_ASYNC_COMPUTE_OFF.len(), PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            return false;
        }
        std::ptr::copy_nonoverlapping(PATCH_ASYNC_COMPUTE_OFF.as_ptr(), at as *mut u8, PATCH_ASYNC_COMPUTE_OFF.len());
        let mut ignored = 0u32;
        VirtualProtect(at as *const c_void, PATCH_ASYNC_COMPUTE_OFF.len(), old, &mut ignored);
        FlushInstructionCache(GetCurrentProcess(), at as *const c_void, PATCH_ASYNC_COMPUTE_OFF.len());
    }
    tracing::info!(
        rva = format_args!("{RVA_ASYNC_COMPUTE_FLAG:#x}"),
        "VICTORY_LARP_NO_ASYNC_COMPUTE: patched async-compute flag 1 -> 0"
    );
    true
}

/// Installs all requested `VICTORY_LARP_*` hooks/patches on the verified RAGE 9 `1.0.2.1` image.
///
/// # Safety
/// Must be called once during single-threaded startup after `verify_rage_1021_mapped`.
pub unsafe fn install(base: usize, size: usize) {
    IMAGE_BASE.store(base, Ordering::Release);
    IMAGE_SIZE.store(size, Ordering::Release);

    // Group E-2: Group 19 title recording threads (`5 -> N`, `VICTORY_REC_THREADS` /
    // `VICTORY_LARP_RECORDING_THREADS`). Run FIRST so `.text` xref verification sees
    // clean unhooked functions before Group 20 / Group 15 / Group 3 detours are placed.
    // Async compute stays ON by default unless `VICTORY_LARP_NO_ASYNC_COMPUTE=1` is also set.
    let rec_threads = larp_bus::recording_threads();
    if rec_threads == 5 {
        tracing::info!(
            "VICTORY_REC_THREADS=5: stock 5 recording threads (Group 19 no-op)"
        );
    } else if (6..=8).contains(&rec_threads) {
        match unsafe { crate::subrender_8t::install(base, size, rec_threads) } {
            Ok(report) => {
                tracing::info!(
                    threads = rec_threads,
                    arrays = report.arrays_relocated,
                    array_xrefs = report.array_xrefs_patched,
                    setters = report.setters_hooked,
                    shadow_sites = report.shadow_sites_hooked,
                    async_compute = if larp_bus::no_async_compute_on() { "off" } else { "on" },
                    "VICTORY_REC_THREADS: Group 19 installation complete"
                );
            }
            Err(e) => {
                tracing::error!(
                    threads = rec_threads,
                    error = %e,
                    "VICTORY_REC_THREADS: Group 19 installation aborted (image left clean)"
                );
            }
        }
    }

    // Group A: Group-20 17 Heap-Events hooks
    if larp_bus::heap_events_on() {
        let globals_ok = [
            (G_VIEW_FILL_TABLE, 0x200usize),
            (G_RING_ACTIVE_BASES, 0x30usize),
            (G_RING_STATES, 0x30usize),
            (G_R2_POOL_BASE, 0x20usize),
            (G_GPUPOOL48_PTR, 0x8usize),
        ]
        .into_iter()
        .all(|(rva, len)| is_writable_data_rva(rva, len));
        if !globals_ok {
            tracing::warn!("VICTORY_LARP_HEAP_EVENTS: .data global verification failed; skipping Group 20");
        } else {
            let no_wb = larp_bus::g20_no_wb();
            let no_enq = larp_bus::g20_no_enq();
            let mut ok = 0u32;
            let mut expected = 0usize;
            let specs: &[(&'static HookSlot, usize, Option<usize>, &[u8], Option<&[usize]>, usize, &'static AtomicUsize)] = &[
                (&SLOT_CACHE_WB, RVA_CACHE_WB, Some(RVA_CACHE_WB_END), PRO_CACHE_WB, None, wrap_cache_wb as *const () as usize, &ORIG_CACHE_WB),
                (&SLOT_FLIP, RVA_FRAMEHEAP_FLIP, Some(RVA_FRAMEHEAP_FLIP_END), PRO_FRAMEHEAP_FLIP, Some(&[3]), wrap_frameheap_flip as *const () as usize, &ORIG_FLIP),
                (&SLOT_ENQ_LISTS, RVA_ENQUEUE_LISTS, None, PRO_ENQUEUE_LISTS, None, wrap_enqueue_lists as *const () as usize, &ORIG_ENQ_LISTS),
                (&SLOT_ENQ_BATCH, RVA_ENQUEUE_BATCH, None, PRO_ENQUEUE_BATCH, None, wrap_enqueue_batch as *const () as usize, &ORIG_ENQ_BATCH),
                (&SLOT_DISCARD_BATCH, RVA_DISCARD_BATCH, None, PRO_DISCARD_BATCH, None, wrap_discard_batch as *const () as usize, &ORIG_DISCARD_BATCH),
                (&SLOT_GCTX_KICK, RVA_GCTX_KICK, None, PRO_GCTX_KICK, None, wrap_gctx_kick as *const () as usize, &ORIG_GCTX_KICK),
                (&SLOT_CCTX_KICK, RVA_CCTX_KICK_ASYNC, None, PRO_CCTX_KICK_ASYNC, None, wrap_cctx_kick_async as *const () as usize, &ORIG_CCTX_KICK),
                (&SLOT_GCTX_END_PHASE, RVA_GCTX_END_PHASE, None, PRO_GCTX_END_PHASE, None, wrap_gctx_end_phase as *const () as usize, &ORIG_GCTX_END_PHASE),
                (&SLOT_MAT_CREATE, RVA_MAT_CB_CREATE, None, PRO_MAT_CB_CREATE, None, wrap_mat_cb_create as *const () as usize, &ORIG_MAT_CREATE),
                (&SLOT_MAT_SET_CB, RVA_MAT_SET_CB, None, PRO_MAT_SET_CB, None, wrap_mat_set_cb as *const () as usize, &ORIG_MAT_SET_CB),
                (&SLOT_MAT_COPY_PARAM, RVA_MAT_COPY_PARAM, None, PRO_MAT_COPY_PARAM, None, wrap_mat_copy_param as *const () as usize, &ORIG_MAT_COPY_PARAM),
                (&SLOT_MAT_SET_TEX, RVA_MAT_SET_TEX, None, PRO_MAT_SET_TEX, None, wrap_mat_set_tex as *const () as usize, &ORIG_MAT_SET_TEX),
                (&SLOT_MAT_REBUILD_TEX, RVA_MAT_REBUILD_TEX, None, PRO_MAT_REBUILD_TEX, None, wrap_mat_rebuild_tex as *const () as usize, &ORIG_MAT_REBUILD_TEX),
                (&SLOT_MAT_BIND, RVA_MAT_BIND_INST, None, PRO_MAT_BIND_INST, None, wrap_mat_bind_inst as *const () as usize, &ORIG_MAT_BIND),
                (&SLOT_REC48, RVA_GPUPOOL_REC48, None, PRO_GPUPOOL_REC48, None, wrap_gpupool_rec48 as *const () as usize, &ORIG_REC48),
                (&SLOT_DRAWPACKET, RVA_DRAWPACKET_BUILD, None, PRO_DRAWPACKET_BUILD, None, wrap_drawpacket_build as *const () as usize, &ORIG_DRAWPACKET),
                (&SLOT_VIEW_FINISH, RVA_VIEW_FINISH_FILL, None, PRO_VIEW_FINISH_FILL, None, wrap_view_finish_fill as *const () as usize, &ORIG_VIEW_FINISH),
            ];
            for &(slot, rva, leaf_end, pro, rels, wrap, orig) in specs {
                if no_wb && rva == RVA_CACHE_WB {
                    continue;
                }
                if no_enq && (rva == RVA_ENQUEUE_LISTS || rva == RVA_ENQUEUE_BATCH) {
                    continue;
                }
                expected += 1;
                if unsafe { try_hook(base, slot, rva, leaf_end, pro, rels, wrap, orig) } {
                    ok += 1;
                }
            }
            G20_INSTALLED.store(ok == expected as u32, Ordering::Release);
            tracing::info!(
                installed = ok,
                expected,
                no_wb,
                no_enq,
                "VICTORY_LARP_HEAP_EVENTS: installed Group-20 fiber-safe wrapper detours"
            );
        }
    }

    // Group 17 / Group 5: `gbuf_create_resource` + `gbuf_release` (`(flags & 0x1F80) == 0x980` readback tracking)
    // Disabled automatically by `check_s2_legacy_conflicts_once()` when S2 flags are active;
    // also guarded by `ls_buf_hooks::is_rva_claimed` to prevent double-hooking.
    if larp_bus::bufobj_on() {
        let h_create = if crate::ls_buf_hooks::is_rva_claimed(RVA_GBUF_CREATE) {
            tracing::warn!(
                rva = format_args!("{RVA_GBUF_CREATE:#x}"),
                "VICTORY_LARP_BUFOBJ: skipping gbuf_create_resource (already claimed by ls_buf_hooks)"
            );
            false
        } else {
            unsafe {
                try_hook(
                    base,
                    &SLOT_GBUF_CREATE,
                    RVA_GBUF_CREATE,
                    None,
                    PRO_GBUF_CREATE,
                    None,
                    wrap_gbuf_create as *const () as usize,
                    &ORIG_GBUF_CREATE,
                )
            }
        };
        let h_release = if crate::ls_buf_hooks::is_rva_claimed(RVA_GBUF_RELEASE) {
            tracing::warn!(
                rva = format_args!("{RVA_GBUF_RELEASE:#x}"),
                "VICTORY_LARP_BUFOBJ: skipping gbuf_release (already claimed by ls_buf_hooks)"
            );
            false
        } else {
            unsafe {
                try_hook(
                    base,
                    &SLOT_GBUF_RELEASE,
                    RVA_GBUF_RELEASE,
                    None,
                    PRO_GBUF_RELEASE,
                    None,
                    wrap_gbuf_release as *const () as usize,
                    &ORIG_GBUF_RELEASE,
                )
            }
        };
        tracing::info!(
            gbuf_create = h_create,
            gbuf_release = h_release,
            "VICTORY_LARP_BUFOBJ: installed Group-17/Group-5 buffer lifecycle detours"
        );
    }

    // P2 Texture Events (`VICTORY_TEXEVENTS=1`): Group-17 `tex_lock` + Group-5 `tex_unlock`.
    // When S2 (`ls_buf_hooks`) already claimed either RVA, its unified dispatcher
    // forwards `larp_bus` texture lock/unlock events directly so we avoid double-hooking.
    if larp_bus::texevents_on() {
        let h_lock = if crate::ls_buf_hooks::is_rva_claimed(RVA_TEX_LOCK) {
            tracing::info!(
                rva = format_args!("{RVA_TEX_LOCK:#x}"),
                "VICTORY_TEXEVENTS: chaining tex_lock via ls_buf_hooks unified dispatcher"
            );
            true
        } else {
            unsafe {
                try_hook(
                    base,
                    &SLOT_TEX_LOCK,
                    RVA_TEX_LOCK,
                    None,
                    PRO_TEX_LOCK,
                    None,
                    wrap_tex_lock as *const () as usize,
                    &ORIG_TEX_LOCK,
                )
            }
        };
        let h_unlock = if crate::ls_buf_hooks::is_rva_claimed(RVA_TEX_UNLOCK) {
            tracing::info!(
                rva = format_args!("{RVA_TEX_UNLOCK:#x}"),
                "VICTORY_TEXEVENTS: chaining tex_unlock via ls_buf_hooks unified dispatcher"
            );
            true
        } else {
            unsafe {
                try_hook(
                    base,
                    &SLOT_TEX_UNLOCK,
                    RVA_TEX_UNLOCK,
                    Some(LEAF_END_TEX_UNLOCK),
                    PRO_TEX_UNLOCK,
                    None,
                    wrap_tex_unlock as *const () as usize,
                    &ORIG_TEX_UNLOCK,
                )
            }
        };
        larp_bus::set_tex_hooks_active(h_lock, h_unlock);
        if h_unlock {
            tracing::info!(
                tex_lock = h_lock,
                tex_unlock = h_unlock,
                takeover = larp_bus::texevents_takeover_on(),
                "VICTORY_TEXEVENTS on: event-driven texture uploads via tex_lock/tex_unlock (0x05121690/0x04e8abe0), polling/hashing bypassed for event-managed textures"
            );
        } else {
            tracing::warn!(
                tex_lock = h_lock,
                tex_unlock = h_unlock,
                "VICTORY_TEXEVENTS requested but tex_unlock (0x04e8abe0) hook failed; falling back to stock texture polling/hashing"
            );
        }
    }

    // Group D: Group-15 Reflex simulation markers + frame token
    if larp_bus::reflex_token_on() {
        let h1 = unsafe {
            try_hook(
                base,
                &SLOT_INGAME_TICK,
                RVA_INGAME_TICK,
                None,
                PRO_INGAME_TICK,
                None,
                wrap_ingame_tick as *const () as usize,
                &ORIG_INGAME_TICK,
            )
        };
        let h2 = unsafe {
            try_hook(
                base,
                &SLOT_POST_TOKEN,
                RVA_POST_FRAME_TOKEN,
                None,
                PRO_POST_FRAME_TOKEN,
                Some(&[7]),
                wrap_post_frame_token as *const () as usize,
                &ORIG_POST_TOKEN,
            )
        };
        tracing::info!(
            ingame_tick = h1,
            post_frame_token = h2,
            "VICTORY_LARP_REFLEX_TOKEN: installed Group-15 Reflex hooks"
        );
    }

    // Group E-1: Async Compute OFF
    if larp_bus::no_async_compute_on() {
        if larp_bus::ls_subrender_workers() >= 6 {
            tracing::debug!(
                "VICTORY_LARP_NO_ASYNC_COMPUTE: async compute already turned off by VICTORY_LS_SUBRENDER"
            );
        } else {
            let _ = unsafe { apply_no_async_compute_patch(base, size) };
        }
    }

    // Group F-1: Stream Pager Budget (skipped when S4 `VICTORY_LS_STREAMING=1` owns `xmem_pager_init`).
    if larp_bus::stream_budget_mb() > 0 {
        if larp_bus::ls_streaming_on() || crate::ls_buf_hooks::is_rva_claimed(RVA_XMEM_PAGER_INIT) {
            tracing::info!(
                budget_mb = larp_bus::stream_budget_mb(),
                "VICTORY_LARP_STREAM_BUDGET_MB: skipped legacy xmem_pager_init detour (owned by VICTORY_LS_STREAMING; budget forwarded to layer pager)"
            );
        } else {
            let data_ok = is_writable_data_rva(RVA_STREAM_POOL_BUDGET, 8)
                && is_writable_data_rva(RVA_STREAM_CAT_BUDGETS, 80);
            let hooked = if data_ok {
                unsafe {
                    try_hook(
                        base,
                        &SLOT_PAGER_INIT,
                        RVA_XMEM_PAGER_INIT,
                        None,
                        PRO_XMEM_PAGER_INIT,
                        None,
                        wrap_xmem_pager_init as *const () as usize,
                        &ORIG_PAGER_INIT,
                    )
                }
            } else {
                false
            };
            tracing::info!(
                budget_mb = larp_bus::stream_budget_mb(),
                hooked,
                "VICTORY_LARP_STREAM_BUDGET_MB: armed Group-3 xmem_pager_init hook"
            );
        }
    }

    // Group 11: Descriptor Table Fill (`descriptor_table_fill` + `cctx_descriptor_table_fill_impl`)
    // Unified single-install path for S8 (`VICTORY_LS_STAGE=1`) and legacy P1-A
    // (`VICTORY_LARP_TABLE_FILL=1`). `table_fill_on()` is force-disabled when
    // `ls_stage_on()` is active, so these RVAs are NEVER double-hooked.
    let ls_stage = larp_bus::ls_stage_on();
    let legacy_table_fill = larp_bus::table_fill_on();
    if ls_stage || legacy_table_fill {
        if legacy_table_fill && larp_bus::take_table_fill_startup_log() {
            tracing::info!(
                "VICTORY_LARP_TABLE_FILL on: Group 11 staged descriptor tables at table fill (0x04d9efd0/0x04eec8e0)"
            );
        }
        let log_g11_hook = |name: &str, rva: usize, ok: bool| {
            if ok {
                tracing::info!(
                    name,
                    rva = format_args!("{rva:#x}"),
                    mode = if ls_stage { "VICTORY_LS_STAGE" } else { "VICTORY_LARP_TABLE_FILL" },
                    "Group 11 hook installed"
                );
            } else {
                let found: &[u8] = if rva + PRO_DESC_FILL.len() <= size {
                    // SAFETY: bounded within mapped title image `[base, base + size)`.
                    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, PRO_DESC_FILL.len()) }
                } else {
                    &[]
                };
                tracing::error!(
                    name,
                    rva = format_args!("{rva:#x}"),
                    expected = format_args!("{PRO_DESC_FILL:02x?}"),
                    found = format_args!("{found:02x?}"),
                    "Group 11 hook install FAILED"
                );
            }
        };
        let h_gfx = unsafe {
            try_hook(
                base,
                &SLOT_DESC_FILL_GFX,
                RVA_DESC_FILL_GFX,
                None,
                PRO_DESC_FILL,
                None,
                wrap_desc_fill_gfx as *const () as usize,
                &ORIG_DESC_FILL_GFX,
            )
        };
        log_g11_hook("descriptor_table_fill", RVA_DESC_FILL_GFX, h_gfx);
        let h_cs = unsafe {
            try_hook(
                base,
                &SLOT_DESC_FILL_CS,
                RVA_DESC_FILL_CS,
                None,
                PRO_DESC_FILL,
                None,
                wrap_desc_fill_cs as *const () as usize,
                &ORIG_DESC_FILL_CS,
            )
        };
        log_g11_hook("cctx_descriptor_table_fill_impl", RVA_DESC_FILL_CS, h_cs);
        let persistent_ok = is_writable_data_rva(
            RVA_PERSISTENT_TABLES_1,
            PERSISTENT_TABLES_1_LEN * std::mem::size_of::<u64>(),
        );
        let made_ok = is_writable_data_rva(RVA_PERSISTENT_TABLES_MADE, 1);
        if persistent_ok && made_ok {
            larp_bus::register_persistent_tables_v2(
                base + RVA_PERSISTENT_TABLES_1,
                PERSISTENT_TABLES_1_LEN,
                base + RVA_PERSISTENT_TABLES_MADE,
                PERSISTENT_TABLE_LAYOUT_AT,
                PERSISTENT_TABLE_ADDR_AT,
            );
            tracing::info!(
                name = "g_desc_global_tables",
                rva = format_args!("{RVA_PERSISTENT_TABLES_1:#x}"),
                made_rva = format_args!("{RVA_PERSISTENT_TABLES_MADE:#x}"),
                count = PERSISTENT_TABLES_1_LEN,
                layout_at = PERSISTENT_TABLE_LAYOUT_AT,
                table_at = PERSISTENT_TABLE_ADDR_AT,
                "Group 11 persistent tables registered"
            );
        } else if persistent_ok {
            larp_bus::register_persistent_tables(
                base + RVA_PERSISTENT_TABLES_1,
                PERSISTENT_TABLES_1_LEN,
            );
            tracing::error!(
                rva = format_args!("{RVA_PERSISTENT_TABLES_MADE:#x}"),
                "Group 11 g_desc_global_tables made-flag RVA outside writable .data"
            );
        } else {
            tracing::error!(
                rva = format_args!("{RVA_PERSISTENT_TABLES_1:#x}"),
                "Group 11 g_desc_global_tables array RVA outside writable .data"
            );
        }
        G11_INSTALLED.store(h_gfx && h_cs, Ordering::Release);
    }

    // S0.2 (`VICTORY_LS_SLOTFREE=1`): `desc_view_pool_free` (`0x04fb0580`)
    if larp_bus::ls_slotfree_on() {
        let installed = if is_rva_hooked_in_registry(RVA_DESC_VIEW_POOL_FREE) {
            tracing::warn!(
                name = SLOT_VIEW_POOL_FREE.name,
                rva = format_args!("{RVA_DESC_VIEW_POOL_FREE:#x}"),
                "larp_hooks: desc_view_pool_free RVA already hooked; skipping"
            );
            false
        } else {
            // `desc_view_pool_free` is a lock-free CAS function with no stack
            // pushes; accept either an exact `.pdata` BeginAddress or a pure
            // leaf gap in executable `.text` with zero `.pdata` overlap.
            let pdata_ok = verify_pdata_and_text_for_detour(
                RVA_DESC_VIEW_POOL_FREE,
                PRO_DESC_VIEW_POOL_FREE.len(),
            )
            .map(|_| ())
            .or_else(|_| {
                verify_pdata_leaf_gap_and_text(
                    RVA_DESC_VIEW_POOL_FREE,
                    RVA_DESC_VIEW_POOL_FREE + PRO_DESC_VIEW_POOL_FREE.len(),
                    PRO_DESC_VIEW_POOL_FREE.len(),
                )
            });
            match pdata_ok {
                Err(e) => {
                    tracing::warn!(
                        name = SLOT_VIEW_POOL_FREE.name,
                        rva = format_args!("{RVA_DESC_VIEW_POOL_FREE:#x}"),
                        error = %e,
                        "larp_hooks: desc_view_pool_free .pdata/.text check failed"
                    );
                    false
                }
                Ok(()) => match unsafe {
                    install_wrapper_detour(
                        &SLOT_VIEW_POOL_FREE,
                        base + RVA_DESC_VIEW_POOL_FREE,
                        PRO_DESC_VIEW_POOL_FREE,
                        Some(&[6]),
                        wrap_desc_view_pool_free as *const () as usize,
                        &ORIG_VIEW_POOL_FREE,
                    )
                } {
                    Ok(_) => {
                        larp_bus::slotfree_placed(ORIG_VIEW_POOL_FREE.load(Ordering::Acquire));
                        if larp_bus::take_ls_slotfree_startup_log() {
                            tracing::info!(
                                "VICTORY_LS_SLOTFREE on: deferring desc_view_pool_free return by 3 frames to prevent in-flight descriptor reuse"
                            );
                        }
                        tracing::debug!(
                            "hook: desc_view_pool_free at title+{RVA_DESC_VIEW_POOL_FREE:#x} (freed view slots, held back from the pool)"
                        );
                        true
                    }
                    Err(e) => {
                        tracing::warn!(
                            name = SLOT_VIEW_POOL_FREE.name,
                            rva = format_args!("{RVA_DESC_VIEW_POOL_FREE:#x}"),
                            error = %e,
                            "larp_hooks: desc_view_pool_free install failed"
                        );
                        false
                    }
                },
            }
        };
        SLOTFREE_INSTALLED.store(installed, Ordering::Release);
    }

    // S12 (`VICTORY_LS_PIPELINES=1`): `frame_render_phases_create` (`0x01d87ef0`)
    // and watchdog heartbeat address (`0x071b6338`).
    if larp_bus::ls_pipelines_on() {
        if larp_bus::take_ls_pipelines_startup_log() {
            tracing::info!(
                "VICTORY_LS_PIPELINES on: larp created-pipelines pre-creation, per-PSO blobs cache (NVIDIA primed-sampler safe), and non-lasting budgeted wait"
            );
        }
        let installed = unsafe {
            try_hook(
                base,
                &SLOT_PHASES_CREATE,
                RVA_FRAME_RENDER_PHASES_CREATE,
                None,
                PRO_FRAME_RENDER_PHASES_CREATE,
                None,
                wrap_frame_render_phases_create as *const () as usize,
                &ORIG_PHASES_CREATE,
            )
        };
        PHASES_CREATE_INSTALLED.store(installed, Ordering::Release);
        let heartbeat_ok = is_writable_data_rva(RVA_WATCHDOG_HEARTBEAT, 8);
        if heartbeat_ok {
            larp_bus::publish_watchdog_heartbeat(base + RVA_WATCHDOG_HEARTBEAT);
        }
        tracing::debug!(
            frame_render_phases_create = installed,
            watchdog_heartbeat = heartbeat_ok,
            "VICTORY_LS_PIPELINES: S12 frame_render_phases_create detour & watchdog heartbeat status"
        );
    }

    // S13 (`VICTORY_LS_FIXES=1`): larp CHANGELOG stability fixes
    // (`range_allocator`, `audio_mix_unlock`, `rain_height_range`, Series S `ui_pool`).
    if larp_bus::ls_fixes_on() {
        // SAFETY: single-threaded startup after `verify_rage_1021_mapped` + `.pdata`/`.text` init.
        unsafe { crate::ls_fixes::install(base, size) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group11_rvas_and_prologues_match_verified_1021() {
        assert_eq!(RVA_DESC_FILL_GFX, 0x04d9_efd0);
        assert_eq!(RVA_DESC_FILL_CS, 0x04ee_c8e0);
        assert_eq!(PRO_DESC_FILL.len(), 16);
        assert_eq!(&PRO_DESC_FILL[..8], &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]);
        assert_eq!(SLOT_DESC_FILL_GFX.rva, RVA_DESC_FILL_GFX);
        assert_eq!(SLOT_DESC_FILL_CS.rva, RVA_DESC_FILL_CS);
        assert_eq!(RVA_PERSISTENT_TABLES_1, 0x0765_0d90);
        assert_eq!(PERSISTENT_TABLES_1_LEN, 124);
        assert_eq!(RVA_PERSISTENT_TABLES_MADE, 0x0765_118c);
        assert_eq!(PERSISTENT_TABLE_LAYOUT_AT, 0x08);
        assert_eq!(PERSISTENT_TABLE_ADDR_AT, 0x10);
        assert!(!g11_installed());
    }

    #[test]
    fn group11_on_desc_fill_post_ignores_null_or_invalid_ptrs() {
        let before = larp_bus::table_fill_hook_calls();
        on_desc_fill_post(0, 0x1_0000);
        on_desc_fill_post(0x20_0000, 0);
        on_desc_fill_post(0x20_0000, 0x100);
        assert_eq!(larp_bus::table_fill_hook_calls(), before);
        on_desc_fill_post(0x20_0000, 0x20_0000);
        assert_eq!(larp_bus::table_fill_hook_calls(), before + 1);
    }

    #[test]
    fn s0_desc_view_pool_free_rva_prologue_and_rel32_match_verified_1021() {
        assert_eq!(RVA_DESC_VIEW_POOL_FREE, 0x04fb_0580);
        assert_eq!(
            PRO_DESC_VIEW_POOL_FREE,
            &[0x48, 0x89, 0xc8, 0x48, 0x2b, 0x05, 0x5e, 0x6f, 0x63, 0x02]
        );
        assert_eq!(SLOT_VIEW_POOL_FREE.rva, RVA_DESC_VIEW_POOL_FREE);
        assert!(!slotfree_installed());
        // Verify RIP-relative displacement relocation at offset 6 preserves target address.
        let src = 0x1_44fb_0580usize;
        let dst = 0x1_44fb_1000usize;
        let relocated = crate::rage_hook::relocate_prologue(PRO_DESC_VIEW_POOL_FREE, src, dst, &[6])
            .expect("relocate desc_view_pool_free prologue");
        let old_disp = i32::from_le_bytes(PRO_DESC_VIEW_POOL_FREE[6..10].try_into().unwrap());
        let new_disp = i32::from_le_bytes(relocated[6..10].try_into().unwrap());
        let orig_target = (src as i64) + 10 + i64::from(old_disp);
        let new_target = (dst as i64) + 10 + i64::from(new_disp);
        assert_eq!(orig_target, new_target);
    }

    #[test]
    fn s12_frame_render_phases_create_rva_and_prologue_match_verified_1021() {
        assert_eq!(RVA_FRAME_RENDER_PHASES_CREATE, 0x01d8_7ef0);
        assert_eq!(
            PRO_FRAME_RENDER_PHASES_CREATE,
            &[0x41, 0x57, 0x41, 0x56, 0x56, 0x57]
        );
        assert_eq!(RVA_WATCHDOG_HEARTBEAT, 0x071b_6338);
        assert_eq!(SLOT_PHASES_CREATE.rva, RVA_FRAME_RENDER_PHASES_CREATE);
        assert!(!phases_create_installed());
    }
}
