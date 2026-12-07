//! S4 unified streaming memory hook & patch installer (`pager`, `streamed`,
//! `pieces`, `sparse`, `titleviews`, `dstorage::destinations`).
//!
//! Ported from `Larp/larp-main/apps/larp/src/pieces.rs` and
//! `Larp/larp-main/apps/larp/src/hooks.rs` (`stream_pager`, `streamed_final`,
//! `buffer_released`, v1.2.0), adapted onto `victory_loader::detour` with:
//! - Default-OFF gating (`VICTORY_LS_STREAMING=1`). Strict no-op when OFF:
//!   zero hooks, zero `+0x18 -> +0x38` patches, 100% stock behavior.
//! - Atomic two-phase byte verification (all-or-none) for `pieces` (6 functions
//!   + 13 `+0x18 -> +0x38` load patches) and `stream_pager` (5 functions).
//! - Clean S2 (`ls_buf_hooks`) and legacy (`larp_hooks`) RVA coordination:
//!   zero double-hooks on shared RVAs (`0x0006_DC20`, `0x0512_1690`,
//!   `0x04F8_0240`, `0x0248_FF90`, `0x04FA_FDB0`, `0x01E6_C110`).
//! - §10 logging: `info!` per installed hook/patch, `error!` on byte mismatch
//!   (RVA, expected vs found hex), and one startup summary line.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use victory_core::larp_bus;
use victory_core::ls_streaming_hooks::{
    HookFn, PiecesHooks, ReadbackCalls, S4Hooks, S4PagerTitle, S4Windows,
};

/// Callback table supplied by `apps/victory/src/run.rs` to bridge
/// `victory-loader` into `victory-hle` / `victory-gpu` without circular deps.
#[derive(Clone, Copy)]
pub struct S4Callbacks {
    pub xmem_virtual_alloc:
        extern "system" fn(*mut c_void, usize, u32, u64, u32) -> *mut c_void,
    pub dstorage_destination_in_flight: fn(usize, usize) -> bool,
    pub pager_install: fn(S4PagerTitle, fn(usize, usize) -> bool, Option<u64>),
    pub pager_open: fn(usize, usize),
    pub pager_not_reserved: fn(usize),
    pub pager_alloc_map: unsafe fn(*mut u8) -> bool,
    pub pager_free_map: unsafe fn(*mut u8),
    pub pieces_open: fn(usize, usize),
    pub pieces_not_reserved: fn(usize),
    pub pieces_classes: fn(usize, usize),
    pub pieces_holds: fn(u64, u64) -> bool,
    pub pieces_system: fn(u64) -> Option<u64>,
    pub pieces_make: fn(usize, usize, usize, usize, u16) -> Option<u64>,
    pub pieces_unmade: fn(u64),
    pub pieces_ended: fn(usize, usize),
    pub pieces_alias_source: fn(usize, u64) -> Option<u64>,
    pub streamed_placed: fn(S4Windows, &[(usize, usize)]),
    pub streamed_filled: fn(S4Windows, usize, usize),
    pub streamed_released_chunk: fn(S4Windows, usize, usize),
    pub streamed_released_in_map: fn(S4Windows, usize, usize),
    pub rootsize_hooked: fn(),
    pub rootsize_learned: fn(bool, u64, u64),
}

/// Summary of what S4 installed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct S4InstallReport {
    pub hooks_installed: usize,
    pub hooks_failed: usize,
    pub patches_installed: usize,
    pub patches_failed: usize,
    pub pieces_active: bool,
    pub pager_active: bool,
    pub streamed_active: bool,
    pub gbuf_release_chained_s2: bool,
    pub gbuf_release_standalone: bool,
}

static CALLBACKS: OnceLock<S4Callbacks> = OnceLock::new();

// ---- Pieces state ----
struct PiecesAt {
    p: PiecesHooks,
    base: usize,
}
static PIECES_AT: OnceLock<PiecesAt> = OnceLock::new();
static WCHEAP_LOCKS: AtomicBool = AtomicBool::new(false);
static WCHEAP_CREATES: AtomicBool = AtomicBool::new(false);

// ---- StreamPager state ----
struct PagerGlobals {
    window_a: usize,
    window_size: usize,
    window_b: usize,
    prereserved: usize,
    prereserved_size: usize,
    readback: ReadbackCalls,
    base: usize,
}
static PAGER_GLOBALS: OnceLock<PagerGlobals> = OnceLock::new();

// ---- StreamedChunks state ----
static ORIG_RELEASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_RELEASE_MAP: AtomicUsize = AtomicUsize::new(0);
static ORIG_VERTEX_FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WINDOW_GLOBALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

// ---- Standalone gbuf_release fallback when S2 is OFF ----
static ORIG_GBUF_RELEASE_STANDALONE: AtomicUsize = AtomicUsize::new(0);

// ---- Claimed shared RVAs so neither S2 (`ls_buf_hooks`), S7 (`ls_copyback`), nor `larp_hooks` double-hooks ----
const CLAIMED_SLOTS: usize = 24;
static CLAIMED_RVAS: [AtomicUsize; CLAIMED_SLOTS] = [const { AtomicUsize::new(0) }; CLAIMED_SLOTS];

fn claim_rva(rva: usize) {
    if rva == 0 {
        return;
    }
    for slot in &CLAIMED_RVAS {
        let cur = slot.load(Ordering::Acquire);
        if cur == rva {
            return;
        }
        if cur == 0
            && slot
                .compare_exchange(0, rva, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            return;
        }
    }
}

/// Returns true if S4 (`ls_streaming_hooks`) already installed a replacement
/// or detour at `rva`. Checked by `ls_buf_hooks` and `larp_hooks` to guarantee
/// zero double-hooking on shared RVAs.
pub fn is_rva_claimed(rva: usize) -> bool {
    if rva == 0 {
        return false;
    }
    CLAIMED_RVAS
        .iter()
        .any(|slot| slot.load(Ordering::Acquire) == rva)
}

/// Called by S2 (`ls_buf_hooks`) when S4 already replaced `gbuf_create_resource`
/// and `tex_lock`: tells S4's replacements to forward `wcheap` lock and creation events.
pub(crate) fn wcheap_hooked(creates: bool) {
    WCHEAP_LOCKS.store(true, Ordering::Release);
    WCHEAP_CREATES.store(creates, Ordering::Release);
}

/// Optional S7 (`ls_copyback`) card-written readback callback chained onto
/// `xmem_readback_item_alloc_dest_q` (`0x0097_99E0`) when both S4 and S7 are ON.
static READBACK_DEST_CARD_WRITTEN_CB: AtomicUsize = AtomicUsize::new(0);

/// Registers S7's card-written `readback_dest` handler so S4+S7 share
/// `0x0097_99E0` without double-hooking.
pub(crate) fn register_readback_dest_cb(cb: fn(*mut u8) -> Option<u64>) {
    READBACK_DEST_CARD_WRITTEN_CB.store(cb as usize, Ordering::Release);
}

