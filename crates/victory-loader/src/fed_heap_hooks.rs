//! Clean-room RAGE 9 (`game_scarlett_master.exe` `1.0.2.1`) producer hooks & `.data` cursor
//! harvester for `VICTORY_FED_HEAP` (`crates/victory-core/src/fed_heap.rs`).
//!
//! Safety invariants:
//! - **100% Entry-Only (`HookKind::Entry`):** ZERO `make_return_stub` allocations and ZERO
//!   mutations of `Regs::ret` (immutable `&Regs` only), guaranteeing 100% compatibility with
//!   RAGE 9 / `shvi` Windows Fibers (`SwitchToFiber`) and `RtlUnwindEx` SEH unwinds.
//! - **Zero `VirtualQuery` on hot paths:** `.data`/`.bss` globals are validated once against
//!   `rage_hook::is_writable_data_rva` during single-threaded `install()`, and arbitrary context
//!   pointers use a 16-slot thread-local commit cache.
//! - **Shared-hook safe:** skips re-patching any RVA already hooked in `rage_hook`'s registry
//!   (whose `w6_bounded_mark` forwards directly to `fed_heap::mark_range`).

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_GUARD,
    PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
};

const WRITE_WATCH_FLAG_RESET: u32 = 0x01;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetWriteWatch(
        dwFlags: u32,
        lpBaseAddress: *const c_void,
        dwRegionSize: usize,
        lpAddresses: *mut *mut c_void,
        lpdwCount: *mut usize,
        lpdwGranularity: *mut u32,
    ) -> u32;
    fn ResetWriteWatch(lpBaseAddress: *const c_void, dwRegionSize: usize) -> u32;
}

use crate::callhook::{Before, Regs};
use crate::rage_hook::{
    HookKind, HookSlot, install_entry_detour, is_rva_hooked_in_registry, is_writable_data_rva,
    measure_prologue, read_safe_region, sdk, verify_pdata_and_text_for_detour,
    verify_pdata_leaf_gap_and_text,
};
use victory_core::fed_heap::{self, FED_HEAP_TAIL_BYTES, FedHeapMode};

const MIN_USER_VA: usize = 0x1_0000;
const MAX_USER_VA: usize = 1usize << 47;
const OS_PAGE_BYTES: usize = 4096;

// ---------------------------------------------------------------------------
// Verified RAGE 9 `1.0.2.1` Unified Graphics Heap Globals (`.data`) & Entry RVAs
// Source: `ENGINE_ACCESS_report.md` §4.1 & `w2_step3_4_writers_and_readbacks.md` §2.2-5.3
// ---------------------------------------------------------------------------

const RVA_REG2_SIZE: usize = 0x075d_f120; // u64: Region-2 byte length
const RVA_REG2_BASE: usize = 0x075d_f138; // u64: Region-2 start VA (`base + 0x00b0_0000`)
const RVA_REG3_BASE: usize = 0x075d_f148; // u64: Region-3 start VA (rings + 48B + material pool)
const RVA_REG4_DESC_BASE: usize = 0x075d_f150; // u64: Region-4 27 MiB descriptor heap start VA
const RVA_REG2_CHUNK_SIZE: usize = 0x075d_f1cc; // u32: Region-2 arena chunk size

const RVA_RING_BANKS: usize = 0x077a_e1d0; // u64[6][3]: per-ring multi-buffer bank base VAs
const RVA_RING_CAPS: usize = 0x077a_e260; // u32[6]: per-bank byte capacity for rings 0..5
const RVA_RING_COUNTS: usize = 0x077a_e280; // u32[6]: bank rotation count (1..3) for rings 0..5
const RVA_RING_ACTIVE_BASES: usize = 0x077a_e310; // u64[6]: active bank VA for rings 0..5
const RVA_RING_STATES: usize = 0x077a_e340; // u64[6]: `(top_limit_u32 << 32) | bottom_offset_u32`

const RVA_INST_POOL48_BASE: usize = 0x077a_e2d0; // u64: 48B instance subpool base
const RVA_INST_POOL48_COUNT: usize = 0x077a_e2d8; // u32: 48B instance subpool count

const RVA_BUMP_POOL48_BASE: usize = sdk::W6_BUMP_POOL48_BASE; // 0x077a_e370 (`u64`)
const RVA_BUMP_POOL48_CAP: usize = sdk::W6_BUMP_POOL48_CAP; // 0x077a_e378 (`u32`)
const RVA_BUMP_POOL48_OFF: usize = sdk::W6_BUMP_POOL48_OFF; // 0x077a_e37c (`u32` byte cursor)

const RVA_GLOBAL_390_PTR: usize = sdk::W6_GLOBAL_390_PTR; // 0x077a_e390 (`u64`)
const RVA_GLOBAL_390_SIZE: usize = sdk::W6_GLOBAL_390_SIZE; // 0x077a_e398 (`u64`)

const RVA_MAT_POOL_BASE: usize = sdk::W6_MAT_CONST_BASE; // 0x0760_e158 (`u64`, alias of `0x77ae380`)
const RVA_MAT_POOL_CURSOR: usize = sdk::W6_MAT_CONST_CURSOR; // 0x0760_e168 (`u32`, 16B units)
const RVA_MAT_POOL_LIMIT: usize = sdk::W6_MAT_CONST_LIMIT; // 0x0760_e17c (`u32`, 16B units)

const RVA_IMM_VTX_COUNT_ARR: usize = 0x09ab_3be0; // u32[16]: `grcBegin` vertex count per ctx thread slot
const RVA_IMM_VTX_PTR_ARR: usize = 0x09ab_3c10; // u64[16]: `grcBegin` write cursor VA per ctx thread slot

// Verified `.pdata` `BeginAddress` RVAs (and 1 verified `.pdata` leaf gap `0x04e4b670`)
const FN_RING_FLIP_A: usize = 0x0267_8480;
const FN_RING_FLIP_B: usize = 0x0267_86c0;
const FN_FLUSH_RINGS_390: usize = sdk::FN_W6_FLUSH_RINGS_390; // 0x0267_8250
const FN_POOL48_RESET: usize = 0x0267_82b0;
const FN_BUMP_POOL48_ALLOC: usize = sdk::FN_W6_BUMP_POOL48_ALLOC; // 0x01f9_6090
const FN_RECORD48_REBUILD: usize = 0x00e4_8d90;
const FN_MAT_CONST_ALLOC: usize = sdk::FN_W6_MAT_CONST_ALLOC; // 0x000f_9f00
const FN_CLWB_FLUSH_RANGE: usize = sdk::FN_W6_CACHE_FLUSH_RANGE; // 0x04e4_b670 (leaf)
const FN_CLWB_FLUSH_RANGE_END: usize = sdk::FN_W6_CACHE_FLUSH_RANGE_END; // 0x04e4_b68e
const FN_GFX_ARENA_REFILL: usize = sdk::FN_W6_GFX_ARENA_SUBALLOC; // 0x04d9_f450
const FN_CS_ARENA_REFILL: usize = sdk::FN_W6_CS_ARENA_SUBALLOC; // 0x04e3_2460
const FN_DYN_STREAM_GROW: usize = 0x0517_a480;
const FN_GRC_END_IMM: usize = 0x002a_acf0;
const FN_GRC_COMMIT_IMM: usize = 0x0517_a220;
const FN_SUBMIT_ARGS_A: usize = sdk::FN_W6_FLUSH_SUBMIT_ARGS_A; // 0x0038_fd30
const FN_SUBMIT_ARGS_B: usize = sdk::FN_W6_FLUSH_SUBMIT_ARGS_B; // 0x035b_7830
const FN_DRAWPACKET_BUILD: usize = sdk::FN_W6_FLUSH_DRAW_LIST_BODY; // 0x051f_c140
const FN_QUEUE_DISPATCH: usize = 0x050b_b280;
// Additional verified RAGE 9 `1.0.2.1` Region-2 / Region-3 producer RVAs (`ENGINE_ACCESS_report.md` §4.1):
const FN_DYN_VB_IB_REFILL: usize = 0x0517_a290;

static FED_RING_FLIP_A_HOOK: HookSlot = HookSlot::new("fed_ring_flip_a", FN_RING_FLIP_A, HookKind::Entry, true);
static FED_RING_FLIP_B_HOOK: HookSlot = HookSlot::new("fed_ring_flip_b", FN_RING_FLIP_B, HookKind::Entry, true);
static FED_FLUSH_RINGS_HOOK: HookSlot = HookSlot::new("fed_flush_rings_390", FN_FLUSH_RINGS_390, HookKind::Entry, true);
static FED_POOL48_RESET_HOOK: HookSlot = HookSlot::new("fed_pool48_reset", FN_POOL48_RESET, HookKind::Entry, true);
static FED_BUMP_POOL48_HOOK: HookSlot = HookSlot::new("fed_bump_pool48", FN_BUMP_POOL48_ALLOC, HookKind::Entry, true);
static FED_RECORD48_HOOK: HookSlot = HookSlot::new("fed_record48_rebuild", FN_RECORD48_REBUILD, HookKind::Entry, true);
static FED_MAT_ALLOC_HOOK: HookSlot = HookSlot::new("fed_mat_const_alloc", FN_MAT_CONST_ALLOC, HookKind::Entry, true);
static FED_CLWB_FLUSH_HOOK: HookSlot = HookSlot::new("fed_clwb_flush_range", FN_CLWB_FLUSH_RANGE, HookKind::Entry, true);
static FED_GFX_ARENA_HOOK: HookSlot = HookSlot::new("fed_gfx_arena_refill", FN_GFX_ARENA_REFILL, HookKind::Entry, true);
static FED_CS_ARENA_HOOK: HookSlot = HookSlot::new("fed_cs_arena_refill", FN_CS_ARENA_REFILL, HookKind::Entry, true);
static FED_DYN_GROW_HOOK: HookSlot = HookSlot::new("fed_dyn_stream_grow", FN_DYN_STREAM_GROW, HookKind::Entry, true);
static FED_GRC_END_HOOK: HookSlot = HookSlot::new("fed_grc_end_imm", FN_GRC_END_IMM, HookKind::Entry, true);
static FED_GRC_COMMIT_HOOK: HookSlot = HookSlot::new("fed_grc_commit_imm", FN_GRC_COMMIT_IMM, HookKind::Entry, true);
static FED_SUBMIT_ARGS_A_HOOK: HookSlot = HookSlot::new("fed_submit_args_a", FN_SUBMIT_ARGS_A, HookKind::Entry, true);
static FED_SUBMIT_ARGS_B_HOOK: HookSlot = HookSlot::new("fed_submit_args_b", FN_SUBMIT_ARGS_B, HookKind::Entry, true);
static FED_DRAWPACKET_HOOK: HookSlot = HookSlot::new("fed_drawpacket_build", FN_DRAWPACKET_BUILD, HookKind::Entry, true);
static FED_QUEUE_DISPATCH_HOOK: HookSlot = HookSlot::new("fed_queue_dispatch", FN_QUEUE_DISPATCH, HookKind::Entry, true);
static FED_DYN_VB_IB_HOOK: HookSlot = HookSlot::new("fed_dyn_vb_ib_refill", FN_DYN_VB_IB_REFILL, HookKind::Entry, true);
static FED_GFX_DESC_TABLE_HOOK: HookSlot = HookSlot::new(
    "fed_gfx_desc_table_copy",
    sdk::FN_W6_GFX_DESC_TABLE_COPY,
    HookKind::Entry,
    true,
);
static FED_CS_DESC_TABLE_HOOK: HookSlot = HookSlot::new(
    "fed_cs_desc_table_copy",
    sdk::FN_W6_CS_DESC_TABLE_COPY,
    HookKind::Entry,
    true,
);