#[inline]
fn cb() -> &'static S4Callbacks {
    CALLBACKS
        .get()
        .expect("S4Callbacks set before S4 hooks run")
}

#[inline]
fn pieces_at() -> &'static PiecesAt {
    PIECES_AT
        .get()
        .expect("PIECES_AT set before pieces replacements run")
}

#[inline]
fn pager_globals() -> &'static PagerGlobals {
    PAGER_GLOBALS
        .get()
        .expect("PAGER_GLOBALS set before pager replacements run")
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 3);
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// # Safety
/// `at` must be readable for `T`.
#[inline]
unsafe fn get<T: Copy>(at: usize) -> T {
    unsafe { (at as *const T).read_unaligned() }
}

/// # Safety
/// `at` must be writable for `T`.
#[inline]
unsafe fn put<T>(at: usize, value: T) {
    unsafe { (at as *mut T).write_unaligned(value) }
}

impl PiecesAt {
    fn f(&self, rva: usize) -> usize {
        self.base + rva
    }
    fn global(&self, rva: usize) -> u64 {
        // SAFETY: title global qword in mapped image.
        unsafe { get::<u64>(self.base + rva) }
    }
    fn windows(&self) -> (u64, u64, u64) {
        let g = &self.p.globals;
        (
            self.global(g.window_a),
            self.global(g.window_size),
            self.global(g.window_b),
        )
    }
    fn b_to_a(&self, x: u64) -> u64 {
        let (a, size, b) = self.windows();
        if x >= b && x < b.wrapping_add(size) {
            x - b + a
        } else {
            x
        }
    }
    fn check(&self, hr: i32) {
        // SAFETY: title's `rdev_check_hresult_fatal_q(hr)`.
        let f: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute(self.f(self.p.calls.check_hresult)) };
        f(hr as u32 as u64);
    }
}

// ===========================================================================
// 1. Pieces replacements (6 functions, verbatim v1.2.0 `apps/larp/src/pieces.rs`)
// ===========================================================================

/// In place of `gbuf_create_resource(buf, init) -> byte` (`0x0006_DC20`).
extern "system" fn create(buf: usize, init: usize) -> u64 {
    let wcheap = WCHEAP_CREATES.load(Ordering::Acquire);
    // SAFETY: `init` is null or a live `rage_buffer_init_data`.
    let (allocates, data) = if init == 0 {
        (true, false)
    } else {
        unsafe { (get::<u64>(init + 0x10) == 0, get::<u64>(init) != 0) }
    };
    if wcheap {
        // SAFETY: `buf` is a live `rage_gpu_buffer` with bind & mem_flags set before the call.
        unsafe { crate::ls_buf_hooks::notify_wcheap_creating_at(buf as *const u8, allocates, data) };
    }
    // SAFETY: `buf` and `init` are live for this call.
    let ok = unsafe { create_buffer(buf, init) };
    if wcheap {
        if ok {
            // SAFETY: `buf` succeeded creation.
            unsafe {
                crate::ls_buf_hooks::notify_wcheap_created_at(buf as *const u8, allocates, data);
            }
        }
        crate::ls_buf_hooks::notify_wcheap_create_ended(ok);
    }
    u64::from(ok)
}

/// The title's `gbuf_create_resource`, with the GPU address taken from a piece
/// for memory in the streaming arena.
///
/// # Safety
/// `buf` is a live buffer object; `init` null or its initial data.
unsafe fn create_buffer(buf: usize, init: usize) -> bool {
    let a = pieces_at();
    let c = &a.p.calls;
    let cbs = cb();
    // SAFETY: by the contract, throughout.
    unsafe {
        let bind = get::<u16>(buf + 0xE);
        let size = get::<u32>(buf + 8).wrapping_mul(u32::from(get::<u16>(buf + 0xC) & 0xFFF));
        let rounded = if bind & 4 != 0 || bind & 3 != 0 {
            size.wrapping_add(15) & !15
        } else {
            size
        };
        let mut desc = [0u8; 64];
        desc[0..4].copy_from_slice(&1u32.to_le_bytes());
        desc[16..24].copy_from_slice(&u64::from(rounded).to_le_bytes());
        desc[24..32].copy_from_slice(&0x1_0001_0000_0001u64.to_le_bytes());
        let shape = a.global(a.p.globals.buffer_desc);
        desc[32..40].copy_from_slice(&shape.to_le_bytes());
        desc[40..48].copy_from_slice(&shape.to_le_bytes());
        let flags = ((u32::from(bind) >> 5) | (u32::from(bind) << 13)) & 0x20004;
        desc[48..52].copy_from_slice(&flags.to_le_bytes());
        let memory = if init == 0 || get::<u64>(init + 0x10) == 0 {
            let mem_flags = get::<u8>(buf + 0x10);
            let alloc: extern "system" fn(u64, u64, u64, u64) -> u64 =
                std::mem::transmute(a.f(c.alloc_gpu_memory));
            let memory = alloc(
                u64::from(mem_flags >> 3 & 3),
                u64::from(mem_flags & 3),
                u64::from(size),
                16,
            );
            if memory == 0 {
                return false;
            }
            put::<u8>(buf + 0x10, get::<u8>(buf + 0x10) | 4);
            if init != 0 && get::<u64>(init) != 0 {
                std::ptr::copy_nonoverlapping(
                    get::<u64>(init) as *const u8,
                    memory as *mut u8,
                    get::<u64>(init + 8) as usize,
                );
            }
            memory
        } else {
            get::<u64>(init + 0x10)
        };
        let mut piece = None;
        let (gpu, system) = if (cbs.pieces_holds)(memory, 1) {
            (memory, (cbs.pieces_system)(memory).unwrap_or(memory))
        } else {
            piece = (cbs.pieces_make)(buf, get::<usize>(buf), memory as usize, size as usize, bind);
            (piece.unwrap_or(memory), memory)
        };
        let wants: extern "system" fn(usize) -> u64 =
            std::mem::transmute(a.f(c.wants_d3d_resource));
        if wants(buf) & 0xff != 0 {
            let device = a.global(a.p.globals.device) as usize;
            let make: extern "system" fn(usize, u64, *const u8, u32, usize, usize, usize) -> i32 =
                std::mem::transmute(get::<usize>(get::<usize>(device) + 0x428));
            let hr = make(
                device,
                gpu,
                desc.as_ptr(),
                u32::MAX,
                0,
                a.f(a.p.globals.resource_iid),
                buf + 0x20,
            );
            a.check(hr);
            if hr < 0 {
                let mem_flags = get::<u16>(buf + 0x10);
                if mem_flags & 4 != 0 {
                    let free: extern "system" fn(u64, u64) -> u64 =
                        std::mem::transmute(a.f(c.free_gpu_memory));
                    free(u64::from(mem_flags & 3), memory);
                }
                if let Some(piece) = piece {
                    (cbs.pieces_unmade)(piece);
                }
                return false;
            }
        } else {
            put::<u64>(buf + 0x20, 0);
        }
        put::<u64>(buf + 0x18, system);
        put::<u64>(buf + 0x38, gpu);
        if bind & 4 != 0 {
            let mut slot = [0u64; 7];
            let alloc: extern "system" fn(*mut u64) -> u64 =
                std::mem::transmute(a.f(c.view_pool_alloc));
            alloc(slot.as_mut_ptr());
            let record = slot[0];
            put::<u64>(buf + 0x38, record);
            let main = a.global(a.p.globals.device_main) as usize;
            if get::<u8>(main + 0x18) != 0 {
                let view: [u64; 2] = [gpu, u64::from(rounded)];
                let write: extern "system" fn(usize, *const u64, u64) -> u64 =
                    std::mem::transmute(get::<usize>(get::<usize>(main) + 0x88));
                write(main, view.as_ptr(), record);
            } else {
                put::<u64>(record as usize, gpu.wrapping_add(1 << 52));
                put::<u64>(
                    record as usize + 8,
                    ((u64::from(rounded) + 15) >> 4) | 0x2_403C_0000_0000,
                );
            }
        }
        true
    }
}