static MAPPED_BASE: AtomicUsize = AtomicUsize::new(0);
static MAPPED_SIZE: AtomicUsize = AtomicUsize::new(0);
static GLOBALS_OK: AtomicBool = AtomicBool::new(false);
static ACTIVE_HOOK_MASK: AtomicU32 = AtomicU32::new(u32::MAX);
static MAT_WATCH_SEEDED: AtomicBool = AtomicBool::new(false);
static REG2_WATCH_SEEDED: AtomicBool = AtomicBool::new(false);
static GAP63_WATCH_SEEDED: AtomicBool = AtomicBool::new(false);
static RINGS123_WATCH_SEEDED: AtomicBool = AtomicBool::new(false);
static RING1_TOP_B0_SEEDED: AtomicBool = AtomicBool::new(false);
static RING1_TOP_B1_SEEDED: AtomicBool = AtomicBool::new(false);
static RING1_FLIP_DIRTY_BANK: AtomicUsize = AtomicUsize::new(0);
static G390_WATCH_SEEDED: AtomicBool = AtomicBool::new(false);
static FULL_TAIL_WATCH_SEEDED: AtomicBool = AtomicBool::new(false);
static LAYOUT_LOGGED: AtomicBool = AtomicBool::new(false);

const MAX_KNOWN_CTX_ARENAS: usize = 32;
static KNOWN_CTX_ARENAS: [AtomicUsize; MAX_KNOWN_CTX_ARENAS] =
    [const { AtomicUsize::new(0) }; MAX_KNOWN_CTX_ARENAS];

// ---------------------------------------------------------------------------
// Sub-Switch Parsing (`VICTORY_FED_HEAP_HOOK_MASK`, `WATCH_MAT`, `WATCH_REG2`)
// ---------------------------------------------------------------------------

pub fn parse_default_on_bool(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("0" | "off" | "false")
    )
}

pub fn parse_hook_mask(raw: Option<&str>) -> u32 {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return u32::MAX;
    };
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).unwrap_or(u32::MAX)
    } else {
        s.parse::<u32>().unwrap_or(u32::MAX)
    }
}

fn watch_mat_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_default_on_bool(std::env::var("VICTORY_FED_HEAP_WATCH_MAT").ok().as_deref()))
}

fn watch_reg2_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_default_on_bool(std::env::var("VICTORY_FED_HEAP_WATCH_REG2").ok().as_deref()))
}

fn watch_rings_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_default_on_bool(std::env::var("VICTORY_FED_HEAP_WATCH_RINGS").ok().as_deref()))
}

fn watch_g390_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_default_on_bool(std::env::var("VICTORY_FED_HEAP_WATCH_G390").ok().as_deref()))
}

fn unified_watch_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse_default_on_bool(std::env::var("VICTORY_FED_UNIFIED_WATCH").ok().as_deref()))
}

pub(crate) fn zero_watch_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FED_ZERO_WATCH").is_some_and(|v| v == "1"))
}

/// Mirrors `larp.exe`'s `"the gpupool region"` (`0001400e5ff0:436-452`): even when
/// `VICTORY_FED_ZERO_WATCH=1` disables full-heap `GetWriteWatch` across 162.5 MiB,
/// keep one narrow 11.48 MiB `GetWriteWatch` on `g390` (~0.1 ms, < 1 MiB/f DMA) unless
/// `VICTORY_FED_G390_WATCH=0` forces strict zero-syscall full-`g390` marking.
pub(crate) fn g390_watch_owns_buffer() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_default_on_bool(std::env::var("VICTORY_FED_G390_WATCH").ok().as_deref())
    })
}

/// Narrow `27 MiB` Region-2 (`0M..26M`) `GetWriteWatch` band when `VICTORY_FED_ZERO_WATCH=1`.
/// Eliminates all mid-frame `0M..26M` misses AND replaces `165 MB/s` `k2` full-chunk bloat.
pub(crate) fn reg2_watch_owns_buffer() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_default_on_bool(std::env::var("VICTORY_FED_REG2_WATCH").ok().as_deref())
    })
}

/// Narrow `2 MiB` Ring-1 top-down (`91M` / `109M`) `GetWriteWatch` band when `VICTORY_FED_ZERO_WATCH=1`.
/// Captures lazy worker writes in `[top, cap)` at 4 KiB precision without re-marking 2 MiB on every submit.
pub(crate) fn ring1_top_watch_owns_buffer() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        parse_default_on_bool(std::env::var("VICTORY_FED_RING1_TOP_WATCH").ok().as_deref())
    })
}

fn hot_hooks_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FED_HEAP_HOT_HOOKS").is_some_and(|v| v == "1"))
}

/// Optional residual Region-2/descriptor-table guard (`VICTORY_FED_DESC_TABLE_HOOK=1`, default OFF).
/// Skipped automatically if `0x04d9_efd0` / `0x04ee_c8e0` is already hooked (e.g. by P1-A Group 11
/// or W6), which can call [`on_desc_table_copy`] directly.
fn desc_table_hook_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        fed_heap::parse_bool_default_off(std::env::var("VICTORY_FED_DESC_TABLE_HOOK").ok().as_deref())
    })
}

/// Shared dirty-mark callback for RAGE 9 descriptor table copies (`0x04d9_efd0` / `0x04ee_c8e0`).
/// Exposed so Group-11 tablefill hooks (P1-A) can invoke it directly when both flags are ON.
#[inline]
pub fn on_desc_table_copy(dst: usize, len: usize) {
    if dst != 0 && len != 0 && fed_heap::is_enabled() {
        fed_heap::mark_range_excluding_bands(dst, len);
    }
}

/// Records the retiring Ring-1 bank VA right before `wrap_frameheap_flip` rotates banks so the
/// 1-bank `RING1_TOP_WATCH` optimizer drains the retiring bank once on the next submit.
#[inline]
pub(crate) fn note_ring1_pre_flip(retiring_bank_va: usize) {
    if retiring_bank_va != 0 {
        RING1_FLIP_DIRTY_BANK.store(retiring_bank_va, Ordering::Release);
    }
}

#[inline]
fn hook_bit_enabled(bit: u32) -> bool {
    (ACTIVE_HOOK_MASK.load(Ordering::Relaxed) & (1u32 << bit)) != 0
}

// ---------------------------------------------------------------------------
// Zero-Syscall `.data` Readers & 16-Slot Thread-Local Commit Cache
// ---------------------------------------------------------------------------

#[inline]
fn read_image_u32(rva: usize) -> Option<u32> {
    if !GLOBALS_OK.load(Ordering::Acquire) {
        return None;
    }
    let base = MAPPED_BASE.load(Ordering::Relaxed);
    let size = MAPPED_SIZE.load(Ordering::Relaxed);
    if base == 0 || rva.saturating_add(4) > size {
        return None;
    }
    let addr = base + rva;
    // SAFETY: `rva` lies inside mapped `.data`/`.bss` verified writable at `install()`.
    Some(unsafe {
        if addr.is_multiple_of(4) {
            AtomicU32::from_ptr(addr as *mut u32).load(Ordering::Acquire)
        } else {
            core::ptr::read_unaligned(addr as *const u32)
        }
    })
}

#[inline]
fn read_image_u64(rva: usize) -> Option<u64> {
    if !GLOBALS_OK.load(Ordering::Acquire) {
        return None;
    }
    let base = MAPPED_BASE.load(Ordering::Relaxed);
    let size = MAPPED_SIZE.load(Ordering::Relaxed);
    if base == 0 || rva.saturating_add(8) > size {
        return None;
    }
    let addr = base + rva;
    // SAFETY: `rva` lies inside mapped `.data`/`.bss` verified writable at `install()`.
    Some(unsafe {
        if addr.is_multiple_of(8) {
            AtomicU64::from_ptr(addr as *mut u64).load(Ordering::Acquire)
        } else {
            core::ptr::read_unaligned(addr as *const u64)
        }
    })
}

const TLS_COMMIT_SLOTS: usize = 16;

#[derive(Clone, Copy, Default)]
struct CommitSlot {
    lo: usize,
    hi: usize,
}

struct ThreadCommitCache {
    slots: [CommitSlot; TLS_COMMIT_SLOTS],
    next: usize,
}

impl ThreadCommitCache {
    const fn new() -> Self {
        Self {
            slots: [CommitSlot { lo: 0, hi: 0 }; TLS_COMMIT_SLOTS],
            next: 0,
        }
    }
}

std::thread_local! {
    static COMMIT_CACHE: UnsafeCell<ThreadCommitCache> = const { UnsafeCell::new(ThreadCommitCache::new()) };
}

#[inline]
fn safe_read_bytes<const N: usize>(addr: usize) -> Option<[u8; N]> {
    if N == 0 || !(MIN_USER_VA..MAX_USER_VA).contains(&addr) {
        return None;
    }
    let end = addr.checked_add(N)?;
    if end > MAX_USER_VA {
        return None;
    }
    if let Some((alloc_base, alloc_len)) = fed_heap::alloc_range()
        && addr >= alloc_base
        && end <= alloc_base.saturating_add(alloc_len)
    {
        let mut out = [0u8; N];
        // SAFETY: `[alloc_base, alloc_base + alloc_len)` is permanent `MEM_COMMIT | PAGE_READWRITE` private RAM.
        unsafe { core::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), N) };
        return Some(out);
    }

    let hit = COMMIT_CACHE.with(|cell| {
        // SAFETY: single-threaded non-reentrant borrow of thread-local cache.
        let cache = unsafe { &*cell.get() };
        cache.slots.iter().any(|s| s.lo != 0 && addr >= s.lo && end <= s.hi)
    });
    if hit {
        let mut out = [0u8; N];
        // SAFETY: verified committed readable private/image memory cached for this thread.
        unsafe { core::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), N) };
        return Some(out);
    }

    // Cold path: query OS once and cache the committed readable region.
    // SAFETY: `mbi` is plain data populated by `VirtualQuery`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { core::mem::zeroed() };
    // SAFETY: querying virtual memory state of our own process.
    let queried = unsafe {
        VirtualQuery(
            addr as *const c_void,
            &mut mbi,
            size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried == 0 || mbi.State != MEM_COMMIT {
        return None;
    }
    if (mbi.Protect & (PAGE_GUARD | PAGE_NOACCESS)) != 0 {
        return None;
    }
    let readable = matches!(
        mbi.Protect & 0xFF,
        PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE
    );
    if !readable {
        return None;
    }
    let reg_lo = mbi.BaseAddress as usize;
    let reg_hi = reg_lo.checked_add(mbi.RegionSize)?;
    if reg_hi >= end {
        COMMIT_CACHE.with(|cell| {
            // SAFETY: single-threaded update of thread-local cache.
            let cache = unsafe { &mut *cell.get() };
            let idx = cache.next & (TLS_COMMIT_SLOTS - 1);
            cache.slots[idx] = CommitSlot { lo: reg_lo, hi: reg_hi };
            cache.next = cache.next.wrapping_add(1);
        });
        let mut out = [0u8; N];
        // SAFETY: `[addr, end)` lies inside `[reg_lo, reg_hi)` verified committed & readable.
        unsafe { core::ptr::copy_nonoverlapping(addr as *const u8, out.as_mut_ptr(), N) };
        return Some(out);
    }
    let raw = read_safe_region(addr, N)?;
    let mut out = [0u8; N];
    out.copy_from_slice(&raw);
    Some(out)
}

#[inline]
fn safe_read_u32(addr: usize) -> Option<u32> {
    safe_read_bytes::<4>(addr).map(u32::from_le_bytes)
}

#[inline]
fn safe_read_u64(addr: usize) -> Option<u64> {
    safe_read_bytes::<8>(addr).map(u64::from_le_bytes)
}

// ---------------------------------------------------------------------------
// Pure Cursor-Diff Math (6 Double-Ended Constant Rings & 48B Bump/Instance Pools)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingCursorState {
    pub base: usize,
    pub bottom: u32,
    pub top: u32,
    /// Retiring bank VA already flushed by `wrap_frameheap_flip` (`k1`) so
    /// `harvest_rings_and_48b_pools()` does not re-emit `[prev.top, cap)` on bank flip.
    pub flipped_base: usize,
}

/// Computes up to two dirty `(addr, len)` spans (`bottom_span`, `top_span`) from a double-ended
/// RAGE 9 constant ring (`state = (top_u32 << 32) | bottom_u32`, `cap = ring_capacity_bytes`) and
/// returns the updated [`RingCursorState`].
pub fn diff_ring_cursor(
    prev: RingCursorState,
    cur_base: usize,
    cur_bottom: u32,
    cur_top: u32,
    cap: u32,
) -> (RingCursorState, Option<(usize, usize)>, Option<(usize, usize)>) {
    if cur_base == 0 || cap == 0 || cap as usize > FED_HEAP_TAIL_BYTES {
        return (prev, None, None);
    }
    let bottom = cur_bottom.min(cap);
    let top = cur_top.min(cap);

    if prev.base != cur_base {
        let next = RingCursorState {
            base: cur_base,
            bottom,
            top,
            flipped_base: 0,
        };
        let b_span = (bottom > 0).then_some((cur_base, bottom as usize));
        let t_span = (top < cap).then_some((
            cur_base.saturating_add(top as usize),
            (cap - top) as usize,
        ));
        return (next, b_span, t_span);
    }

    let prev_top = prev.top.min(cap);
    let reset_seen = bottom < prev.bottom || top > prev_top;
    let next = RingCursorState {
        base: cur_base,
        bottom,
        top,
        flipped_base: if reset_seen { 0 } else { prev.flipped_base },
    };

    let b_span = if bottom > prev.bottom {
        Some((
            cur_base.saturating_add(prev.bottom as usize),
            (bottom - prev.bottom) as usize,
        ))
    } else if bottom < prev.bottom && bottom > 0 {
        Some((cur_base, bottom as usize))
    } else {
        None
    };

    // In strict zero-watch mode (without narrow Ring-1 top watch), re-mark active `[top, cap)`
    // (<= 2 MiB) so lazy worker writes across mid-frame submits are not missed.
    let t_span = if zero_watch_enabled()
        && !ring1_top_watch_owns_buffer()
        && top < cap
        && (cap - top) <= (2 << 20)
    {
        Some((
            cur_base.saturating_add(top as usize),
            (cap - top) as usize,
        ))
    } else if top < prev_top {
        Some((
            cur_base.saturating_add(top as usize),
            (prev_top - top) as usize,
        ))
    } else if top > prev_top && top < cap {
        Some((
            cur_base.saturating_add(top as usize),
            (cap - top) as usize,
        ))
    } else {
        None
    };

    (next, b_span, t_span)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinearPoolCursor {
    pub base: usize,
    pub offset: u32,
}

/// Computes dirty `(addr, len)` delta for a monotonically advancing linear byte pool (`+0x77ae370`
/// or `+0x77ae2d0` scaled by 48B) across monotonic advances and frame resets.
pub fn diff_linear_pool(
    prev: LinearPoolCursor,
    cur_base: usize,
    cur_offset: u32,
    cap: u32,
) -> (LinearPoolCursor, Option<(usize, usize)>) {
    if cur_base == 0 || cap == 0 || cap as usize > FED_HEAP_TAIL_BYTES {
        return (prev, None);
    }
    let off = cur_offset.min(cap);
    let next = LinearPoolCursor {
        base: cur_base,
        offset: off,
    };
    if prev.base != cur_base || off < prev.offset {
        let span = (off > 0).then_some((cur_base, off as usize));
        (next, span)
    } else if off > prev.offset {
        (
            next,
            Some((
                cur_base.saturating_add(prev.offset as usize),
                (off - prev.offset) as usize,
            )),
        )
    } else {
        (next, None)
    }
}

#[derive(Default)]
struct HarvesterState {
    rings: [RingCursorState; 6],
    bump48: LinearPoolCursor,
    inst48: LinearPoolCursor,
}

static HARVEST_STATE: Mutex<HarvesterState> = Mutex::new(HarvesterState {
    rings: [RingCursorState {
        base: 0,
        bottom: 0,
        top: 0,
        flipped_base: 0,
    }; 6],
    bump48: LinearPoolCursor { base: 0, offset: 0 },
    inst48: LinearPoolCursor { base: 0, offset: 0 },
});

/// Claims ONLY the newly written bottom-up delta for ring `ring_idx` (`k0`, `wrap_cache_wb`)
/// under unified `HARVEST_STATE` and releases the lock before returning so callers can call
/// `emit()` without nesting `HARVEST_STATE` and `fed.state`.
pub(crate) fn claim_ring_bottom_span(
    ring_idx: usize,
    base: usize,
    len: usize,
) -> Option<(usize, usize)> {
    if ring_idx >= 6 || base == 0 || len == 0 {
        return None;
    }
    let new_bottom = len.min(FED_HEAP_TAIL_BYTES) as u32;
    let mut st = HARVEST_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let cur = &mut st.rings[ring_idx];
    if cur.base != base || cur.flipped_base == base {
        cur.base = base;
        cur.bottom = new_bottom;
        cur.top = u32::MAX;
        cur.flipped_base = 0;
        return Some((base, new_bottom as usize));
    }
    if new_bottom > cur.bottom {
        let lo = base.saturating_add(cur.bottom as usize);
        let delta = (new_bottom - cur.bottom) as usize;
        cur.bottom = new_bottom;
        Some((lo, delta))
    } else if new_bottom < cur.bottom {
        // Single-bank ring reset observed directly in `wrap_cache_wb`.
        cur.bottom = new_bottom;
        Some((base, new_bottom as usize))
    } else {
        None
    }
}

/// Claims ONLY the un-emitted pre-flip bottom/top deltas for ring `ring_idx` (`k1`,
/// `wrap_frameheap_flip`) under unified `HARVEST_STATE`, marks `flipped_base = base` so
/// subsequent `harvest_rings_and_48b_pools()` does not re-emit the retiring bank, and releases
/// the lock before returning.
pub(crate) fn claim_ring_flip_spans(
    ring_idx: usize,
    base: usize,
    bottom: usize,
    top: usize,
    cap: usize,
) -> (Option<(usize, usize)>, Option<(usize, usize)>) {
    if ring_idx >= 6 || base == 0 || cap == 0 || cap > FED_HEAP_TAIL_BYTES {
        return (None, None);
    }
    let cap_u32 = cap as u32;
    let clamped_bottom = bottom.min(cap) as u32;
    let clamped_top = top.min(cap) as u32;
    let mut st = HARVEST_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let prev = st.rings[ring_idx];

    let b_span = if prev.base == base && prev.flipped_base != base {
        if clamped_bottom > prev.bottom {
            Some((
                base.saturating_add(prev.bottom as usize),
                (clamped_bottom - prev.bottom) as usize,
            ))
        } else if clamped_bottom < prev.bottom && clamped_bottom > 0 {
            Some((base, clamped_bottom as usize))
        } else {
            None
        }
    } else {
        (clamped_bottom > 0).then_some((base, clamped_bottom as usize))
    };

    let t_span = (clamped_top < cap_u32).then_some((
        base.saturating_add(clamped_top as usize),
        (cap_u32 - clamped_top) as usize,
    ));

    st.rings[ring_idx] = RingCursorState {
        base,
        bottom: clamped_bottom,
        top: clamped_top,
        flipped_base: base,
    };
    (b_span, t_span)
}

/// Pure single-ring harvest step extracted for shared use by `harvest_rings_and_48b_pools()`
/// and unit tests: returns `(next_state, retiring_top_span, b_span, t_span)`.
fn harvest_ring_cursor_step(
    prev: RingCursorState,
    cur_base: usize,
    cur_bottom: u32,
    cur_top: u32,
    cap: u32,
    zw: bool,
) -> (
    RingCursorState,
    Option<(usize, usize)>,
    Option<(usize, usize)>,
    Option<(usize, usize)>,
) {
    let retiring_top = if zw
        && prev.base != 0
        && prev.base != cur_base
        && prev.base != prev.flipped_base
        && cap > 0
        && prev.top < cap
        && (cap - prev.top) <= (2 << 20)
    {
        Some((
            prev.base.saturating_add(prev.top as usize),
            (cap - prev.top) as usize,
        ))
    } else {
        None
    };
    let (next, s1, s2) = diff_ring_cursor(prev, cur_base, cur_bottom, cur_top, cap);
    (next, retiring_top, s1, s2)
}

fn harvest_rings_and_48b_pools() {
    if !GLOBALS_OK.load(Ordering::Acquire) {
        return;
    }

    // Refine Region-4 descriptor ceiling (`[+0x75df150]`) lazily as soon as RAGE initializes it.
    if !fed_heap::tracker().is_descriptor_region_seeded()
        && let Some(desc_va) = read_image_u64(RVA_REG4_DESC_BASE)
        && desc_va != 0
    {
        fed_heap::set_descriptor_region_start(desc_va as usize);
    }

    if !LAYOUT_LOGGED.load(Ordering::Relaxed)
        && let Some((tail_base, tail_len)) = fed_heap::tail_range()
        && let Some(reg2) = read_image_u64(RVA_REG2_BASE)
        && let Some(reg3) = read_image_u64(RVA_REG3_BASE)
        && let Some(reg4) = read_image_u64(RVA_REG4_DESC_BASE)
        && let Some(mat_va_chk) = read_image_u64(RVA_MAT_POOL_BASE)
        && reg2 != 0
        && reg3 != 0
        && reg4 != 0
        && mat_va_chk != 0
        && !LAYOUT_LOGGED.swap(true, Ordering::AcqRel)
    {
        let rel = |va: u64| -> isize { (va as usize).wrapping_sub(tail_base) as isize };
        let reg2_sz = read_image_u64(RVA_REG2_SIZE).unwrap_or(0);
        let bump_va = read_image_u64(RVA_BUMP_POOL48_BASE).unwrap_or(0);
        let bump_cap = read_image_u32(RVA_BUMP_POOL48_CAP).unwrap_or(0);
        let inst_va = read_image_u64(RVA_INST_POOL48_BASE).unwrap_or(0);
        let mat_va = read_image_u64(RVA_MAT_POOL_BASE).unwrap_or(0);
        let mat_lim = read_image_u32(RVA_MAT_POOL_LIMIT).unwrap_or(0);
        let g390_va = read_image_u64(RVA_GLOBAL_390_PTR).unwrap_or(0);
        let g390_sz = read_image_u64(RVA_GLOBAL_390_SIZE).unwrap_or(0);
        let mut ring_desc = String::new();
        for i in 0..6 {
            let rb = read_image_u64(RVA_RING_ACTIVE_BASES + i * 8).unwrap_or(0);
            let rc = read_image_u32(RVA_RING_CAPS + i * 4).unwrap_or(0);
            if i > 0 {
                ring_desc.push(',');
            }
            use std::fmt::Write;
            let _ = write!(&mut ring_desc, "r{i}:+{:#x}({:.1}M)/{}K", rel(rb), rel(rb) as f64 / 1048576.0, rc >> 10);
        }
        tracing::info!(
            "[NIGHT:FED_LAYOUT] tail={tail_base:#x} tail_mb={} dma_limit={:#x} \
             reg2=+{:#x}({:.1}M) reg2_sz={:#x} reg3=+{:#x}({:.1}M) reg4_desc=+{:#x}({:.1}M) \
             rings=[{ring_desc}] bump48=+{:#x}/{}K inst48=+{:#x} mat=+{:#x}({:.1}M)/{}K g390=+{:#x}/{}K",
            tail_len >> 20,
            fed_heap::dma_limit_bytes(),
            rel(reg2),
            rel(reg2) as f64 / 1048576.0,
            reg2_sz,
            rel(reg3),
            rel(reg3) as f64 / 1048576.0,
            rel(reg4),
            rel(reg4) as f64 / 1048576.0,
            rel(bump_va),
            bump_cap >> 10,
            rel(inst_va),
            rel(mat_va),
            rel(mat_va) as f64 / 1048576.0,
            (mat_lim as usize * 16) >> 10,
            rel(g390_va),
            g390_sz >> 10,
        );
        sync_registered_bands();
    }

    let mut ring_snaps = [(0usize, 0u32, 0u32, 0u32); 6];
    for (i, slot) in ring_snaps.iter_mut().enumerate() {
        let base_va = read_image_u64(RVA_RING_ACTIVE_BASES + i * 8).unwrap_or(0) as usize;
        let state = read_image_u64(RVA_RING_STATES + i * 8).unwrap_or(0);
        let cap = read_image_u32(RVA_RING_CAPS + i * 4).unwrap_or(0);
        let bottom = (state & 0xFFFF_FFFF) as u32;
        let top = (state >> 32) as u32;
        *slot = (base_va, bottom, top, cap);
    }

    let bump_base = read_image_u64(RVA_BUMP_POOL48_BASE).unwrap_or(0) as usize;
    let bump_cap = read_image_u32(RVA_BUMP_POOL48_CAP).unwrap_or(0);
    let bump_off = read_image_u32(RVA_BUMP_POOL48_OFF).unwrap_or(0);

    let inst_base = read_image_u64(RVA_INST_POOL48_BASE).unwrap_or(0) as usize;
    let inst_cnt = read_image_u32(RVA_INST_POOL48_COUNT).unwrap_or(0);
    let inst_bytes = inst_cnt.saturating_mul(48);

    let mut pending_spans: [(usize, usize); 20] = [(0, 0); 20];
    let mut n_spans = 0usize;
    let zw = zero_watch_enabled();
    {
        let mut st = HARVEST_STATE.lock().unwrap_or_else(|e| e.into_inner());
        for (i, &(b, bot, top, cap)) in ring_snaps.iter().enumerate() {
            let (next, s_retiring, s1, s2) =
                harvest_ring_cursor_step(st.rings[i], b, bot, top, cap, zw);
            st.rings[i] = next;
            if let Some(sp) = s_retiring
                && n_spans < pending_spans.len()
            {
                pending_spans[n_spans] = sp;
                n_spans += 1;
            }
            if let Some(sp) = s1
                && n_spans < pending_spans.len()
            {
                pending_spans[n_spans] = sp;
                n_spans += 1;
            }
            if let Some(sp) = s2
                && n_spans < pending_spans.len()
            {
                pending_spans[n_spans] = sp;
                n_spans += 1;
            }
        }
        let (next_bump, s_bump) = diff_linear_pool(st.bump48, bump_base, bump_off, bump_cap);
        st.bump48 = next_bump;
        if let Some(sp) = s_bump
            && n_spans < pending_spans.len()
        {
            pending_spans[n_spans] = sp;
            n_spans += 1;
        }
        let inst_cap = inst_bytes.max(st.inst48.offset);
        let (next_inst, s_inst) = diff_linear_pool(st.inst48, inst_base, inst_bytes, inst_cap);
        st.inst48 = next_inst;
        if let Some(sp) = s_inst
            && n_spans < pending_spans.len()
        {
            pending_spans[n_spans] = sp;
            n_spans += 1;
        }
    }

    for &(addr, len) in &pending_spans[..n_spans] {
        fed_heap::mark_range_excluding_bands(addr, len);
    }
}

std::thread_local! {
    static TLS_LAST_CTX_ARENA: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Fast TLS-cached registration of active graphics/compute context arenas (`ctx`) from Group-20
/// kick hooks so mid-frame `harvest_known_ctx_arenas()` sees every `ctx` without enabling
/// 30M-call `gfx_arena_refill` detours.
pub(crate) fn register_ctx_arena(arena_ptr: usize) {
    if !(MIN_USER_VA..MAX_USER_VA).contains(&arena_ptr) {
        return;
    }
    let seen_before = TLS_LAST_CTX_ARENA.with(|c| {
        if c.get() == arena_ptr {
            true
        } else {
            c.set(arena_ptr);
            false
        }
    });
    if !seen_before {
        for slot in &KNOWN_CTX_ARENAS {
            let cur = slot.load(Ordering::Relaxed);
            if cur == arena_ptr {
                break;
            }
            if cur == 0
                && slot
                    .compare_exchange(0, arena_ptr, Ordering::Release, Ordering::Relaxed)
                    .is_ok()
            {
                break;
            }
        }
    }
}

fn note_and_mark_ctx_arena(arena_ptr: usize) {
    register_ctx_arena(arena_ptr);
    mark_arena_active_chunk(arena_ptr);
}

fn mark_arena_active_chunk(arena_ptr: usize) {
    if !(MIN_USER_VA..MAX_USER_VA).contains(&arena_ptr) {
        return;
    }
    if crate::larp_hooks::g20_installed() {
        // Deduplicated downward Region-2 tail `[cur, prev_tail)` via shared `R2_POOL.tails`.
        unsafe {
            let _ = crate::larp_hooks::emit_active_ctx_tail(arena_ptr);
        }
        return;
    }
    let Some(reg2_base) = read_image_u64(RVA_REG2_BASE).map(|v| v as usize) else {
        return;
    };
    let Some(reg3_base) = read_image_u64(RVA_REG3_BASE).map(|v| v as usize) else {
        return;
    };
    if reg2_base == 0 || reg3_base <= reg2_base {
        return;
    }
    let raw_chunk_sz = read_image_u32(RVA_REG2_CHUNK_SIZE).unwrap_or(131_072) as usize;
    let chunk_sz = raw_chunk_sz.clamp(4096, 262_144);
    let Some(chunk_obj) = safe_read_u64(arena_ptr.wrapping_add(0x88)).map(|v| v as usize) else {
        return;
    };
    let Some(cur_va) = safe_read_u64(arena_ptr.wrapping_add(0x90)).map(|v| v as usize) else {
        return;
    };
    let chunk_va = if (MIN_USER_VA..MAX_USER_VA).contains(&chunk_obj) {
        safe_read_u64(chunk_obj.wrapping_add(0x10)).unwrap_or(0) as usize
    } else {
        0
    };
    let probe_va = if cur_va >= reg2_base && cur_va < reg3_base {
        cur_va
    } else if chunk_va >= reg2_base && chunk_va < reg3_base {
        chunk_va
    } else {
        return;
    };
    let rel = probe_va - reg2_base;
    let chunk_start = reg2_base + (rel / chunk_sz) * chunk_sz;
    let chunk_end = (chunk_start + chunk_sz).min(reg3_base);
    if cur_va >= chunk_start && cur_va < chunk_end {
        fed_heap::mark_range(cur_va, chunk_end - cur_va);
    } else {
        fed_heap::mark_range(chunk_start, chunk_end - chunk_start);
    }
}

fn harvest_known_ctx_arenas() {
    for slot in &KNOWN_CTX_ARENAS {
        let arena_ptr = slot.load(Ordering::Acquire);
        if arena_ptr == 0 {
            break;
        }
        mark_arena_active_chunk(arena_ptr);
    }
}

fn watch_private_subslice(start_va: usize, byte_len: usize, seeded_latch: &AtomicBool) -> u64 {
    if start_va == 0 || byte_len == 0 {
        return 0;
    }
    let Some((tail_base, tail_len)) = fed_heap::tail_range() else {
        return 0;
    };
    let heap_end = tail_base.saturating_add(tail_len);
    let lo = start_va.max(tail_base) & !(OS_PAGE_BYTES - 1);
    let hi = start_va
        .saturating_add(byte_len)
        .min(heap_end)
        .next_multiple_of(OS_PAGE_BYTES)
        .min(heap_end);
    if hi <= lo {
        return 0;
    }

    if !seeded_latch.swap(true, Ordering::AcqRel) {
        // Initial registration already seeded the whole heap; synchronize OS write-watch baseline.
        unsafe {
            let _ = ResetWriteWatch(lo as *const c_void, hi - lo);
        }
        fed_heap::mark_range(lo, hi - lo);
        return ((hi - lo) / OS_PAGE_BYTES) as u64;
    }

    const BATCH: usize = 512;
    let mut addrs = [core::mem::MaybeUninit::<*mut c_void>::uninit(); BATCH];
    let mut cursor = lo;
    let mut total_pages = 0u64;

    while cursor < hi {
        let mut count = BATCH;
        let mut gran = 0u32;
        let rc = unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                cursor as *const c_void,
                hi - cursor,
                addrs.as_mut_ptr().cast::<*mut c_void>(),
                &mut count,
                &mut gran,
            )
        };
        if rc != 0 || count == 0 {
            break;
        }
        let count = count.min(BATCH);
        let page_sz = (gran as usize).max(OS_PAGE_BYTES);
        for slot in &addrs[..count] {
            // SAFETY: `GetWriteWatch` initialized `addrs[..count]`.
            let va = unsafe { slot.assume_init_read() } as usize;
            if va >= lo && va < hi {
                fed_heap::mark_range(va, page_sz.min(hi - va));
                total_pages += 1;
            }
        }
        if count < BATCH {
            break;
        }
        // SAFETY: `count == BATCH > 0`, so `addrs[count - 1]` was initialized by `GetWriteWatch`.
        let next = (unsafe { addrs[count - 1].assume_init_read() } as usize).saturating_add(page_sz);
        if next <= cursor {
            break;
        }
        cursor = next;
    }
    total_pages
}