/// In place of `gctx_set_root_srv(context, address, size) -> size` (`0x04F8_0240`).
extern "system" fn graphics_root_view(context: usize, address: u64, size: u64) -> u64 {
    let a = pieces_at();
    let p = &a.p;
    // SAFETY: title's recording context, alive for this call.
    unsafe {
        let page = get::<u64>(context + p.graphics_page_at);
        put::<u64>(context + p.graphics_page_at, 0);
        if page != 0 {
            let release: extern "system" fn(usize, u64) -> u64 =
                std::mem::transmute(a.f(p.calls.transient_page_release));
            release(context, page);
        }
        let size = u64::from(size as u32);
        put::<u64>(context + p.graphics_address_at, address);
        put::<u64>(context + p.graphics_size_at, size);
        put::<u8>(
            context + p.graphics_dirty_at,
            get::<u8>(context + p.graphics_dirty_at) | 0x10,
        );
        (cb().rootsize_learned)(false, address, size);
        size
    }
}

/// In place of `cctx_set_root_srv(context, address, size) -> size` (`0x0248_FF90`).
extern "system" fn compute_root_view(context: usize, address: u64, size: u64) -> u64 {
    let p = &pieces_at().p;
    // SAFETY: title's recording context, alive for this call.
    unsafe {
        let size = u64::from(size as u32);
        put::<u64>(context + p.compute_address_at, address);
        put::<u64>(context + p.compute_size_at, size);
        put::<u8>(
            context + p.compute_dirty_at,
            get::<u8>(context + p.compute_dirty_at) | 0x10,
        );
        (cb().rootsize_learned)(true, address, size);
        size
    }
}

/// In place of `xmem_bvh_title_geometry_from_drawable_q` (`0x04EE_0430`).
extern "system" fn bvh_geometry(out: usize, geometry: usize, opaque: u64, own_format: u64) -> u64 {
    // SAFETY: title's objects, alive for this call.
    unsafe {
        let packed = get::<usize>(geometry + 0x40);
        let vb = get::<usize>(geometry + 8);
        let ib = get::<usize>(geometry + 0x10);
        let indices = if packed != 0 {
            (get::<u32>(packed + 0xA) & 0x7F_FFFF).wrapping_mul(3)
        } else {
            get::<u32>(ib + 8)
        };
        let format = get::<usize>(vb + 0x40);
        let flags =
            ((opaque as u8).wrapping_add(opaque as u8) | (get::<u8>(out) & 0xF8)).wrapping_add(1);
        put::<u8>(out, flags);
        put::<u64>(out + 8, get::<u64>(vb + 0x38));
        put::<u8>(out + 0x18, 6);
        put::<u16>(out + 0x1A, 12);
        put::<u32>(out + 0x24, get::<u32>(format));
        put::<u32>(out + 0x1C, get::<u32>(format + 0x138) >> 10);
        put::<u32>(out + 0x20, indices);
        if packed != 0 || ib == 0 {
            put::<u64>(out + 0x10, 0);
            put::<u8>(out + 0x19, 0x39);
        } else {
            put::<u64>(out + 0x10, get::<u64>(ib + 0x38));
            put::<u8>(
                out + 0x19,
                if get::<u16>(ib + 0xC) & 0xFFF == 2 {
                    0x39
                } else {
                    0x2A
                },
            );
        }
        put::<u64>(out + 0x28, 0);
        if own_format as u8 != 0 {
            put::<u8>(out + 0x18, get::<u8>(format + 0x104));
            put::<u16>(out + 0x1A, u16::from(get::<u8>(format + 0xD0)));
        }
        if packed != 0 {
            put::<u64>(out + 0x10, get::<u64>(get::<usize>(packed) + 0x38));
            put::<u8>(out + 0x19, 0x35);
        }
        put::<u64>(out + 0x28, 0);
    }
    0
}

/// In place of `gbuf_uav_alias_slot_create_q(slot, key, source) -> byte` (`0x006E_B570`).
extern "system" fn uav_alias(slot: usize, key: u64, source: usize) -> u64 {
    let a = pieces_at();
    let c = &a.p.calls;
    let cbs = cb();
    // SAFETY: title's slot and source, alive for this call.
    unsafe {
        let size = get::<u32>(source + 0x28);
        let buffer = get::<usize>(source + 0x10);
        let mut init = [0u8; 0x28];
        if buffer != 0 {
            let memory = (cbs.pieces_alias_source)(buffer, u64::from(size))
                .unwrap_or(get::<u64>(buffer + 0x18));
            init[0x10..0x18].copy_from_slice(&memory.to_le_bytes());
            init[0x18..0x20].copy_from_slice(&u64::from(size).to_le_bytes());
        } else {
            let from = get::<u64>(source + 0x18);
            if from == 0 {
                return 0;
            }
            init[0..8].copy_from_slice(&from.to_le_bytes());
            init[8..0x10].copy_from_slice(&u64::from(size).to_le_bytes());
        }
        let bits: extern "system" fn(u64) -> u64 = std::mem::transmute(a.f(c.bits_per_element));
        let stride = (bits(0x39) as u32) >> 3;
        let new_rw: extern "system" fn(u64, u64, u64, *const u8, u64, u64, u64, u64, u64) -> usize =
            std::mem::transmute(a.f(c.new_rw));
        let made = new_rw(
            u64::from(size >> 1),
            u64::from(stride),
            0,
            init.as_ptr(),
            0x88,
            0,
            0xFF,
            0x39,
            0,
        );
        put::<usize>(slot + 0x10, made);
        let views_release: extern "system" fn(usize) -> u64 =
            std::mem::transmute(a.f(c.alias_views_release));
        let counted = &*((slot + 8) as *const std::sync::atomic::AtomicU32);
        if made == 0 {
            put::<u64>(slot, 0);
            counted.swap(0, Ordering::SeqCst);
            views_release(slot + 0x18);
            put::<usize>(slot + 0x10, 0);
            return 0;
        }
        let make_views: extern "system" fn(usize, usize) -> u64 =
            std::mem::transmute(a.f(c.alias_make_views));
        make_views(slot + 0x18, made);
        if get::<u64>(slot + 0x18) == 0 || get::<u64>(slot + 0x20) == 0 {
            views_release(slot + 0x18);
            let release: extern "system" fn(usize) -> u64 =
                std::mem::transmute(a.f(c.buffer_release));
            release(get::<usize>(slot + 0x10));
            put::<u64>(slot, 0);
            counted.swap(0, Ordering::SeqCst);
            put::<usize>(slot + 0x10, 0);
            return 0;
        }
        put::<u64>(slot, key);
        counted.swap(1, Ordering::SeqCst);
        1
    }
}