/// Synchronizes the active `GetWriteWatch`-owned intervals into `victory_core::fed_heap`'s
/// `BandExclusionTable`. Fast no-op under read lock once steady-state bands are seeded.
fn sync_registered_bands() {
    if !fed_heap::band_exclusion_enabled() || !GLOBALS_OK.load(Ordering::Acquire) {
        return;
    }
    let mut bands = [(0usize, 0usize); 8];
    let mut n_bands = 0usize;
    let mut push_band = |lo: usize, hi: usize| {
        if lo < hi && n_bands < bands.len() {
            bands[n_bands] = (lo, hi);
            n_bands += 1;
        }
    };

    if zero_watch_enabled() {
        if reg2_watch_owns_buffer()
            && let Some(reg2_base) = read_image_u64(RVA_REG2_BASE)
            && reg2_base != 0
        {
            let reg2_len = match (read_image_u64(RVA_REG3_BASE), read_image_u64(RVA_REG2_SIZE)) {
                (Some(r3), _) if r3 > reg2_base => (r3 - reg2_base) as usize,
                (_, Some(sz)) if sz > 0 => sz as usize,
                _ => 0,
            }
            .min(FED_HEAP_TAIL_BYTES);
            if reg2_len > 0 {
                let lo = reg2_base as usize;
                push_band(lo, lo.saturating_add(reg2_len));
            }
        }
        if ring1_top_watch_owns_buffer() {
            let cap = read_image_u32(RVA_RING_CAPS + 4).unwrap_or(0) as usize;
            let cnt = read_image_u32(RVA_RING_COUNTS + 4).unwrap_or(0).clamp(1, 2) as usize;
            if cap > 0 && cap <= FED_HEAP_TAIL_BYTES {
                let tail_win = (2 << 20).min(cap);
                for b in 0..cnt {
                    let bank_va = read_image_u64(RVA_RING_BANKS + (3 + b) * 8).unwrap_or(0) as usize;
                    if bank_va != 0 {
                        let lo = bank_va.saturating_add(cap - tail_win);
                        push_band(lo, bank_va.saturating_add(cap));
                    }
                }
            }
        }
        if g390_watch_owns_buffer()
            && let (Some(g390_va), Some(g390_sz)) = (
                read_image_u64(RVA_GLOBAL_390_PTR).map(|v| v as usize),
                read_image_u64(RVA_GLOBAL_390_SIZE).map(|v| v as usize),
            )
            && g390_va != 0
            && g390_sz != 0
            && g390_sz <= FED_HEAP_TAIL_BYTES
        {
            push_band(g390_va, g390_va.saturating_add(g390_sz));
        }
    } else if !(fed_heap::mode() == FedHeapMode::Live && unified_watch_enabled()) {
        if watch_reg2_enabled()
            && let Some(reg2_base) = read_image_u64(RVA_REG2_BASE)
            && reg2_base != 0
        {
            let reg2_len = match (read_image_u64(RVA_REG3_BASE), read_image_u64(RVA_REG2_SIZE)) {
                (Some(r3), _) if r3 > reg2_base => (r3 - reg2_base) as usize,
                (_, Some(sz)) if sz > 0 => sz as usize,
                _ => 0,
            }
            .min(FED_HEAP_TAIL_BYTES);
            if reg2_len > 0 {
                let lo = reg2_base as usize;
                push_band(lo, lo.saturating_add(reg2_len));
            }
        }
        if watch_g390_enabled()
            && let (Some(g390_va), Some(g390_sz)) = (
                read_image_u64(RVA_GLOBAL_390_PTR).map(|v| v as usize),
                read_image_u64(RVA_GLOBAL_390_SIZE).map(|v| v as usize),
            )
            && g390_va != 0
            && g390_sz != 0
            && g390_sz <= FED_HEAP_TAIL_BYTES
        {
            push_band(g390_va, g390_va.saturating_add(g390_sz));
        }
    }

    if n_bands > 0 {
        fed_heap::register_bands(&bands[..n_bands]);
    }
}