/// In place of `tex_lock(lock) -> byte` (`0x0512_1690`).
extern "system" fn lock(lock: usize) -> u64 {
    // SAFETY: the lock and its resource are alive for this call.
    let ok = unsafe { lock_resource(lock) };
    if ok {
        if WCHEAP_LOCKS.load(Ordering::Acquire) {
            // SAFETY: as above.
            unsafe { crate::ls_buf_hooks::notify_wcheap_locked_at(lock as *const u8) };
        }
        if larp_bus::texevents_on() {
            // SAFETY: as above.
            unsafe { crate::ls_buf_hooks::notify_legacy_tex_lock_at(lock) };
        }
    }
    u64::from(ok)
}

/// The title's `tex_lock`.
///
/// # Safety
/// `lock` is a live lock whose resource (+0x30) is live.
unsafe fn lock_resource(lock: usize) -> bool {
    let a = pieces_at();
    // SAFETY: by the contract, throughout.
    unsafe {
        let r = get::<usize>(lock + 0x30);
        let mem_flags = get::<u16>(r + 0x10);
        let kind = mem_flags & 0x1F80;
        let bytes = get::<u32>(r + 8).wrapping_mul(u32::from(get::<u16>(r + 0xC) & 0xFFF));
        let added = if mem_flags & 0x2040 != 0 {
            u64::from(get::<u32>(r + 0x14))
        } else {
            0
        };
        if kind == 0x980 {
            let sub = get::<u32>(lock + 0x38);
            let mips = u32::from(get::<u8>(r + 0x42));
            let resource = get::<usize>(r + 0x20);
            let mip = sub % mips;
            let format = get::<u8>(r + 0x3F);
            let planes = if format == 0x14 || format == 0x76 { 2 } else { 1 };
            let slice = sub / mips / planes;
            let arrays = if get::<u8>(r + 0x3E) != 3 {
                u32::from(get::<u16>(r + 0x3C))
            } else {
                1
            };
            let plane = sub / arrays.wrapping_mul(mips);
            let swizzle = (mem_flags & 0xFF00) | ((mem_flags & 0xFF) >> 3 & 3);
            let mut layout = [0u64; 0x6D0 / 8];
            let plane_layout: extern "system" fn(*mut u64, usize, u64, u64, u64) -> u64 =
                std::mem::transmute(a.f(a.p.calls.plane_layout));
            plane_layout(
                layout.as_mut_ptr(),
                r + 0x38,
                u64::from(get::<u16>(r + 0xE)),
                u64::from(swizzle),
                u64::from(plane),
            );
            let bytes_of = |at: usize| get::<u64>(layout.as_ptr() as usize + at);
            let level = 0x38 + 0x70 * mip as usize;
            let offset = u64::from(slice)
                .wrapping_mul(bytes_of(0x10))
                .wrapping_add(bytes_of(level + 8));
            let size = bytes_of(level);
            let pitch = get::<u32>(layout.as_ptr() as usize + level + 0x1C);
            let slice_pitch = bytes_of(level + 0x10) as u32;
            let range: [u64; 2] = [
                u64::from(offset as u32),
                u64::from((size as u32).wrapping_add(offset as u32)),
            ];
            let map: extern "system" fn(usize, u32, *const u64, usize) -> i32 =
                std::mem::transmute(get::<usize>(get::<usize>(resource) + 0x40));
            let hr = map(resource, 0, range.as_ptr(), lock);
            a.check(hr);
            if hr < 0 {
                return false;
            }
            put::<u32>(lock + 8, pitch);
            put::<u32>(lock + 0xC, slice_pitch);
            put::<u32>(lock + 0x18, size as u32);
            put::<usize>(lock + 0x10, resource);
            put::<u64>(
                lock,
                a.b_to_a(u64::from(offset as u32).wrapping_add(get::<u64>(lock))),
            );
            return true;
        }
        if kind == 0x1600 && get::<u64>(r + 0x18) != 0 {
            let memory = a.b_to_a(get::<u64>(r + 0x18));
            put::<u64>(lock, memory.wrapping_add(u64::from(get::<u32>(lock + 0x38))));
            put::<u64>(lock + 8, 0);
            put::<u32>(lock + 0x18, bytes);
            put::<u64>(lock + 0x10, 0);
            return true;
        }
        let resource = get::<usize>(r + 0x20);
        // No resource object: its memory, where the CPU has the bytes (+0x18).
        if resource == 0 {
            put::<u64>(lock, get::<u64>(r + 0x18).wrapping_add(added));
            put::<u64>(lock + 8, 0);
            put::<u32>(lock + 0x18, bytes);
            put::<u64>(lock + 0x10, 0);
            return true;
        }
        let range: [u64; 2] = [0, u64::from(bytes)];
        let map: extern "system" fn(usize, u32, *const u64, usize) -> i32 =
            std::mem::transmute(get::<usize>(get::<usize>(resource) + 0x40));
        let hr = map(resource, get::<u32>(lock + 0x38), range.as_ptr(), lock);
        a.check(hr);
        if hr < 0 {
            return false;
        }
        put::<u64>(lock + 8, 0);
        put::<u32>(lock + 0x18, bytes);
        put::<usize>(lock + 0x10, resource);
        put::<u64>(lock, get::<u64>(lock).wrapping_add(added));
        true
    }
}

// ===========================================================================
// 2. StreamPager replacements (5 functions)
// ===========================================================================