/// Pre-submit callback invoked automatically by `victory_core::fed_heap::drain_dirty_spans_for_submit`.
pub fn harvest_before_submit() {
    let _harvest_guard = victory_core::larp_bus::enter_submit_harvest();
    fed_heap::note_cursor_harvest();
    let cur_mode = fed_heap::mode();

    // Pure producer-hook mode (`VICTORY_FED_ZERO_WATCH=1`): zero full-heap `GetWriteWatch` across
    // 162.5 MiB (Region 2, Rings 0..5, Materials, 48B pools). Covers `g390` (11.48 MiB) via one
    // narrow `GetWriteWatch` band matching `larp.exe` (`0001400e5ff0:436-452`) unless
    // `VICTORY_FED_G390_WATCH=0` requests strict 0-watch full-`g390` marking.
    if zero_watch_enabled() {
        if GLOBALS_OK.load(Ordering::Acquire)
            && !fed_heap::tracker().is_descriptor_region_seeded()
            && let Some(desc_va) = read_image_u64(RVA_REG4_DESC_BASE)
            && desc_va != 0
        {
            fed_heap::set_descriptor_region_start(desc_va as usize);
        }
        sync_registered_bands();
        harvest_rings_and_48b_pools();
        if reg2_watch_owns_buffer()
            && let Some(reg2_base) = read_image_u64(RVA_REG2_BASE)
            && reg2_base != 0
        {
            let reg2_len = match (read_image_u64(RVA_REG3_BASE), read_image_u64(RVA_REG2_SIZE)) {
                (Some(r3), _) if r3 > reg2_base => (r3 - reg2_base) as usize,
                (_, Some(sz)) if sz > 0 => sz as usize,
                _ => 0,
            }
            .min(FED_HEAP_TAIL_BYTES);
            if reg2_len > 0 {
                let r2_pages = watch_private_subslice(reg2_base as usize, reg2_len, &REG2_WATCH_SEEDED);
                fed_heap::note_mat_watch_pages(r2_pages);
            }
        } else {
            harvest_known_ctx_arenas();
        }
        if ring1_top_watch_owns_buffer() {
            let cap = read_image_u32(RVA_RING_CAPS + 4).unwrap_or(0) as usize;
            let cnt = read_image_u32(RVA_RING_COUNTS + 4).unwrap_or(0).clamp(1, 2) as usize;
            if cap > 0 && cap <= FED_HEAP_TAIL_BYTES {
                let tail_win = (2 << 20).min(cap);
                let latches = [&RING1_TOP_B0_SEEDED, &RING1_TOP_B1_SEEDED];
                let active_r1 = read_image_u64(RVA_RING_ACTIVE_BASES + 8).unwrap_or(0) as usize;
                let retiring_r1 = RING1_FLIP_DIRTY_BANK.swap(0, Ordering::AcqRel);
                for b in 0..cnt {
                    let bank_va = read_image_u64(RVA_RING_BANKS + (3 + b) * 8).unwrap_or(0) as usize;
                    if bank_va != 0 {
                        // Always seed each bank once; afterward only watch the active bank
                        // (plus any retiring bank just flipped by `wrap_frameheap_flip`).
                        let need_watch = !latches[b].load(Ordering::Relaxed)
                            || active_r1 == 0
                            || bank_va == active_r1
                            || bank_va == retiring_r1;
                        if need_watch {
                            let p = watch_private_subslice(
                                bank_va.saturating_add(cap - tail_win),
                                tail_win,
                                latches[b],
                            );
                            fed_heap::note_mat_watch_pages(p);
                        }
                    }
                }
            }
        }
        if let (Some(g390_va), Some(g390_sz)) = (
            read_image_u64(RVA_GLOBAL_390_PTR).map(|v| v as usize),
            read_image_u64(RVA_GLOBAL_390_SIZE).map(|v| v as usize),
        ) && g390_va != 0
            && g390_sz != 0
            && g390_sz <= FED_HEAP_TAIL_BYTES
        {
            if g390_watch_owns_buffer() {
                let pages = watch_private_subslice(g390_va, g390_sz, &G390_WATCH_SEEDED);
                fed_heap::note_mat_watch_pages(pages);
            } else {
                fed_heap::mark_range(g390_va, g390_sz);
            }
        }
        return;
    }

    // Fast path in `Live` mode (`VICTORY_FED_UNIFIED_WATCH=1`, default ON): replace 5 separate
    // `GetWriteWatch` syscalls + `HARVEST_STATE` Mutex + 64 KiB arena over-marking with ONE single
    // `GetWriteWatch` call across `[tail_base, tail_base + dma_limit)`.
    if cur_mode == FedHeapMode::Live && unified_watch_enabled() {
        if GLOBALS_OK.load(Ordering::Acquire) {
            if !fed_heap::tracker().is_descriptor_region_seeded()
                && let Some(desc_va) = read_image_u64(RVA_REG4_DESC_BASE)
                && desc_va != 0
            {
                fed_heap::set_descriptor_region_start(desc_va as usize);
            }
            if !LAYOUT_LOGGED.load(Ordering::Relaxed) {
                harvest_rings_and_48b_pools();
            }
        }
        if let Some((tail_base, _)) = fed_heap::tail_range() {
            let dma_lim = fed_heap::dma_limit_bytes();
            let pages = watch_private_subslice(tail_base, dma_lim, &FULL_TAIL_WATCH_SEEDED);
            fed_heap::note_mat_watch_pages(pages);
        }
        return;
    }

    harvest_rings_and_48b_pools();
    harvest_known_ctx_arenas();

    // Surgical single-VAD sub-slice harvesters (active in `On`, `Verify`, and legacy `Live`).
    if matches!(cur_mode, FedHeapMode::On | FedHeapMode::Verify | FedHeapMode::Live) {
        if watch_mat_enabled()
            && let (Some(mat_base), Some(limit_16b)) =
                (read_image_u64(RVA_MAT_POOL_BASE), read_image_u32(RVA_MAT_POOL_LIMIT))
            && mat_base != 0
            && limit_16b != 0
        {
            let mat_bytes = (limit_16b as usize).saturating_mul(16).min(32 << 20);
            let pages = watch_private_subslice(mat_base as usize, mat_bytes, &MAT_WATCH_SEEDED);
            fed_heap::note_mat_watch_pages(pages);
            // Also watch the 11 MiB Region-3 sub-band (`63..74 MiB`: `[mat_end, reg4_desc)`)
            // identified by `POST-1/2` `miss_mb=[63M:1751]`.
            let mat_end = (mat_base as usize).saturating_add(mat_bytes);
            if let Some(reg4) = read_image_u64(RVA_REG4_DESC_BASE)
                && (reg4 as usize) > mat_end
            {
                let gap_len = ((reg4 as usize) - mat_end).min(16 << 20);
                let gap_pages = watch_private_subslice(mat_end, gap_len, &GAP63_WATCH_SEEDED);
                fed_heap::note_mat_watch_pages(gap_pages);
            }
        }

        if watch_reg2_enabled()
            && let Some(reg2_base) = read_image_u64(RVA_REG2_BASE)
            && reg2_base != 0
        {
            let reg2_len = match (read_image_u64(RVA_REG3_BASE), read_image_u64(RVA_REG2_SIZE)) {
                (Some(r3), _) if r3 > reg2_base => (r3 - reg2_base) as usize,
                (_, Some(sz)) if sz > 0 => sz as usize,
                _ => 0,
            }
            .min(FED_HEAP_TAIL_BYTES);
            if reg2_len > 0 {
                let reg2_pages = watch_private_subslice(reg2_base as usize, reg2_len, &REG2_WATCH_SEEDED);
                fed_heap::note_mat_watch_pages(reg2_pages);
            }
        }

        // Cover multi-buffered Ring 1 (`74..110M`, 2x18 MiB), Ring 2 (`110..117.5M`, 3x2.5 MiB),
        // and Ring 3 (`117.5..147.5M`, 3x10 MiB) across all banks so delayed worker writes and
        // bank-flip tails are captured at exact 4 KiB precision with zero over-marking.
        if watch_rings_enabled()
            && let Some((tail_base, tail_len)) = fed_heap::tail_range()
        {
            let heap_end = tail_base.saturating_add(tail_len);
            let mut band_lo = usize::MAX;
            let mut band_hi = 0usize;
            for ring_idx in 1..=3usize {
                let cap = read_image_u32(RVA_RING_CAPS + ring_idx * 4).unwrap_or(0) as usize;
                let cnt = read_image_u32(RVA_RING_COUNTS + ring_idx * 4)
                    .unwrap_or(0)
                    .clamp(1, 3) as usize;
                if cap == 0 || cap > FED_HEAP_TAIL_BYTES {
                    continue;
                }
                for b in 0..cnt {
                    let bank_va = read_image_u64(RVA_RING_BANKS + (ring_idx * 3 + b) * 8)
                        .unwrap_or(0) as usize;
                    if bank_va >= tail_base && bank_va < heap_end {
                        band_lo = band_lo.min(bank_va);
                        band_hi = band_hi.max(bank_va.saturating_add(cap).min(heap_end));
                    }
                }
            }
            if band_hi > band_lo {
                let r_pages = watch_private_subslice(band_lo, band_hi - band_lo, &RINGS123_WATCH_SEEDED);
                fed_heap::note_mat_watch_pages(r_pages);
            }
        }

        // Cover `g390` (`+0x77ae390`, `158.5..170.0M`, `11.5 MiB` — `164M/166M/167M` in `POST-3`)
        // at exact 4 KiB granularity instead of blindly uploading 11.5 MiB at frame end.
        if watch_g390_enabled()
            && let (Some(g_ptr), Some(g_sz)) = (
                read_image_u64(RVA_GLOBAL_390_PTR),
                read_image_u64(RVA_GLOBAL_390_SIZE),
            )
            && g_ptr != 0
            && g_sz > 0
            && (g_sz as usize) <= FED_HEAP_TAIL_BYTES
        {
            let g_pages = watch_private_subslice(g_ptr as usize, g_sz as usize, &G390_WATCH_SEEDED);
            fed_heap::note_mat_watch_pages(g_pages);
        }
    }
}

// ---------------------------------------------------------------------------
// 100% Fiber-Safe Entry-Only Callbacks (Immutable `&Regs` — `r.ret` NEVER Touched!)
// ---------------------------------------------------------------------------

unsafe extern "C" fn on_ring_flip_a_before(_regs: *mut Regs) {
    if !FED_RING_FLIP_A_HOOK.is_enabled() || !hook_bit_enabled(0) || !fed_heap::is_enabled() {
        FED_RING_FLIP_A_HOOK.record_call(false, None);
        return;
    }
    if !(fed_heap::mode() == FedHeapMode::Live && unified_watch_enabled() && !zero_watch_enabled()) {
        harvest_rings_and_48b_pools();
    }
    FED_RING_FLIP_A_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_ring_flip_b_before(_regs: *mut Regs) {
    if !FED_RING_FLIP_B_HOOK.is_enabled() || !hook_bit_enabled(1) || !fed_heap::is_enabled() {
        FED_RING_FLIP_B_HOOK.record_call(false, None);
        return;
    }
    if !(fed_heap::mode() == FedHeapMode::Live && unified_watch_enabled() && !zero_watch_enabled()) {
        harvest_rings_and_48b_pools();
    }
    FED_RING_FLIP_B_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_flush_rings_390_before(_regs: *mut Regs) {
    if !FED_FLUSH_RINGS_HOOK.is_enabled() || !hook_bit_enabled(2) || !fed_heap::is_enabled() {
        FED_FLUSH_RINGS_HOOK.record_call(false, None);
        return;
    }
    if !(fed_heap::mode() == FedHeapMode::Live && unified_watch_enabled() && !zero_watch_enabled()) {
        harvest_rings_and_48b_pools();
    }
    // Do NOT blindly mark the full 11.5 MiB `g390` buffer here: `G390_WATCH` / unified watch
    // captures exact dirty 4 KiB pages without wasting 11.5 MiB/frame DMA.
    FED_FLUSH_RINGS_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_pool48_reset_before(_regs: *mut Regs) {
    if !FED_POOL48_RESET_HOOK.is_enabled() || !hook_bit_enabled(3) || !fed_heap::is_enabled() {
        FED_POOL48_RESET_HOOK.record_call(false, None);
        return;
    }
    if !(fed_heap::mode() == FedHeapMode::Live && unified_watch_enabled() && !zero_watch_enabled()) {
        harvest_rings_and_48b_pools();
    }
    FED_POOL48_RESET_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_bump_pool48_before(regs: *mut Regs) {
    if !FED_BUMP_POOL48_HOOK.is_enabled() || !hook_bit_enabled(4) || !fed_heap::is_enabled() {
        FED_BUMP_POOL48_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x01f96090` (`ecx = count_48b`).
    let r = unsafe { &*regs };
    let bytes = ((r.rcx & 0xFFFF_FFFF) as usize).saturating_mul(48);
    if bytes > 0
        && let (Some(base_va), Some(cap), Some(off)) = (
            read_image_u64(RVA_BUMP_POOL48_BASE),
            read_image_u32(RVA_BUMP_POOL48_CAP),
            read_image_u32(RVA_BUMP_POOL48_OFF),
        )
        && base_va != 0
        && (off as usize).saturating_add(bytes) <= (cap as usize)
    {
        fed_heap::mark_range((base_va as usize).saturating_add(off as usize), bytes);
    }
    FED_BUMP_POOL48_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_record48_rebuild_before(_regs: *mut Regs) {
    if !FED_RECORD48_HOOK.is_enabled() || !hook_bit_enabled(5) || !fed_heap::is_enabled() {
        FED_RECORD48_HOOK.record_call(false, None);
        return;
    }
    if let (Some(inst_base), Some(cnt)) = (
        read_image_u64(RVA_INST_POOL48_BASE),
        read_image_u32(RVA_INST_POOL48_COUNT),
    ) && inst_base != 0
    {
        let bytes = ((cnt as usize).saturating_add(64)).saturating_mul(48);
        fed_heap::mark_range(inst_base as usize, bytes.min(16 << 20));
    }
    FED_RECORD48_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_mat_const_alloc_before(regs: *mut Regs) {
    if !FED_MAT_ALLOC_HOOK.is_enabled() || !hook_bit_enabled(6) || !fed_heap::is_enabled() {
        FED_MAT_ALLOC_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x000f9f00` (`rdx = req_bytes`).
    let r = unsafe { &*regs };
    let blocks = ((r.rdx.wrapping_add(15)) >> 4) as i32;
    let aligned = if blocks > 0 {
        (blocks as usize).saturating_mul(16)
    } else {
        0
    };
    if aligned > 0
        && let (Some(base_va), Some(cursor), Some(limit)) = (
            read_image_u64(RVA_MAT_POOL_BASE),
            read_image_u32(RVA_MAT_POOL_CURSOR),
            read_image_u32(RVA_MAT_POOL_LIMIT),
        )
        && base_va != 0
        && cursor < limit
    {
        fed_heap::mark_range(
            (base_va as usize).saturating_add((cursor as usize).saturating_mul(16)),
            aligned,
        );
    }
    FED_MAT_ALLOC_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_clwb_flush_range_before(regs: *mut Regs) {
    if !FED_CLWB_FLUSH_HOOK.is_enabled() || !hook_bit_enabled(7) || !fed_heap::is_enabled() {
        FED_CLWB_FLUSH_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x04e4b670` (`rcx = ptr`, `rdx = len`).
    let r = unsafe { &*regs };
    let len = r.rdx as usize;
    if len > 0 && len <= FED_HEAP_TAIL_BYTES {
        fed_heap::mark_range(r.rcx as usize, len);
    }
    FED_CLWB_FLUSH_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_gfx_arena_refill_before(regs: *mut Regs) {
    if !FED_GFX_ARENA_HOOK.is_enabled() || !hook_bit_enabled(8) || !fed_heap::is_enabled() {
        FED_GFX_ARENA_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x04d9f450` (`rcx = &ctx[+0x12780]`).
    let r = unsafe { &*regs };
    note_and_mark_ctx_arena(r.rcx as usize);
    FED_GFX_ARENA_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_cs_arena_refill_before(regs: *mut Regs) {
    if !FED_CS_ARENA_HOOK.is_enabled() || !hook_bit_enabled(9) || !fed_heap::is_enabled() {
        FED_CS_ARENA_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x04e32460` (`rcx = &ctx[+0x12300]`).
    let r = unsafe { &*regs };
    note_and_mark_ctx_arena(r.rcx as usize);
    FED_CS_ARENA_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_dyn_stream_grow_before(regs: *mut Regs) {
    if !FED_DYN_GROW_HOOK.is_enabled() || !hook_bit_enabled(10) || !fed_heap::is_enabled() {
        FED_DYN_GROW_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x0517a480` (`rcx = &ctx[+0x12780]`).
    let r = unsafe { &*regs };
    note_and_mark_ctx_arena(r.rcx as usize);
    FED_DYN_GROW_HOOK.record_call(true, None);
}

/// Computes `(start, len)` for an immediate-mode vertex stream backward mark from `end_ptr`.
/// When `reg2_watch_on` is `true`, clamps backward span to `16 KiB` (larger bursts are caught
/// by `REG2_WATCH`); when `false`, expands up to `512 KiB` and clamps `start >= reg2_base`
/// whenever `end_ptr >= reg2_base` so it never underflows into Regions 0/1.
#[inline]
pub fn compute_imm_back_span(
    end_ptr: usize,
    vtx_cnt: usize,
    reg2_base: usize,
    reg2_watch_on: bool,
) -> (usize, usize) {
    let max_imm = if reg2_watch_on { 16_384 } else { 524_288 };
    let span_back = vtx_cnt.saturating_mul(64).clamp(1024, max_imm);
    let raw_start = end_ptr.saturating_sub(span_back);
    let start = if reg2_base != 0 && end_ptr >= reg2_base {
        raw_start.max(reg2_base)
    } else {
        raw_start
    };
    (start, end_ptr.saturating_sub(start))
}

#[inline]
fn mark_immediate_stream_for_ctx(ctx: usize) {
    if let Some(slot_idx) = safe_read_u32(ctx.wrapping_add(0x12190))
        && (slot_idx as usize) < 16
    {
        let idx = slot_idx as usize;
        if let Some(end_ptr) = read_image_u64(RVA_IMM_VTX_PTR_ARR + idx * 8)
            && end_ptr != 0
        {
            let vtx_cnt = read_image_u32(RVA_IMM_VTX_COUNT_ARR + idx * 4).unwrap_or(1) as usize;
            let reg2_base = read_image_u64(RVA_REG2_BASE).unwrap_or(0) as usize;
            let (start, len) = compute_imm_back_span(
                end_ptr as usize,
                vtx_cnt,
                reg2_base,
                reg2_watch_owns_buffer(),
            );
            if len > 0 {
                fed_heap::mark_range(start, len);
            }
        }
    }
}

unsafe extern "C" fn on_grc_end_imm_before(regs: *mut Regs) {
    if !FED_GRC_END_HOOK.is_enabled() || !hook_bit_enabled(11) || !fed_heap::is_enabled() {
        FED_GRC_END_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x002aacf0` (`rcx = ctx`, post-write).
    let r = unsafe { &*regs };
    mark_immediate_stream_for_ctx(r.rcx as usize);
    FED_GRC_END_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_grc_commit_imm_before(regs: *mut Regs) {
    if !FED_GRC_COMMIT_HOOK.is_enabled() || !hook_bit_enabled(12) || !fed_heap::is_enabled() {
        FED_GRC_COMMIT_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x0517a220` (`rcx = ctx`, post-write).
    let r = unsafe { &*regs };
    mark_immediate_stream_for_ctx(r.rcx as usize);
    FED_GRC_COMMIT_HOOK.record_call(true, None);
}

#[inline]
fn mark_submit_args_ctx(ctx: usize) {
    if let Some(buf) = safe_read_bytes::<0x70>(ctx) {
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
            fed_heap::mark_range(f68, cnt.saturating_mul(4).min(1 << 20));
        }
    }
}

unsafe extern "C" fn on_submit_args_a_before(regs: *mut Regs) {
    if !FED_SUBMIT_ARGS_A_HOOK.is_enabled() || !hook_bit_enabled(13) || !fed_heap::is_enabled() {
        FED_SUBMIT_ARGS_A_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x0038fd30` (`rdx = ctx`).
    let r = unsafe { &*regs };
    mark_submit_args_ctx(r.rdx as usize);
    FED_SUBMIT_ARGS_A_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_submit_args_b_before(regs: *mut Regs) {
    if !FED_SUBMIT_ARGS_B_HOOK.is_enabled() || !hook_bit_enabled(14) || !fed_heap::is_enabled() {
        FED_SUBMIT_ARGS_B_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x035b7830` (`rdx = ctx`).
    let r = unsafe { &*regs };
    mark_submit_args_ctx(r.rdx as usize);
    FED_SUBMIT_ARGS_B_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_drawpacket_build_before(regs: *mut Regs) {
    if !FED_DRAWPACKET_HOOK.is_enabled() || !hook_bit_enabled(15) || !fed_heap::is_enabled() {
        FED_DRAWPACKET_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x051fc140` (`r8 = ctx`).
    let r = unsafe { &*regs };
    let ctx = r.r8 as usize;
    if let Some(cnt) = safe_read_u32(ctx.wrapping_add(0x50)) {
        let n = (cnt as usize).clamp(1, 65_536);
        if let Some(p58) = safe_read_u64(ctx.wrapping_add(0x58)) {
            fed_heap::mark_range(p58 as usize, n.saturating_mul(20));
        }
        if let Some(p88) = safe_read_u64(ctx.wrapping_add(0x88)) {
            fed_heap::mark_range(p88 as usize, n.saturating_mul(16));
        }
    }
    FED_DRAWPACKET_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_queue_dispatch_before(_regs: *mut Regs) {
    if !FED_QUEUE_DISPATCH_HOOK.is_enabled() || !hook_bit_enabled(16) || !fed_heap::is_enabled() {
        FED_QUEUE_DISPATCH_HOOK.record_call(false, None);
        return;
    }
    harvest_rings_and_48b_pools();
    harvest_known_ctx_arenas();
    FED_QUEUE_DISPATCH_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_dyn_vb_ib_refill_before(regs: *mut Regs) {
    if !FED_DYN_VB_IB_HOOK.is_enabled() || !hook_bit_enabled(17) || !fed_heap::is_enabled() {
        FED_DYN_VB_IB_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x0517a290` (`rcx = &ctx[+0x12780]` dynamic VB/IB arena).
    let r = unsafe { &*regs };
    note_and_mark_ctx_arena(r.rcx as usize);
    FED_DYN_VB_IB_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_gfx_desc_table_copy_before(regs: *mut Regs) {
    if !FED_GFX_DESC_TABLE_HOOK.is_enabled() || !fed_heap::is_enabled() {
        FED_GFX_DESC_TABLE_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x04d9efd0` (`r8 = dst`).
    let r = unsafe { &*regs };
    on_desc_table_copy(r.r8 as usize, 0x8000);
    FED_GFX_DESC_TABLE_HOOK.record_call(true, None);
}

unsafe extern "C" fn on_cs_desc_table_copy_before(regs: *mut Regs) {
    if !FED_CS_DESC_TABLE_HOOK.is_enabled() || !fed_heap::is_enabled() {
        FED_CS_DESC_TABLE_HOOK.record_call(false, None);
        return;
    }
    // SAFETY: valid saved register frame on entry to `0x04eec8e0` (`r8 = dst`).
    let r = unsafe { &*regs };
    on_desc_table_copy(r.r8 as usize, 0x8000);
    FED_CS_DESC_TABLE_HOOK.record_call(true, None);
}

// ---------------------------------------------------------------------------
// Single-Threaded Startup Installer (`install(base, size)`)
// ---------------------------------------------------------------------------

struct FedHookSpec {
    bit: u32,
    slot: &'static HookSlot,
    rva: usize,
    leaf_end: Option<(usize, &'static [u8])>,
    before: Before,
}

/// Validates `.data`/`.bss` RVA ranges, registers [`harvest_before_submit`] with
/// `victory_core::fed_heap`, and installs all enabled entry-only producer hooks.
///
/// # Safety
/// Must be called single-threaded during startup after `rage_hook::verify_rage_1021_mapped`
/// and `.pdata`/`.text`/`.data` table initialization, before title threads execute `.text`.
pub unsafe fn install(base: usize, size: usize) {
    let cur_mode = fed_heap::mode();
    if !matches!(cur_mode, FedHeapMode::On | FedHeapMode::Verify | FedHeapMode::Live) {
        return;
    }

    if crate::larp_hooks::g20_installed() {
        let skip_legacy = std::env::var_os("VICTORY_FED_HEAP_LEGACY_SKIP")
            .is_some_and(|v| v == "1");
        if skip_legacy {
            tracing::info!(
                mode = ?cur_mode,
                "fed_heap_hooks: Group-20 active & VICTORY_FED_HEAP_LEGACY_SKIP=1; skipping legacy hooks & harvester"
            );
            return;
        }
        tracing::info!(
            mode = ?cur_mode,
            "fed_heap_hooks: combining with Group-20 VICTORY_LARP_HEAP_EVENTS (harvester + subslices + non-overlapping hooks active)"
        );
    }

    let mut mask = parse_hook_mask(std::env::var("VICTORY_FED_HEAP_HOOK_MASK").ok().as_deref());
    // Disable the 3 ultra-hot hooks (`bit 7 = clwb_flush_range` 11.4M calls, `bit 8 = gfx_arena_refill`
    // 30M calls, `bit 9 = cs_arena_refill` 1.9M calls) by default unless `VICTORY_FED_HEAP_HOT_HOOKS=1`
    // because Region-2 & Ring/g390 sub-slice harvesters already cover them with zero blind over-marking.
    if !hot_hooks_enabled() && std::env::var_os("VICTORY_FED_HEAP_HOOK_MASK").is_none() {
        mask &= !((1u32 << 7) | (1u32 << 8) | (1u32 << 9));
    }
    ACTIVE_HOOK_MASK.store(mask, Ordering::Release);
    MAPPED_BASE.store(base, Ordering::Release);
    MAPPED_SIZE.store(size, Ordering::Release);

    let data_ok = [
        (RVA_REG2_SIZE, 0xB0usize),
        (RVA_RING_BANKS, 0x1D0usize),
        (RVA_MAT_POOL_BASE, 0x28usize),
        (RVA_IMM_VTX_COUNT_ARR, 0xB0usize),
    ]
    .into_iter()
    .all(|(rva, len)| is_writable_data_rva(rva, len));
    GLOBALS_OK.store(data_ok, Ordering::Release);
    fed_heap::set_pre_submit_harvester(harvest_before_submit);

    if !data_ok {
        tracing::warn!(
            "fed_heap_hooks: RAGE 9 .data globals failed writable section check; harvester disabled"
        );
        return;
    }

    let specs = [
        FedHookSpec {
            bit: 0,
            slot: &FED_RING_FLIP_A_HOOK,
            rva: FN_RING_FLIP_A,
            leaf_end: None,
            before: on_ring_flip_a_before,
        },
        FedHookSpec {
            bit: 1,
            slot: &FED_RING_FLIP_B_HOOK,
            rva: FN_RING_FLIP_B,
            leaf_end: None,
            before: on_ring_flip_b_before,
        },
        FedHookSpec {
            bit: 2,
            slot: &FED_FLUSH_RINGS_HOOK,
            rva: FN_FLUSH_RINGS_390,
            leaf_end: None,
            before: on_flush_rings_390_before,
        },
        FedHookSpec {
            bit: 3,
            slot: &FED_POOL48_RESET_HOOK,
            rva: FN_POOL48_RESET,
            leaf_end: None,
            before: on_pool48_reset_before,
        },
        FedHookSpec {
            bit: 4,
            slot: &FED_BUMP_POOL48_HOOK,
            rva: FN_BUMP_POOL48_ALLOC,
            leaf_end: None,
            before: on_bump_pool48_before,
        },
        FedHookSpec {
            bit: 5,
            slot: &FED_RECORD48_HOOK,
            rva: FN_RECORD48_REBUILD,
            leaf_end: None,
            before: on_record48_rebuild_before,
        },
        FedHookSpec {
            bit: 6,
            slot: &FED_MAT_ALLOC_HOOK,
            rva: FN_MAT_CONST_ALLOC,
            leaf_end: None,
            before: on_mat_const_alloc_before,
        },
        FedHookSpec {
            bit: 7,
            slot: &FED_CLWB_FLUSH_HOOK,
            rva: FN_CLWB_FLUSH_RANGE,
            leaf_end: Some((FN_CLWB_FLUSH_RANGE_END, sdk::PROLOGUE_W6_CACHE_FLUSH_RANGE)),
            before: on_clwb_flush_range_before,
        },
        FedHookSpec {
            bit: 8,
            slot: &FED_GFX_ARENA_HOOK,
            rva: FN_GFX_ARENA_REFILL,
            leaf_end: None,
            before: on_gfx_arena_refill_before,
        },
        FedHookSpec {
            bit: 9,
            slot: &FED_CS_ARENA_HOOK,
            rva: FN_CS_ARENA_REFILL,
            leaf_end: None,
            before: on_cs_arena_refill_before,
        },
        FedHookSpec {
            bit: 10,
            slot: &FED_DYN_GROW_HOOK,
            rva: FN_DYN_STREAM_GROW,
            leaf_end: None,
            before: on_dyn_stream_grow_before,
        },
        FedHookSpec {
            bit: 11,
            slot: &FED_GRC_END_HOOK,
            rva: FN_GRC_END_IMM,
            leaf_end: None,
            before: on_grc_end_imm_before,
        },
        FedHookSpec {
            bit: 12,
            slot: &FED_GRC_COMMIT_HOOK,
            rva: FN_GRC_COMMIT_IMM,
            leaf_end: None,
            before: on_grc_commit_imm_before,
        },
        FedHookSpec {
            bit: 13,
            slot: &FED_SUBMIT_ARGS_A_HOOK,
            rva: FN_SUBMIT_ARGS_A,
            leaf_end: None,
            before: on_submit_args_a_before,
        },
        FedHookSpec {
            bit: 14,
            slot: &FED_SUBMIT_ARGS_B_HOOK,
            rva: FN_SUBMIT_ARGS_B,
            leaf_end: None,
            before: on_submit_args_b_before,
        },
        FedHookSpec {
            bit: 15,
            slot: &FED_DRAWPACKET_HOOK,
            rva: FN_DRAWPACKET_BUILD,
            leaf_end: None,
            before: on_drawpacket_build_before,
        },
        FedHookSpec {
            bit: 16,
            slot: &FED_QUEUE_DISPATCH_HOOK,
            rva: FN_QUEUE_DISPATCH,
            leaf_end: None,
            before: on_queue_dispatch_before,
        },
        FedHookSpec {
            bit: 17,
            slot: &FED_DYN_VB_IB_HOOK,
            rva: FN_DYN_VB_IB_REFILL,
            leaf_end: None,
            before: on_dyn_vb_ib_refill_before,
        },
    ];

    let mut installed = 0usize;
    let mut shared_w6 = 0usize;
    let mut skipped = 0usize;

    for spec in &specs {
        if (mask & (1u32 << spec.bit)) == 0 {
            skipped += 1;
            continue;
        }
        if is_rva_hooked_in_registry(spec.rva) {
            // Already hooked by `W6_ENGINE_DIRTY`, whose `w6_bounded_mark` forwards into `fed_heap::mark_range`.
            shared_w6 += 1;
            continue;
        }

        let entry_va = base + spec.rva;
        let res = match spec.leaf_end {
            Some((end_rva, expected_prologue)) => {
                verify_pdata_leaf_gap_and_text(spec.rva, end_rva, expected_prologue.len()).and_then(
                    |()| {
                        // SAFETY: caller guarantees single-threaded startup & verified leaf gap.
                        unsafe {
                            install_entry_detour(
                                spec.slot,
                                entry_va,
                                expected_prologue,
                                None,
                                spec.before,
                            )
                        }
                    },
                )
            }
            None => verify_pdata_and_text_for_detour(spec.rva, 5).and_then(|fn_entry| {
                let func_len = (fn_entry.end_rva - fn_entry.begin_rva) as usize;
                let probe_len = func_len.min(32).min(size.saturating_sub(spec.rva));
                let probe = read_safe_region(entry_va, probe_len)
                    .ok_or_else(|| anyhow::anyhow!("code unreadable at {:#x}", spec.rva))?;
                let (prologue_len, rel32_offs) = measure_prologue(&probe, 5)?;
                verify_pdata_and_text_for_detour(spec.rva, prologue_len)?;
                // SAFETY: caller guarantees single-threaded startup & `.pdata`/`.text` verified above.
                unsafe {
                    install_entry_detour(
                        spec.slot,
                        entry_va,
                        &probe[..prologue_len],
                        Some(&rel32_offs),
                        spec.before,
                    )
                }
            }),
        };

        match res {
            Ok(_) => installed += 1,
            Err(e) => {
                skipped += 1;
                tracing::warn!(
                    hook = spec.slot.name,
                    rva = format_args!("{:#x}", spec.rva),
                    error = %e,
                    "fed_heap_hooks: entry hook skipped (covered by pre-submit harvester)"
                );
            }
        }
    }

    if desc_table_hook_enabled() {
        let desc_specs = [
            (&FED_GFX_DESC_TABLE_HOOK, sdk::FN_W6_GFX_DESC_TABLE_COPY, on_gfx_desc_table_copy_before as Before),
            (&FED_CS_DESC_TABLE_HOOK, sdk::FN_W6_CS_DESC_TABLE_COPY, on_cs_desc_table_copy_before as Before),
        ];
        for &(slot, rva, before) in &desc_specs {
            if is_rva_hooked_in_registry(rva) {
                shared_w6 += 1;
                continue;
            }
            let entry_va = base + rva;
            let res = verify_pdata_and_text_for_detour(rva, 5).and_then(|fn_entry| {
                let func_len = (fn_entry.end_rva - fn_entry.begin_rva) as usize;
                let probe_len = func_len.min(32).min(size.saturating_sub(rva));
                let probe = read_safe_region(entry_va, probe_len)
                    .ok_or_else(|| anyhow::anyhow!("code unreadable at {:#x}", rva))?;
                let (prologue_len, rel32_offs) = measure_prologue(&probe, 5)?;
                verify_pdata_and_text_for_detour(rva, prologue_len)?;
                // SAFETY: caller guarantees single-threaded startup & `.pdata`/`.text` verified above.
                unsafe {
                    install_entry_detour(slot, entry_va, &probe[..prologue_len], Some(&rel32_offs), before)
                }
            });
            match res {
                Ok(_) => installed += 1,
                Err(e) => {
                    skipped += 1;
                    tracing::warn!(
                        hook = slot.name,
                        rva = format_args!("{:#x}", rva),
                        error = %e,
                        "fed_heap_hooks: optional desc-table entry hook skipped"
                    );
                }
            }
        }
    }

    if fed_heap::take_band_exclusion_log_once() {
        tracing::info!(
            "VICTORY_FED_BAND_EXCLUSION on: disjoint FedBand VA exclusion + DirtySummary 2nd-level bitmap"
        );
    }

    tracing::info!(
        mode = ?cur_mode,
        installed,
        shared_w6,
        skipped,
        hook_mask = format_args!("{mask:#010x}"),
        watch_mat = watch_mat_enabled(),
        watch_reg2 = watch_reg2_enabled(),
        reg2_watch = reg2_watch_owns_buffer(),
        band_exclusion = fed_heap::band_exclusion_enabled(),
        ret_hooks = 0usize,
        "fed_heap_hooks: installed fiber-safe entry-only RAGE 9 graphics-heap producers + .data harvester"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subflags_parse_defaults_and_overrides_cleanly() {
        assert!(parse_default_on_bool(None));
        assert!(parse_default_on_bool(Some("1")));
        assert!(!parse_default_on_bool(Some("0")));
        assert!(!parse_default_on_bool(Some("off")));
        assert_eq!(parse_hook_mask(None), u32::MAX);
        assert_eq!(parse_hook_mask(Some("0x0001ff")), 0x0001ff);
        assert_eq!(parse_hook_mask(Some("255")), 255);
    }

    #[test]
    fn ring_cursor_diff_tracks_bottom_up_top_down_bank_flip_and_single_bank_reset() {
        let cap = 0x20_0000u32; // 2 MiB bank
        let bank0 = 0x2500_0000usize;
        let bank1 = 0x2520_0000usize;

        // 1. Initial seed on Bank 0 (`bottom = 0x1000`, `top = cap - 0x800`).
        let (s1, b1, t1) = diff_ring_cursor(
            RingCursorState::default(),
            bank0,
            0x1000,
            cap - 0x800,
            cap,
        );
        assert_eq!(b1, Some((bank0, 0x1000)));
        assert_eq!(t1, Some((bank0 + (cap - 0x800) as usize, 0x800)));

        // 2. Monotonic advance on Bank 0 (`bottom: 0x1000 -> 0x3400`, `top: cap - 0x800 -> cap - 0x1800`).
        let (s2, b2, t2) = diff_ring_cursor(s1, bank0, 0x3400, cap - 0x1800, cap);
        assert_eq!(b2, Some((bank0 + 0x1000, 0x2400)));
        assert_eq!(t2, Some((bank0 + (cap - 0x1800) as usize, 0x1000)));

        // 3. Unchanged cursors emit zero spans.
        let (s3, b3, t3) = diff_ring_cursor(s2, bank0, 0x3400, cap - 0x1800, cap);
        assert_eq!((b3, t3), (None, None));

        // 4. Frame flip to Bank 1 (`bottom = 0x400`, `top = cap`).
        let (s4, b4, t4) = diff_ring_cursor(s3, bank1, 0x400, cap, cap);
        assert_eq!(b4, Some((bank1, 0x400)));
        assert_eq!(t4, None);

        // 5. Single-bank reset (`bottom: 0x400 -> 0x100` on same `bank1`).
        let (_s5, b5, t5) = diff_ring_cursor(s4, bank1, 0x100, cap, cap);
        assert_eq!(b5, Some((bank1, 0x100)));
        assert_eq!(t5, None);
    }

    #[test]
    fn linear_pool_diff_handles_monotonic_growth_and_frame_reset() {
        let base = 0x2600_0000usize;
        let cap = 0x10_0000u32;
        let (p1, sp1) = diff_linear_pool(LinearPoolCursor::default(), base, 480, cap);
        assert_eq!(sp1, Some((base, 480)));
        let (p2, sp2) = diff_linear_pool(p1, base, 960, cap);
        assert_eq!(sp2, Some((base + 480, 480)));
        let (_p3, sp3) = diff_linear_pool(p2, base, 96, cap);
        assert_eq!(sp3, Some((base, 96)));
    }

    #[test]
    fn unified_ring_cursor_prevents_k0_k1_harvest_double_emission() {
        let cap = 0x20_0000u32; // 2 MiB bank
        let bank0 = 0x2700_0000usize;
        let bank1 = 0x2720_0000usize;

        {
            let mut st = HARVEST_STATE.lock().unwrap_or_else(|e| e.into_inner());
            st.rings[1] = RingCursorState::default();
        }

        // 1. `k0` (`wrap_cache_wb`) claims `[bank0, bank0 + 0x4000)`.
        assert_eq!(
            claim_ring_bottom_span(1, bank0, 0x4000),
            Some((bank0, 0x4000))
        );

        // 2. Subsequent `harvest_rings_and_48b_pools()` seeing `bottom = 0x4000, top = cap`
        //    MUST emit `(None, None)` — ZERO double DMA!
        {
            let mut st = HARVEST_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let (next, s_ret, b_span, t_span) =
                harvest_ring_cursor_step(st.rings[1], bank0, 0x4000, cap, cap, true);
            st.rings[1] = next;
            assert_eq!((s_ret, b_span, t_span), (None, None, None));
        }

        // 3. Advance `bottom = 0x6000`, `top = cap - 0x1000`, call `claim_ring_flip_spans` (`k1`):
        //    emits ONLY the bottom delta `(bank0 + 0x4000, 0x2000)` + top span `(bank0 + cap - 0x1000, 0x1000)`
        //    and records `flipped_base = bank0`.
        let (flip_b, flip_t) = claim_ring_flip_spans(
            1,
            bank0,
            0x6000,
            (cap - 0x1000) as usize,
            cap as usize,
        );
        assert_eq!(flip_b, Some((bank0 + 0x4000, 0x2000)));
        assert_eq!(flip_t, Some((bank0 + (cap - 0x1000) as usize, 0x1000)));
        {
            let st = HARVEST_STATE.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(st.rings[1].flipped_base, bank0);
        }

        // 4. Subsequent `harvest_rings_and_48b_pools()` seeing flip to `bank1` (`bottom = 0, top = cap`)
        //    MUST NOT re-emit `bank0`'s old top span (`s_ret == None`)!
        {
            let mut st = HARVEST_STATE.lock().unwrap_or_else(|e| e.into_inner());
            let (next, s_ret, b_span, t_span) =
                harvest_ring_cursor_step(st.rings[1], bank1, 0, cap, cap, true);
            st.rings[1] = next;
            assert_eq!(s_ret, None);
            assert_eq!(b_span, None);
            assert_eq!(t_span, None);
            assert_eq!(st.rings[1].base, bank1);
            assert_eq!(st.rings[1].flipped_base, 0);
        }
    }

    #[test]
    fn immediate_stream_clamp_scales_when_reg2_watch_disabled() {
        let reg2_base = 0x2200_0000usize;
        let end_far = reg2_base + 0x20_0000; // +2 MiB inside Region 2

        // `reg2_watch_on == true`: clamped to 16 KiB.
        assert_eq!(
            compute_imm_back_span(end_far, 1000, reg2_base, true),
            (end_far - 16_384, 16_384)
        );
        // `reg2_watch_on == false`: 1000 * 64 = 64_000 bytes (unclamped up to 512 KiB).
        assert_eq!(
            compute_imm_back_span(end_far, 1000, reg2_base, false),
            (end_far - 64_000, 64_000)
        );
        // `reg2_watch_on == false`: huge vertex burst clamps to 512 KiB (`524_288`).
        assert_eq!(
            compute_imm_back_span(end_far, 20_000, reg2_base, false),
            (end_far - 524_288, 524_288)
        );
        // Near start of Region 2: clamps `start >= reg2_base` so it never underflows into Regions 0/1!
        let end_near = reg2_base + 0x4000;
        assert_eq!(
            compute_imm_back_span(end_near, 20_000, reg2_base, false),
            (reg2_base, 0x4000)
        );
        // Tiny vertex count clamps to minimum 1 KiB.
        assert_eq!(
            compute_imm_back_span(end_far, 0, reg2_base, false),
            (end_far - 1024, 1024)
        );
    }
}