/// Candidate arena sizes for [`pager_init`]: try `requested` first (e.g. 24 GiB on
/// Series X or 16 GiB on Series S), then step down strictly below `requested` when
/// `[4 GiB, 128 GiB)` cannot fit a single contiguous block of `requested` bytes.
fn pager_arena_candidates(requested: usize) -> impl Iterator<Item = usize> {
    const FALLBACKS: [usize; 5] = [
        16usize << 30,
        12usize << 30,
        8usize << 30,
        6usize << 30,
        4usize << 30,
    ];
    std::iter::once(requested).chain(FALLBACKS.into_iter().filter(move |&s| s < requested))
}

/// In place of `xmem_pager_init(window_size, pool_size)` (`0x01E6_C110`).
extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let g = pager_globals();
    let cbs = cb();
    // SAFETY: title's globals, eight bytes each, in its mapped image.
    let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
    if read(g.window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(g.prereserved), read(g.prereserved_size));
    let requested = if pre != 0 && pre_size != 0 {
        pre_size
    } else {
        window_size
    } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let mut arena = std::ptr::null_mut();
    let mut size = requested;
    for candidate in pager_arena_candidates(requested) {
        arena = (cbs.xmem_virtual_alloc)(
            std::ptr::null_mut(),
            candidate,
            MEM_RESERVE,
            0x21,
            PAGE_READWRITE,
        );
        if !arena.is_null() {
            size = candidate;
            break;
        }
    }
    if arena.is_null() {
        (cbs.pager_not_reserved)(requested);
        return 0;
    }
    if size != requested {
        tracing::warn!(
            requested_mb = requested >> 20,
            reserved_mb = size >> 20,
            base = format_args!("{:#x}", arena as usize),
            "ls_streaming_hooks: pager_init arena stepped down to fit title address window"
        );
    }
    (cbs.pager_open)(arena as usize, size);
    if larp_bus::ls_pieces_on() {
        let mut pieces = (cbs.xmem_virtual_alloc)(
            std::ptr::null_mut(),
            size,
            MEM_RESERVE,
            0x21,
            PAGE_READWRITE,
        );
        if pieces.is_null() {
            // `pieces` addresses are symbolic 40-bit buffer handles (never committed or read
            // via the 128 GiB by-address directory). When `[4 GiB, 128 GiB)` lacks a contiguous
            // 16 GiB hole beside `pager`, reserve cleanly inside `[128 GiB, 1 TiB)` (bits < 40).
            use windows_sys::Win32::System::Memory::{PAGE_NOACCESS, VirtualAlloc};
            let step = size.max(1 << 30);
            let mut probe: usize = 0x20_0000_0000;
            while probe.saturating_add(size) <= 0x100_0000_0000 {
                // SAFETY: pure MEM_RESERVE (zero commit) probing unused 40-bit VA space.
                let got = unsafe { VirtualAlloc(probe as *const c_void, size, MEM_RESERVE, PAGE_NOACCESS) };
                if !got.is_null() {
                    pieces = got;
                    break;
                }
                probe = probe.saturating_add(step);
            }
        }
        if pieces.is_null() {
            (cbs.pieces_not_reserved)(size);
        } else {
            (cbs.pieces_open)(pieces as usize, size);
        }
    }
    // SAFETY: title's globals; no title thread reads them before init returns.
    unsafe {
        (g.window_size as *mut u64).write_volatile(size as u64);
        (g.window_b as *mut u64).write_volatile(arena as u64);
        (g.window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)` (`0x0014_C640`).
extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    // SAFETY: title's resource map, alive for this call.
    u64::from(unsafe { (cb().pager_alloc_map)(map) })
}

/// In place of `xmem_pager_free_resource_map(cmds, map)` (`0x04F8_ED40`).
extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    // SAFETY: as above.
    unsafe { (cb().pager_free_map)(map) }
}

/// In place of `xmem_pager_span_encode(address, size)` (`0x04FF_D920`):
/// returns 0 so every DirectStorage read names its destination by address.
extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// In place of `xmem_readback_item_alloc_dest_q(item)` (`0x0097_99E0`).
extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let cb_ptr = READBACK_DEST_CARD_WRITTEN_CB.load(Ordering::Acquire);
    if cb_ptr != 0 {
        // SAFETY: registered as `fn(*mut u8) -> Option<u64>` by S7 (`ls_copyback`).
        let try_copyback: fn(*mut u8) -> Option<u64> = unsafe { std::mem::transmute(cb_ptr) };
        if let Some(size) = try_copyback(item) {
            return size;
        }
    }
    let g = pager_globals();
    let calls = &g.readback;
    let at = |rva: usize| g.base + rva;
    // SAFETY: verified title functions at their build offsets.
    let (substitute, blocks, bits, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.substitute)),
            std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(calls.blocks)),
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.bits)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(calls.getter)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(calls.set_getter)),
            std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(calls.copy_wanted)),
            std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(calls.new16)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(calls.plain_size)),
        )
    };
    // SAFETY: the item and its texture are alive for this call.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF)
            & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth = if item.add(0xE).read() == 3 {
            u32::from(item.add(0xC).cast::<u16>().read_unaligned())
        } else {
            1
        };
        item.add(0x24)
            .cast::<u32>()
            .write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);

        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>()
            .write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6)
            .cast::<u64>()
            .write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10)
            .cast::<u64>()
            .write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18)
            .cast::<u32>()
            .write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(b));

        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 =
                std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(
            texture.add(0x30).cast::<usize>().read_unaligned(),
            texture.add(0x44).read(),
        ) != 0
        {
            memory = new16(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 {
            bytes
        } else {
            plain_size(item.add(8))
        };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

// ===========================================================================
// 3. StreamedChunks hooks (1 replace + 5 detours)
// ===========================================================================

pub(crate) fn pager_windows_known() -> bool {
    WINDOW_GLOBALS[0].load(Ordering::Relaxed) != 0
}

pub(crate) fn pager_windows() -> S4Windows {
    // SAFETY: title's globals, eight bytes each, in its mapped image.
    let read = |i: usize| unsafe {
        (WINDOW_GLOBALS[i].load(Ordering::Relaxed) as *const usize).read_volatile()
    };
    S4Windows {
        cpu: read(0),
        size: read(1),
        gpu: read(2),
    }
}

/// # Safety
/// `map` is a live resource map passed by the title.
unsafe fn physical_chunks(map: *const u8) -> Vec<(usize, usize)> {
    unsafe {
        let (virtuals, physicals) = (usize::from(map.read()), usize::from(map.add(1).read()));
        (virtuals..virtuals + physicals)
            .map(|i| {
                let chunk = map.add(16 + 24 * i).cast::<u64>();
                (
                    chunk.add(1).read_unaligned() as usize,
                    chunk.add(2).read_unaligned() as usize,
                )
            })
            .collect()
    }
}

/// In place of `xmem_pager_writeback_ranges_if_unaliased_q(map)` (`0x050F_75C0`).
extern "system" fn chunks_placed(map: *const u8) {
    // SAFETY: live resource map.
    let chunks = unsafe { physical_chunks(map) };
    (cb().streamed_placed)(pager_windows(), &chunks);
}

/// Detour for `xmem_stream_free_single_chunk_q(address, size, is_physical)` (`0x04F8_EB60`).
extern "system" fn chunk_released(address: u64, size: u64, is_physical: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_RELEASE.load(Ordering::Acquire)) };
    if is_physical & 0xff != 0 {
        (cb().streamed_released_chunk)(pager_windows(), address as usize, size as usize);
    }
    original(address, size, is_physical)
}

/// Detour for `xmem_resource_map_release_q(manager, map)` (`0x04F8_EA40`).
extern "system" fn map_released(manager: usize, map: *const u8) -> u64 {
    let original: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_RELEASE_MAP.load(Ordering::Acquire)) };
    // SAFETY: live resource map.
    let (whole, chunks) =
        unsafe { (map.add(2).cast::<u16>().read_unaligned() != 0, physical_chunks(map)) };
    let windows = pager_windows();
    for (address, size) in chunks {
        if address != 0 && (whole || size < 0x801) {
            (cb().streamed_released_in_map)(windows, address, size);
        }
    }
    original(manager, map)
}

fn vertex_copy_filled<const N: usize>(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_VERTEX_FILLS[N].load(Ordering::Acquire)) };
    let result = original(owner, b, c, d);
    // SAFETY: owner is live for this call (+32 copy, +32 vertex buffer object).
    let (memory, len) = unsafe {
        let copy = (owner as *const u8).add(32).cast::<usize>().read_unaligned();
        let buffer = if copy == 0 {
            0
        } else {
            (copy as *const u8).add(32).cast::<usize>().read_unaligned()
        };
        if buffer == 0 {
            (0, 0)
        } else {
            let b = buffer as *const u8;
            let count = b.add(8).cast::<u32>().read_unaligned() as usize;
            let stride = (b.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
            let mem = b.add(0x18).cast::<u64>().read_unaligned() as usize;
            (mem, count.saturating_mul(stride))
        }
    };
    (cb().streamed_filled)(pager_windows(), memory, len);
    result
}

extern "system" fn vertex_copy_filled_0(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<0>(owner, b, c, d)
}
extern "system" fn vertex_copy_filled_1(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<1>(owner, b, c, d)
}
extern "system" fn vertex_copy_filled_2(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<2>(owner, b, c, d)
}

// ===========================================================================
// 4. Shared `gbuf_release` (`0x04FA_FDB0`)
// ===========================================================================

fn pieces_ended_cb(object: usize, memory: usize) {
    (cb().pieces_ended)(object, memory);
}

extern "system" fn detour_gbuf_release_standalone(buffer: *const u8) -> u64 {
    let addr = buffer as usize;
    if addr >= 0x10000 && addr < 0x0000_8000_0000_0000 {
        // SAFETY: live `rage_gpu_buffer` (+0x18 memory).
        let memory = unsafe { buffer.add(0x18).cast::<u64>().read_unaligned() as usize };
        (cb().pieces_ended)(addr, memory);
    }
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_GBUF_RELEASE_STANDALONE.load(Ordering::Acquire)) };
    original(buffer)
}

// ===========================================================================
// 5. Two-phase installer & post-S2 gbuf_release chaining
// ===========================================================================

/// Verifies `expected` bytes at `base + rva` against mapped `image_size`.
/// Logs §10 `error!` with RVA, expected vs found hex on any mismatch.
unsafe fn verify_bytes(
    base: usize,
    image_size: usize,
    name: &str,
    rva: usize,
    expected: &[u8],
) -> bool {
    if rva.checked_add(expected.len()).is_none_or(|end| end > image_size) {
        tracing::error!(
            name,
            rva = format_args!("{rva:#x}"),
            len = expected.len(),
            image_size = format_args!("{image_size:#x}"),
            "ls_streaming_hooks: RVA out of image bounds"
        );
        return false;
    }
    // SAFETY: bounds checked above.
    let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
    if found != expected {
        tracing::error!(
            name,
            rva = format_args!("{rva:#x}"),
            expected = %hex_bytes(expected),
            found = %hex_bytes(found),
            "ls_streaming_hooks: prologue/instruction byte mismatch; refusing patch"
        );
        return false;
    }
    true
}

/// Phase 1 installer: installs `pieces` (6 replacements + 13 `+0x18 -> +0x38`
/// patches), `stream_pager` (5 replacements), and `streamed_final` (1 replace
/// + 5 detours) BEFORE S2 (`ls_buf_hooks::install`) and BEFORE `rage_hook` /
/// `larp_hooks`.
///
/// Strict no-op (zero bytes written) when `VICTORY_LS_STREAMING=0`.
///
/// # Safety
/// `base` is the mapped title image of length `image_size`; no title thread has started.
pub unsafe fn install_pre_s2(
    table: Option<&'static S4Hooks>,
    base: usize,
    image_size: usize,
    callbacks: S4Callbacks,
) -> S4InstallReport {
    if !larp_bus::ls_streaming_on() {
        return S4InstallReport::default();
    }
    let Some(t) = table else {
        tracing::error!(
            "VICTORY_LS_STREAMING=1: no S4 hook table for this executable build; leaving title unhooked"
        );
        return S4InstallReport::default();
    };
    let _ = CALLBACKS.set(callbacks);
    let mut report = S4InstallReport::default();

    // ---- Step A: `pieces` (6 replacements + 13 `+0x18 -> +0x38` patches, all-or-none) ----
    if larp_bus::ls_pieces_on() {
        let p = &t.pieces;
        let replacements: [(&HookFn, usize); 6] = [
            (&p.create, create as *const () as usize),
            (&p.lock, lock as *const () as usize),
            (&p.graphics_root_view, graphics_root_view as *const () as usize),
            (&p.compute_root_view, compute_root_view as *const () as usize),
            (&p.bvh_geometry, bvh_geometry as *const () as usize),
            (&p.uav_alias, uav_alias as *const () as usize),
        ];
        let mut all_ok = true;
        for (f, _) in &replacements {
            if !unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry) } {
                report.hooks_failed += 1;
                all_ok = false;
            }
        }
        for l in p.loads {
            if l.old.len() != l.new.len()
                || !unsafe { verify_bytes(base, image_size, l.name, l.rva, l.old) }
            {
                report.patches_failed += 1;
                all_ok = false;
            }
        }
        if all_ok {
            let _ = PIECES_AT.set(PiecesAt { p: *p, base });
            (callbacks.pieces_classes)(
                base + p.globals.placed_vtable,
                base + p.globals.vertex_vtable,
            );
            for l in p.loads {
                match unsafe { crate::detour::patch(base + l.rva, l.old, l.new) } {
                    Ok(()) => {
                        tracing::info!(
                            name = l.name,
                            rva = format_args!("{:#x}", l.rva),
                            "ls_streaming_hooks: patched +0x18 -> +0x38 load"
                        );
                        report.patches_installed += 1;
                    }
                    Err(e) => {
                        tracing::error!(
                            name = l.name,
                            rva = format_args!("{:#x}", l.rva),
                            error = %e,
                            "ls_streaming_hooks: load patch failed after verification"
                        );
                        report.patches_failed += 1;
                    }
                }
            }
            for (f, hook) in replacements {
                match unsafe { crate::detour::replace(base + f.rva, f.entry, hook) } {
                    Ok(()) => {
                        tracing::info!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            "ls_streaming_hooks: replacement installed (pieces)"
                        );
                        claim_rva(f.rva);
                        report.hooks_installed += 1;
                    }
                    Err(e) => {
                        tracing::error!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            error = %e,
                            "ls_streaming_hooks: replacement failed after verification (pieces)"
                        );
                        report.hooks_failed += 1;
                    }
                }
            }
            (callbacks.rootsize_hooked)();
            report.pieces_active = true;
        } else {
            tracing::warn!(
                "ls_streaming_hooks: pieces verification failed; skipping all 6 replacements and 13 load patches (all-or-none)"
            );
        }
    }

    // ---- Step B: `stream_pager` (5 replacements, all-or-none) ----
    if larp_bus::ls_pager_on() {
        let p = &t.stream_pager;
        let replacements: [(&HookFn, usize); 5] = [
            (&p.init, pager_init as *const () as usize),
            (&p.alloc_map, pager_alloc_map as *const () as usize),
            (&p.free_map, pager_free_map as *const () as usize),
            (&p.span_encode, pager_span_encode as *const () as usize),
            (&p.readback_dest, readback_dest as *const () as usize),
        ];
        let mut all_ok = true;
        for (f, _) in &replacements {
            if !unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry) } {
                report.hooks_failed += 1;
                all_ok = false;
            }
        }
        if all_ok {
            let _ = PAGER_GLOBALS.set(PagerGlobals {
                window_a: base + p.window_a,
                window_size: base + p.window_size,
                window_b: base + p.window_b,
                prereserved: base + p.prereserved,
                prereserved_size: base + p.prereserved_size,
                readback: p.readback_calls,
                base,
            });
            let budget = larp_bus::ls_stream_budget_bytes();
            (callbacks.pager_install)(
                S4PagerTitle {
                    lock: base + p.lock,
                    lock_fn: base + p.lock_fn,
                    unlock_fn: base + p.unlock_fn,
                    used: base + p.used,
                    budget: base + p.budget,
                    starved: base + p.starved,
                    peak: base + p.peak,
                    categories: base + p.categories,
                },
                callbacks.dstorage_destination_in_flight,
                budget,
            );
            for (f, hook) in replacements {
                match unsafe { crate::detour::replace(base + f.rva, f.entry, hook) } {
                    Ok(()) => {
                        tracing::info!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            "ls_streaming_hooks: replacement installed (stream_pager)"
                        );
                        claim_rva(f.rva);
                        report.hooks_installed += 1;
                    }
                    Err(e) => {
                        tracing::error!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            error = %e,
                            "ls_streaming_hooks: replacement failed after verification (stream_pager)"
                        );
                        report.hooks_failed += 1;
                    }
                }
            }
            report.pager_active = true;
        } else {
            tracing::warn!(
                "ls_streaming_hooks: stream_pager verification failed; skipping all 5 replacements (all-or-none)"
            );
        }
    }

    // ---- Step C: `streamed_final` (1 replacement + 5 detours) ----
    if larp_bus::ls_streamed_on() {
        let s = &t.streamed;
        for (slot, rva) in WINDOW_GLOBALS
            .iter()
            .zip([s.window_a, s.window_size, s.window_b])
        {
            slot.store(base + rva, Ordering::Relaxed);
        }
        let fills = [
            vertex_copy_filled_0 as *const () as usize,
            vertex_copy_filled_1 as *const () as usize,
            vertex_copy_filled_2 as *const () as usize,
        ];
        for ((f, hook), orig) in s.vertex_copy_fills.iter().zip(fills).zip(&ORIG_VERTEX_FILLS) {
            if unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry) } {
                match unsafe {
                    crate::detour::detour(base + f.rva, f.entry, f.rip_relative, hook, orig)
                } {
                    Ok(()) => {
                        tracing::info!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            "ls_streaming_hooks: detour installed (streamed_final)"
                        );
                        report.hooks_installed += 1;
                    }
                    Err(e) => {
                        tracing::error!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            error = %e,
                            "ls_streaming_hooks: detour failed (streamed_final)"
                        );
                        report.hooks_failed += 1;
                    }
                }
            } else {
                report.hooks_failed += 1;
            }
        }
        // Releases first so no range can get stuck final if placement succeeds without release.
        let mut releases_ok = true;
        let release_detours = [
            (&s.release, chunk_released as *const () as usize, &ORIG_RELEASE),
            (
                &s.release_map,
                map_released as *const () as usize,
                &ORIG_RELEASE_MAP,
            ),
        ];
        for (f, hook, orig) in release_detours {
            if unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry) } {
                match unsafe {
                    crate::detour::detour(base + f.rva, f.entry, f.rip_relative, hook, orig)
                } {
                    Ok(()) => {
                        tracing::info!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            "ls_streaming_hooks: detour installed (streamed_final)"
                        );
                        report.hooks_installed += 1;
                    }
                    Err(e) => {
                        tracing::error!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            error = %e,
                            "ls_streaming_hooks: release detour failed (streamed_final)"
                        );
                        report.hooks_failed += 1;
                        releases_ok = false;
                    }
                }
            } else {
                report.hooks_failed += 1;
                releases_ok = false;
            }
        }
        if releases_ok {
            let f = &s.place;
            if unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry) } {
                match unsafe {
                    crate::detour::replace(
                        base + f.rva,
                        f.entry,
                        chunks_placed as *const () as usize,
                    )
                } {
                    Ok(()) => {
                        tracing::info!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            "ls_streaming_hooks: replacement installed (streamed_final)"
                        );
                        report.hooks_installed += 1;
                        report.streamed_active = true;
                    }
                    Err(e) => {
                        tracing::error!(
                            name = f.name,
                            rva = format_args!("{:#x}", f.rva),
                            error = %e,
                            "ls_streaming_hooks: place replacement failed (streamed_final)"
                        );
                        report.hooks_failed += 1;
                    }
                }
            } else {
                report.hooks_failed += 1;
            }
        } else {
            tracing::warn!(
                "ls_streaming_hooks: release detours incomplete; leaving streamed_final placement unhooked"
            );
        }
    }

    report
}

/// Phase 2 installer (run immediately AFTER `ls_buf_hooks::install`): wires
/// `gbuf_release` (`0x04FA_FDB0`) cleanly without double-hooking:
/// - If S2 (`ls_buf_hooks`) claimed `0x04FA_FDB0`, chains via
///   `ls_buf_hooks::register_pieces_ended_cb`.
/// - Otherwise installs S4's standalone detour on `0x04FA_FDB0` and claims it
///   so `larp_hooks` never double-hooks it.
///
/// Also emits the single §10 startup summary line `VICTORY_LS_STREAMING on: ...`.
///
/// # Safety
/// `base` is the mapped title image of length `image_size`; no title thread has started.
pub unsafe fn install_post_s2(
    table: Option<&'static S4Hooks>,
    base: usize,
    image_size: usize,
    report: &mut S4InstallReport,
) {
    if !larp_bus::ls_streaming_on() {
        return;
    }
    let Some(t) = table else {
        return;
    };
    let f = &t.gbuf_release;
    if report.pieces_active {
        if crate::ls_buf_hooks::is_rva_claimed_by_s2(f.rva) {
            crate::ls_buf_hooks::register_pieces_ended_cb(pieces_ended_cb);
            report.gbuf_release_chained_s2 = true;
            tracing::info!(
                name = f.name,
                rva = format_args!("{:#x}", f.rva),
                "ls_streaming_hooks: chained pieces::ended through S2 ls_buf_hooks::register_pieces_ended_cb (no double hook)"
            );
        } else if unsafe { verify_bytes(base, image_size, f.name, f.rva, f.entry) } {
            match unsafe {
                crate::detour::detour(
                    base + f.rva,
                    f.entry,
                    f.rip_relative,
                    detour_gbuf_release_standalone as *const () as usize,
                    &ORIG_GBUF_RELEASE_STANDALONE,
                )
            } {
                Ok(()) => {
                    claim_rva(f.rva);
                    report.hooks_installed += 1;
                    report.gbuf_release_standalone = true;
                    tracing::info!(
                        name = f.name,
                        rva = format_args!("{:#x}", f.rva),
                        "ls_streaming_hooks: standalone detour installed for gbuf_release"
                    );
                }
                Err(e) => {
                    tracing::error!(
                        name = f.name,
                        rva = format_args!("{:#x}", f.rva),
                        error = %e,
                        "ls_streaming_hooks: standalone gbuf_release detour failed"
                    );
                    report.hooks_failed += 1;
                }
            }
        } else {
            report.hooks_failed += 1;
        }
    }

    if larp_bus::take_ls_streaming_startup_log() {
        let gbuf_mode = if report.gbuf_release_chained_s2 {
            "chained-s2"
        } else if report.gbuf_release_standalone {
            "standalone"
        } else {
            "inactive"
        };
        tracing::info!(
            hooks_installed = report.hooks_installed,
            hooks_failed = report.hooks_failed,
            patches_installed = report.patches_installed,
            patches_failed = report.patches_failed,
            pieces = report.pieces_active,
            pager = report.pager_active,
            streamed = report.streamed_active,
            gbuf_release = gbuf_mode,
            "VICTORY_LS_STREAMING on: hooks={} (failed={}), +0x18->+0x38 patches={}/13, gbuf_release={}, destinations=active, bcpack-cache=preserved, stream_prefetch=preserved",
            report.hooks_installed,
            report.hooks_failed,
            report.patches_installed,
            gbuf_mode,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_s4_default_off_is_strict_noop_and_claims_nothing() {
        if std::env::var_os("VICTORY_LS_STREAMING").is_none() {
            assert!(!larp_bus::ls_streaming_on());
            extern "system" fn dummy_alloc(
                _: *mut c_void,
                _: usize,
                _: u32,
                _: u64,
                _: u32,
            ) -> *mut c_void {
                std::ptr::null_mut()
            }
            let cbs = S4Callbacks {
                xmem_virtual_alloc: dummy_alloc,
                dstorage_destination_in_flight: |_, _| false,
                pager_install: |_, _, _| {},
                pager_open: |_, _| {},
                pager_not_reserved: |_| {},
                pager_alloc_map: |_| false,
                pager_free_map: |_| {},
                pieces_open: |_, _| {},
                pieces_not_reserved: |_| {},
                pieces_classes: |_, _| {},
                pieces_holds: |_, _| false,
                pieces_system: |_| None,
                pieces_make: |_, _, _, _, _| None,
                pieces_unmade: |_| {},
                pieces_ended: |_, _| {},
                pieces_alias_source: |_, _| None,
                streamed_placed: |_, _| {},
                streamed_filled: |_, _, _| {},
                streamed_released_chunk: |_, _, _| {},
                streamed_released_in_map: |_, _, _| {},
                rootsize_hooked: || {},
                rootsize_learned: |_, _, _| {},
            };
            let mut r = unsafe { install_pre_s2(None, 0, 0, cbs) };
            unsafe { install_post_s2(None, 0, 0, &mut r) };
            assert_eq!(r, S4InstallReport::default());
            assert!(!is_rva_claimed(0x0006_DC20));
            assert!(!is_rva_claimed(0x04FA_FDB0));
            assert!(!is_rva_claimed(0x01E6_C110));
        }
    }

    #[test]
    fn pieces_s4_shared_rva_claim_prevents_double_hook() {
        // Verify `ls_buf_hooks::is_rva_claimed` delegates to S4 claims as well.
        assert!(!is_rva_claimed(0));
        assert!(!crate::ls_buf_hooks::is_rva_claimed(0));
        let synthetic_rva = 0x05FF_EE10;
        assert!(!crate::ls_buf_hooks::is_rva_claimed(synthetic_rva));
        claim_rva(synthetic_rva);
        assert!(is_rva_claimed(synthetic_rva));
        assert!(crate::ls_buf_hooks::is_rva_claimed(synthetic_rva));
        // Reset slot so other tests see clean state.
        for slot in &CLAIMED_RVAS {
            let _ = slot.compare_exchange(synthetic_rva, 0, Ordering::AcqRel, Ordering::Acquire);
        }
        assert!(!is_rva_claimed(synthetic_rva));
    }

    #[test]
    fn pager_arena_candidates_steps_down_monotonically() {
        let c24: Vec<usize> = pager_arena_candidates(24usize << 30).collect();
        assert_eq!(
            c24,
            vec![24usize << 30, 16usize << 30, 12usize << 30, 8usize << 30, 6usize << 30, 4usize << 30]
        );
        let c16: Vec<usize> = pager_arena_candidates(16usize << 30).collect();
        assert_eq!(
            c16,
            vec![16usize << 30, 12usize << 30, 8usize << 30, 6usize << 30, 4usize << 30]
        );
        let c4: Vec<usize> = pager_arena_candidates(4usize << 30).collect();
        assert_eq!(c4, vec![4usize << 30]);
    }
}
