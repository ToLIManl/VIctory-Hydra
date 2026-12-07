//! S2 unified title hook installer & dispatchers (`finals` / `wcheap` /
//! `bufobj` / `wcdemand` / `rootsize`).
//!
//! Ported from `larp-amd-main/apps/larp/src/hooks.rs` (`wcheap_final`,
//! `capacities`) and `apps/larp/src/pieces.rs` (`gbuf_create_resource`,
//! `tex_lock`, `gctx_set_root_srv`, `cctx_set_root_srv`), adapted onto
//! `victory_loader::detour` with:
//! - Default-OFF gating (`VICTORY_LS_FINALS`, `VICTORY_LS_BUFOBJ`, `VICTORY_LS_WCDEMAND`).
//! - Mutual-exclusion guard against legacy `VICTORY_LARP_BUFOBJ` /
//!   `VICTORY_FED_GBUF_VEH` / `VICTORY_FED_WC_NO_BACK=gbuf*`.
//! - Unified dispatchers on the 4 shared RVAs (`0x0006_DC20`, `0x04FA_FDB0`,
//!   `0x0512_1690`, `0x04E8_ABE0`) so legacy `VICTORY_TEXEVENTS`, S4
//!   (`pieces::ended`), and S5 (`texevents::unlocking`) chain cleanly without
//!   ever double-hooking an RVA.
//! - §10 logging: `info` per installed hook (RVA + name), `error` on failure
//!   (RVA + expected vs found hex bytes), and one concise summary line per
//!   enabled flag.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use victory_core::larp_bus;
use victory_core::ls_buf_hooks::{HookFn, S2Hooks, S2Lock, S2Resource, WC_HEAP_EXPANDED};
#[cfg(feature = "diagnostics")]
use victory_core::ls_buf_hooks::S2RingWatch;

/// Callback table supplied by the launcher (`apps/victory`) to bridge
/// `victory-loader` into `victory-hle` / `victory-gpu` without a circular crate
/// dependency.
#[derive(Clone, Copy)]
pub struct S2Callbacks {
    pub title_wc_heap: fn(usize),
    pub wcheap_creating: fn(u16, u16, bool, bool),
    pub wcheap_created: fn(S2Resource, bool),
    pub wcheap_created_borrowed: fn(S2Resource),
    pub wcheap_create_ended: fn(bool),
    pub wcheap_locked: fn(S2Lock),
    pub wcheap_unlocking: fn(S2Lock),
    pub wcheap_released: fn(usize, u8),
    pub wcheap_buffer_releasing: fn(S2Resource),
    pub wcheap_ring_filling: fn(bool),
    pub wcheap_taken_rings_making: fn(bool),
    pub wcheap_object_rings_making: fn(bool),
    pub wcheap_borrowed_releases_seen: fn(),
    #[cfg(feature = "diagnostics")]
    pub wcheap_watch_rings: fn(S2RingWatch),
    #[cfg(feature = "diagnostics")]
    pub wcheap_watched_ring_locked: fn(usize, usize, Option<u8>, [usize; 3], u8, u64),
    pub rootsize_hooked: fn(),
    pub rootsize_learned: fn(bool, u64, u64),
    pub wcdemand_arm: fn(usize),
    pub wcdemand_allocated: fn(usize, usize, usize),
    pub wcdemand_freeing: fn(usize, usize),
}

/// Summary of what [`install`] placed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InstallReport {
    pub hooks_installed: usize,
    pub hooks_failed: usize,
    pub wcheap_active: bool,
    pub borrowed_releases_seen: bool,
    pub rootsize_hooked: bool,
    pub wcdemand_armed: bool,
    pub wc_heap_sizes_patched: usize,
}

static CALLBACKS: OnceLock<S2Callbacks> = OnceLock::new();
static WCHEAP_ACTIVE: AtomicBool = AtomicBool::new(false);

// Trampoline originals for every S2 detour.
static ORIG_GBUF_CREATE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GBUF_RELEASE: AtomicUsize = AtomicUsize::new(0);
static ORIG_RELEASE_PARTS: AtomicUsize = AtomicUsize::new(0);
static ORIG_RING_FILL: AtomicUsize = AtomicUsize::new(0);
static ORIG_TEX_LOCK: AtomicUsize = AtomicUsize::new(0);
static ORIG_TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static ORIG_TAKEN_RINGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static ORIG_OBJECT_RINGS: [AtomicUsize; 1] = [const { AtomicUsize::new(0) }; 1];
#[cfg(feature = "diagnostics")]
static ORIG_RING_LOCK: AtomicUsize = AtomicUsize::new(0);
static ORIG_GCTX_ROOT_SRV: AtomicUsize = AtomicUsize::new(0);
static ORIG_CCTX_ROOT_SRV: AtomicUsize = AtomicUsize::new(0);
static ORIG_WC_HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);
static ORIG_WC_HEAP_FREE: AtomicUsize = AtomicUsize::new(0);

#[cfg(feature = "diagnostics")]
static WATCHED_RINGS: [(AtomicUsize, AtomicUsize); 2] =
    [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 2];

// Claimed shared RVAs (0 = unclaimed) so `larp_hooks.rs` never double-hooks them.
static CLAIMED_GBUF_CREATE: AtomicUsize = AtomicUsize::new(0);
static CLAIMED_GBUF_RELEASE: AtomicUsize = AtomicUsize::new(0);
static CLAIMED_TEX_LOCK: AtomicUsize = AtomicUsize::new(0);
static CLAIMED_TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);

// S4 & S5 chain extension points (atomic fn pointers; 0 = unset).
static PIECES_ENDED_CB: AtomicUsize = AtomicUsize::new(0);
static TEXEVENTS_UNLOCK_CB: AtomicUsize = AtomicUsize::new(0);

/// S4 (`streaming` / `pieces`) extension hook on `gbuf_release` (`0x04FA_FDB0`):
/// invoked with `(buffer_obj_addr, resource_memory_addr)` right before
/// `wcheap::buffer_releasing` and the original function.
pub fn register_pieces_ended_cb(cb: fn(usize, usize)) {
    PIECES_ENDED_CB.store(cb as usize, Ordering::Release);
}

/// S5 (`texevents`) extension hook on `tex_unlock` (`0x04E8_ABE0`):
/// invoked with `Some(lock_mode)` before the original `tex_unlock` and `None`
/// immediately after.
pub fn register_texevents_unlock_cb(cb: fn(Option<u8>)) {
    TEXEVENTS_UNLOCK_CB.store(cb as usize, Ordering::Release);
}

/// Returns true if S2 (`ls_buf_hooks`) itself installed a detour at `rva`.
pub(crate) fn is_rva_claimed_by_s2(rva: usize) -> bool {
    if rva == 0 {
        return false;
    }
    CLAIMED_GBUF_CREATE.load(Ordering::Acquire) == rva
        || CLAIMED_GBUF_RELEASE.load(Ordering::Acquire) == rva
        || CLAIMED_TEX_LOCK.load(Ordering::Acquire) == rva
        || CLAIMED_TEX_UNLOCK.load(Ordering::Acquire) == rva
}

/// Returns true if S2 (`ls_buf_hooks`) or S4 (`ls_streaming_hooks`) has already
/// installed a unified detour/replacement at `rva`.
/// Checked by `larp_hooks.rs` to prevent double-hooking any shared RVA.
pub fn is_rva_claimed(rva: usize) -> bool {
    is_rva_claimed_by_s2(rva)
        || crate::ls_streaming_hooks::is_rva_claimed(rva)
        || crate::ls_tex_hooks::is_rva_claimed(rva)
}

/// Bridge called by S4 (`ls_streaming_hooks::create`) when S2 + S4 are both ON.
///
/// # Safety
/// `buf` is a live `rage_gpu_buffer` with bind & mem_flags set before creation.
pub(crate) unsafe fn notify_wcheap_creating_at(buf: *const u8, allocates: bool, data: bool) {
    if WCHEAP_ACTIVE.load(Ordering::Acquire) && valid_ptr(buf as usize) && let Some(c) = cb() {
        let before = unsafe { resource_at(buf) };
        (c.wcheap_creating)(before.bind, before.mem_flags, allocates, data);
    }
}

/// Bridge called by S4 (`ls_streaming_hooks::create`) after `create_buffer` succeeds.
///
/// # Safety
/// `buf` is a live `rage_gpu_buffer` whose fields were populated by creation.
pub(crate) unsafe fn notify_wcheap_created_at(buf: *const u8, allocates: bool, data: bool) {
    if WCHEAP_ACTIVE.load(Ordering::Acquire) && valid_ptr(buf as usize) && let Some(c) = cb() {
        let resource = unsafe { resource_at(buf) };
        if allocates {
            (c.wcheap_created)(resource, data);
        } else {
            (c.wcheap_created_borrowed)(resource);
        }
    }
}

/// Bridge called by S4 (`ls_streaming_hooks::create`) at the end of `create`.
pub(crate) fn notify_wcheap_create_ended(ok: bool) {
    if WCHEAP_ACTIVE.load(Ordering::Acquire) && let Some(c) = cb() {
        (c.wcheap_create_ended)(ok);
    }
}

/// Bridge called by S4 (`ls_streaming_hooks::lock`) after `lock_resource` succeeds.
///
/// # Safety
/// `lock` is a live 64-byte `rage_tex_lock` record.
pub(crate) unsafe fn notify_wcheap_locked_at(lock: *const u8) {
    if WCHEAP_ACTIVE.load(Ordering::Acquire) && valid_ptr(lock as usize) && let Some(c) = cb() {
        let snap = unsafe { lock_at(lock) };
        (c.wcheap_locked)(snap);
    }
}

/// Bridge called by S4 (`ls_streaming_hooks::lock`) when legacy `VICTORY_TEXEVENTS=1`
/// is co-enabled with S4.
///
/// # Safety
/// `lock_info` is a live `rage_tex_lock` record.
pub(crate) unsafe fn notify_legacy_tex_lock_at(lock_info: usize) {
    if let Some(ev) = unsafe { decode_legacy_tex_lock(lock_info) } {
        larp_bus::notify_tex_lock_done(&ev);
    }
}

#[inline]
fn valid_ptr(p: usize) -> bool {
    p >= 0x10000 && p < 0x0000_8000_0000_0000
}

#[inline]
fn cb() -> Option<&'static S2Callbacks> {
    CALLBACKS.get()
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

/// Snapshot of a `rage_gpu_buffer` header at `resource`.
///
/// # Safety
/// `resource` must point to a live `rage_gpu_buffer` header for the call.
unsafe fn resource_at(resource: *const u8) -> S2Resource {
    unsafe {
        let count = resource.add(8).cast::<u32>().read_unaligned() as usize;
        let stride = (resource.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
        S2Resource {
            mem_flags: resource.add(0x10).cast::<u16>().read_unaligned(),
            bind: resource.add(0xE).cast::<u16>().read_unaligned(),
            memory: resource.add(0x18).cast::<u64>().read_unaligned() as usize,
            len: count.saturating_mul(stride),
        }
    }
}

/// Snapshot of a `rage_tex_lock` record at `lock`.
///
/// # Safety
/// `lock` must point to a live 64-byte `rage_tex_lock` record for the call.
unsafe fn lock_at(lock: *const u8) -> S2Lock {
    unsafe {
        let resource = lock.add(0x30).cast::<u64>().read_unaligned() as *const u8;
        S2Lock {
            ptr: lock.cast::<u64>().read_unaligned() as usize,
            size: lock.add(0x18).cast::<u32>().read_unaligned() as usize,
            mode: lock.add(0x3C).read(),
            resource: (valid_ptr(resource as usize)).then(|| resource_at(resource)),
        }
    }
}

/// Decodes a `rage_tex_lock` into the legacy `larp_bus::TexLockEvent` when
/// `VICTORY_TEXEVENTS=1` is co-enabled with S2.
///
/// # Safety
/// `lock_info` must be a valid pointer to a live `rage_tex_lock` record.
unsafe fn decode_legacy_tex_lock(lock_info: usize) -> Option<larp_bus::TexLockEvent> {
    if !valid_ptr(lock_info) {
        return None;
    }
    unsafe {
        let p = lock_info as *const u8;
        let locked_ptr = p.cast::<usize>().read_unaligned();
        let row_pitch = p.add(0x08).cast::<u32>().read_unaligned();
        let slice_pitch = p.add(0x0C).cast::<u32>().read_unaligned();
        let resource = p.add(0x10).cast::<usize>().read_unaligned();
        let locked_len = p.add(0x18).cast::<u32>().read_unaligned();
        let range_begin = p.add(0x20).cast::<u64>().read_unaligned();
        let range_end = p.add(0x28).cast::<u64>().read_unaligned();
        let gbuf = p.add(0x30).cast::<usize>().read_unaligned();
        let subresource = p.add(0x38).cast::<u32>().read_unaligned();
        let lock_mode = p.add(0x3C).read();
        let (is_texture_lock, gbuf_va) = if valid_ptr(gbuf) {
            let g = gbuf as *const u8;
            let flags_10 = g.add(0x10).cast::<u16>().read_unaligned();
            let va = g.add(0x18).cast::<usize>().read_unaligned();
            ((flags_10 & 0x1F80) == 0x0980, va)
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
}

// ---------------------------------------------------------------------------
// Detour Wrappers
// ---------------------------------------------------------------------------

/// Unified detour for `gbuf_create_resource(buf, init) -> bool` (`0x0006_DC20`).
extern "system" fn detour_gbuf_create(buf: usize, init: usize) -> u64 {
    let active = WCHEAP_ACTIVE.load(Ordering::Acquire) && valid_ptr(buf);
    let (allocates, data) = if !valid_ptr(init) {
        (true, false)
    } else {
        // SAFETY: `init` is a live `rage_buffer_init_data` (+0 source, +0x10 external memory).
        unsafe {
            let p = init as *const u8;
            (p.add(0x10).cast::<u64>().read_unaligned() == 0, p.cast::<u64>().read_unaligned() != 0)
        }
    };
    if active && let Some(c) = cb() {
        // SAFETY: `buf` is a live `rage_gpu_buffer`; its bind and mem_flags are set before the call.
        let before = unsafe { resource_at(buf as *const u8) };
        (c.wcheap_creating)(before.bind, before.mem_flags, allocates, data);
    }
    // SAFETY: trampoline to original `gbuf_create_resource`.
    let original: extern "system" fn(usize, usize) -> u64 =
        unsafe { std::mem::transmute(ORIG_GBUF_CREATE.load(Ordering::Acquire)) };
    let ret = original(buf, init);
    if active && let Some(c) = cb() {
        let ok = (ret & 0xFF) != 0;
        if ok {
            // SAFETY: `buf` succeeded creation; +0x18/+0x08/+0x0C/+0x0E/+0x10 are populated.
            let resource = unsafe { resource_at(buf as *const u8) };
            if allocates {
                (c.wcheap_created)(resource, data);
            } else {
                (c.wcheap_created_borrowed)(resource);
            }
        }
        (c.wcheap_create_ended)(ok);
    }
    ret
}

/// Unified detour for `gbuf_release(buffer)` (`0x04FA_FDB0`).
/// Chains S4 (`pieces::ended`) + S2 (`wcheap::buffer_releasing`).
extern "system" fn detour_gbuf_release(buffer: *const u8) -> u64 {
    if valid_ptr(buffer as usize) {
        // SAFETY: `buffer` is a live `rage_gpu_buffer` for this call.
        let resource = unsafe { resource_at(buffer) };
        let pieces_cb = PIECES_ENDED_CB.load(Ordering::Acquire);
        if pieces_cb != 0 {
            // SAFETY: registered via `register_pieces_ended_cb(fn(usize, usize))`.
            let f: fn(usize, usize) = unsafe { std::mem::transmute(pieces_cb) };
            f(buffer as usize, resource.memory);
        }
        if WCHEAP_ACTIVE.load(Ordering::Acquire) && let Some(c) = cb() {
            (c.wcheap_buffer_releasing)(resource);
        }
    }
    // SAFETY: trampoline to original `gbuf_release`.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_GBUF_RELEASE.load(Ordering::Acquire)) };
    original(buffer)
}

/// Detour for `gbuf_release_parts(parts)` (`0x04FA_FE10`).
extern "system" fn detour_release_parts(parts: *const u8) -> u64 {
    if WCHEAP_ACTIVE.load(Ordering::Acquire) && valid_ptr(parts as usize) && let Some(c) = cb() {
        // SAFETY: `parts` is alive for this call (+0x18 memory, +0x10 cpu_kind).
        let (memory, cpu_kind) = unsafe {
            (parts.add(0x18).cast::<u64>().read_unaligned() as usize, parts.add(0x10).read())
        };
        (c.wcheap_released)(memory, cpu_kind);
    }
    // SAFETY: trampoline to original `gbuf_release_parts`.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_RELEASE_PARTS.load(Ordering::Acquire)) };
    original(parts)
}

/// Detour for `gbuf_ring_fill(ring, flags, factory) -> bool` (`0x0249_59D0`).
extern "system" fn detour_ring_fill(ring: *mut u8, flags: u32, factory: *const u8) -> u64 {
    // SAFETY: trampoline to original `gbuf_ring_fill`.
    let original: extern "system" fn(*mut u8, u32, *const u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_RING_FILL.load(Ordering::Acquire)) };
    if let Some(c) = cb() {
        (c.wcheap_ring_filling)(true);
        let result = original(ring, flags, factory);
        (c.wcheap_ring_filling)(false);
        result
    } else {
        original(ring, flags, factory)
    }
}

/// Detour for `taken_rings[N]` (`0x05D1_58A0`, `0x0022_C990`, `0x015E_1170`, `0x00CB_C970`).
extern "system" fn detour_taken_rings<const N: usize>(a: u64, b: u64, c_arg: u64, d: u64) -> u64 {
    // SAFETY: trampoline to original `taken_rings[N]`.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_TAKEN_RINGS[N].load(Ordering::Acquire)) };
    if let Some(c) = cb() {
        (c.wcheap_taken_rings_making)(true);
        let result = original(a, b, c_arg, d);
        (c.wcheap_taken_rings_making)(false);
        result
    } else {
        original(a, b, c_arg, d)
    }
}

/// Detour for `object_rings[N]` (`0x00CB_BFE0`, `gbuf_rec64_ring_create`).
extern "system" fn detour_object_rings<const N: usize>(a: u64, b: u64, c_arg: u64, d: u64) -> u64 {
    // SAFETY: trampoline to original `object_rings[N]`.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_OBJECT_RINGS[N].load(Ordering::Acquire)) };
    if let Some(c) = cb() {
        (c.wcheap_object_rings_making)(true);
        let result = original(a, b, c_arg, d);
        (c.wcheap_object_rings_making)(false);
        result
    } else {
        original(a, b, c_arg, d)
    }
}

/// Unified detour for `tex_lock(lock, ...)` (`0x0512_1690`).
/// Dispatches to both S2 `wcheap::locked` and legacy `VICTORY_TEXEVENTS`.
extern "system" fn detour_tex_lock(lock: usize, a2: usize, a3: usize, a4: usize) -> u64 {
    // SAFETY: trampoline to original `tex_lock`.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(ORIG_TEX_LOCK.load(Ordering::Acquire)) };
    let ret = original(lock, a2, a3, a4);
    if (ret & 0xFF) != 0 && WCHEAP_ACTIVE.load(Ordering::Acquire) && valid_ptr(lock) && let Some(c) = cb() {
        // SAFETY: `lock` is a live `rage_tex_lock` after successful lock.
        let l = unsafe { lock_at(lock as *const u8) };
        (c.wcheap_locked)(l);
    }
    if larp_bus::texevents_on() {
        larp_bus::note_tex_lock_call();
        if let Some(ev) = unsafe { decode_legacy_tex_lock(lock) } {
            larp_bus::notify_tex_lock_done(&ev);
        }
    }
    ret
}

/// Unified detour for `tex_unlock(lock)` (`0x04E8_ABE0`).
/// Chains S2 `wcheap::unlocking`, S5 (`register_texevents_unlock_cb`), and legacy
/// `VICTORY_TEXEVENTS` cleanly without double-hooking.
extern "system" fn detour_tex_unlock(lock: *mut u8) -> u64 {
    // SAFETY: trampoline to original `tex_unlock`.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_TEX_UNLOCK.load(Ordering::Acquire)) };

    let valid = valid_ptr(lock as usize);
    let mode = if valid {
        // SAFETY: `lock` is a live `rage_tex_lock` for this call.
        let l = unsafe { lock_at(lock) };
        if WCHEAP_ACTIVE.load(Ordering::Acquire) && let Some(c) = cb() {
            (c.wcheap_unlocking)(l);
        }
        Some(l.mode)
    } else {
        None
    };

    let s5_cb = TEXEVENTS_UNLOCK_CB.load(Ordering::Acquire);
    if s5_cb != 0 && let Some(m) = mode {
        // SAFETY: registered via `register_texevents_unlock_cb(fn(Option<u8>))`.
        let f: fn(Option<u8>) = unsafe { std::mem::transmute(s5_cb) };
        f(Some(m));
    }

    let result = if larp_bus::texevents_on() {
        if let Some(ev) = unsafe { decode_legacy_tex_lock(lock as usize) } {
            let has_map = ev.resource != 0;
            larp_bus::note_tex_unlock_call(has_map);
            if has_map {
                let _guard = larp_bus::enter_tex_unlock_mode(ev.lock_mode);
                original(lock)
            } else {
                if ev.lock_mode == larp_bus::TEX_LOCK_MODE_WRITE && ev.is_texture_lock {
                    larp_bus::notify_tex_unlock_pre(&ev);
                }
                original(lock)
            }
        } else {
            larp_bus::note_tex_unlock_call(false);
            original(lock)
        }
    } else {
        original(lock)
    };

    if s5_cb != 0 && mode.is_some() {
        // SAFETY: registered via `register_texevents_unlock_cb(fn(Option<u8>))`.
        let f: fn(Option<u8>) = unsafe { std::mem::transmute(s5_cb) };
        f(None);
    }

    result
}

/// Diagnostics-only detour for `gbuf_ring_lock_write(ring, lock) -> bool` (`0x0512_1550`).
#[cfg(feature = "diagnostics")]
extern "system" fn detour_ring_lock(ring: usize, lock: *mut u8) -> u64 {
    // SAFETY: trampoline to original `gbuf_ring_lock_write`.
    let original: extern "system" fn(usize, *mut u8) -> u64 =
        unsafe { std::mem::transmute(ORIG_RING_LOCK.load(Ordering::Acquire)) };
    let result = original(ring, lock);
    if (result & 0xFF) != 0 && valid_ptr(ring) && valid_ptr(lock as usize) {
        report_watched_ring(ring, lock);
    }
    result
}

#[cfg(feature = "diagnostics")]
fn report_watched_ring(ring: usize, lock: *const u8) {
    let Some(c) = cb() else {
        return;
    };
    for (global, name) in &WATCHED_RINGS {
        let global = global.load(Ordering::Relaxed);
        if global == 0 || unsafe { (global as *const usize).read_volatile() } != ring {
            continue;
        }
        unsafe {
            let ring_at = ring as *const u8;
            let count: u8 = if ring_at.add(0x18).cast::<u32>().read_unaligned() & 2 != 0 { 3 } else { 2 };
            let resource = lock.add(0x30).cast::<usize>().read_unaligned();
            let mut members = [0usize; 3];
            let mut member = None;
            for i in 0..count as usize {
                let buffer = ring_at.add(8 * i).cast::<usize>().read_unaligned();
                if valid_ptr(buffer) {
                    members[i] = (buffer as *const u8).add(0x18).cast::<usize>().read_unaligned();
                }
                if buffer == resource {
                    member = Some(i as u8);
                }
            }
            let counter = ring_at.add(0x20).cast::<u64>().read_unaligned();
            (c.wcheap_watched_ring_locked)(
                name.load(Ordering::Relaxed),
                ring,
                member,
                members,
                count,
                counter,
            );
        }
        return;
    }
}

/// Detour for `gctx_set_root_srv(context, address, size) -> size` (`0x04F8_0240`).
extern "system" fn detour_gctx_root_srv(context: usize, address: u64, size: u64) -> u64 {
    // SAFETY: trampoline to original `gctx_set_root_srv`.
    let original: extern "system" fn(usize, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_GCTX_ROOT_SRV.load(Ordering::Acquire)) };
    let ret = original(context, address, size);
    if let Some(c) = cb() {
        (c.rootsize_learned)(false, address, u64::from(size as u32));
    }
    ret
}

/// Detour for `cctx_set_root_srv(context, address, size) -> size` (`0x0248_FF90`).
extern "system" fn detour_cctx_root_srv(context: usize, address: u64, size: u64) -> u64 {
    // SAFETY: trampoline to original `cctx_set_root_srv`.
    let original: extern "system" fn(usize, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_CCTX_ROOT_SRV.load(Ordering::Acquire)) };
    let ret = original(context, address, size);
    if let Some(c) = cb() {
        (c.rootsize_learned)(true, address, u64::from(size as u32));
    }
    ret
}

/// Detour for `xmem_extheap_alloc_vfn(allocator, size, align) -> ptr` (`0x0221_A620`).
extern "system" fn detour_wc_heap_alloc(allocator: u64, size: u64, align: u64) -> u64 {
    // SAFETY: trampoline to original `xmem_extheap_alloc_vfn`.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_WC_HEAP_ALLOC.load(Ordering::Acquire)) };
    let at = original(allocator, size, align);
    if let Some(c) = cb() {
        (c.wcdemand_allocated)(allocator as usize, at as usize, size as usize);
    }
    at
}

/// Detour for `xmem_extheap_free_vfn(allocator, address)` (`0x053E_A000`).
extern "system" fn detour_wc_heap_free(allocator: u64, at: u64) -> u64 {
    if let Some(c) = cb() {
        (c.wcdemand_freeing)(allocator as usize, at as usize);
    }
    // SAFETY: trampoline to original `xmem_extheap_free_vfn`.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(ORIG_WC_HEAP_FREE.load(Ordering::Acquire)) };
    original(allocator, at)
}

// ---------------------------------------------------------------------------
// Installation Helper & Entry Point
// ---------------------------------------------------------------------------

/// Installs one verified detour, emitting §10 `info` on success (RVA + name)
/// and `error` on failure (RVA + expected vs found bytes).
///
/// # Safety
/// `base` is the mapped title image; no title threads have started yet.
unsafe fn install_one(
    base: usize,
    image_size: usize,
    f: &HookFn,
    hook: usize,
    original: &AtomicUsize,
    report: &mut InstallReport,
) -> bool {
    if f.rva.checked_add(f.entry.len()).is_none_or(|end| end > image_size) {
        tracing::error!(
            name = f.name,
            rva = format_args!("{:#x}", f.rva),
            len = f.entry.len(),
            image_size = format_args!("{image_size:#x}"),
            "ls_buf_hooks: RVA out of image bounds"
        );
        report.hooks_failed += 1;
        return false;
    }
    let target = base + f.rva;
    // SAFETY: bounds checked above against mapped image size.
    let found = unsafe { std::slice::from_raw_parts(target as *const u8, f.entry.len()) };
    match unsafe { crate::detour::detour(target, f.entry, f.rip_relative, hook, original) } {
        Ok(()) => {
            tracing::info!(
                name = f.name,
                rva = format_args!("{:#x}", f.rva),
                "ls_buf_hooks: detour installed"
            );
            report.hooks_installed += 1;
            true
        }
        Err(e) => {
            tracing::error!(
                name = f.name,
                rva = format_args!("{:#x}", f.rva),
                expected = %hex_bytes(f.entry),
                found = %hex_bytes(found),
                error = %e,
                "ls_buf_hooks: detour install failed"
            );
            report.hooks_failed += 1;
            false
        }
    }
}

/// Installs all S2 hooks requested by `VICTORY_LS_FINALS`, `VICTORY_LS_BUFOBJ`,
/// and `VICTORY_LS_WCDEMAND` before title execution starts.
///
/// No-op (touches zero bytes of title memory) when all three flags are OFF.
///
/// # Safety
/// `base` is the mapped title executable of length `image_size`; no title
/// thread has started running yet.
pub unsafe fn install(
    table: Option<&'static S2Hooks>,
    base: usize,
    image_size: usize,
    callbacks: S2Callbacks,
) -> InstallReport {
    let finals_on = larp_bus::ls_finals_on();
    let bufobj_on = larp_bus::ls_bufobj_on();
    let wcdemand_on = larp_bus::ls_wcdemand_on();
    let copyback_on = larp_bus::ls_copyback_on();

    if !finals_on && !bufobj_on && !wcdemand_on && !copyback_on {
        return InstallReport::default();
    }

    // Run mutual-exclusion conflict checks immediately so legacy flags are
    // disabled before `larp_hooks::install` runs later in startup.
    let _ = larp_bus::check_s2_legacy_conflicts_once();
    let _ = larp_bus::check_copyback_legacy_conflicts_once();

    let Some(t) = table else {
        tracing::error!(
            finals = finals_on,
            bufobj = bufobj_on,
            wcdemand = wcdemand_on,
            "ls_buf_hooks: no S2 hook table for this executable build; leaving title unhooked"
        );
        return InstallReport::default();
    };

    let _ = CALLBACKS.set(callbacks);
    let mut report = InstallReport::default();

    // Always inform `victory-gpu` of the title's write-combined heap allocator address.
    (callbacks.title_wc_heap)(base + t.wc_heap_allocator);

    // 1. Write-combined heap buffer ownership (`finals` / `wcheap` / `bufobj` / `rootsize` / S7 `copyback::readbacks`).
    if finals_on || bufobj_on || copyback_on {
        // Install ends first: release_parts -> tex_unlock -> ring_fill ->
        // gbuf_create_resource -> tex_lock. If any of the first 3 fails,
        // creation/lock tracking is not armed so no range can get stuck final.
        let ok_parts = unsafe {
            install_one(
                base,
                image_size,
                &t.gbuf_release_parts,
                detour_release_parts as *const () as usize,
                &ORIG_RELEASE_PARTS,
                &mut report,
            )
        };
        let ok_unlock = ok_parts
            && unsafe {
                let ok = install_one(
                    base,
                    image_size,
                    &t.tex_unlock,
                    detour_tex_unlock as *const () as usize,
                    &ORIG_TEX_UNLOCK,
                    &mut report,
                );
                if ok {
                    CLAIMED_TEX_UNLOCK.store(t.tex_unlock.rva, Ordering::Release);
                }
                ok
            };
        let ok_ring_fill = ok_unlock
            && unsafe {
                install_one(
                    base,
                    image_size,
                    &t.gbuf_ring_fill,
                    detour_ring_fill as *const () as usize,
                    &ORIG_RING_FILL,
                    &mut report,
                )
            };

        if ok_ring_fill {
            let ok_create = if crate::ls_streaming_hooks::is_rva_claimed(t.gbuf_create_resource.rva) {
                tracing::info!(
                    name = t.gbuf_create_resource.name,
                    rva = format_args!("{:#x}", t.gbuf_create_resource.rva),
                    "ls_buf_hooks: gbuf_create_resource owned by S4 pieces; chaining wcheap create callbacks (no double hook)"
                );
                true
            } else {
                unsafe {
                    let ok = install_one(
                        base,
                        image_size,
                        &t.gbuf_create_resource,
                        detour_gbuf_create as *const () as usize,
                        &ORIG_GBUF_CREATE,
                        &mut report,
                    );
                    if ok {
                        CLAIMED_GBUF_CREATE.store(t.gbuf_create_resource.rva, Ordering::Release);
                    }
                    ok
                }
            };
            let ok_lock = if crate::ls_streaming_hooks::is_rva_claimed(t.tex_lock.rva) {
                tracing::info!(
                    name = t.tex_lock.name,
                    rva = format_args!("{:#x}", t.tex_lock.rva),
                    "ls_buf_hooks: tex_lock owned by S4 pieces; chaining wcheap lock callbacks (no double hook)"
                );
                true
            } else {
                unsafe {
                    let ok = install_one(
                        base,
                        image_size,
                        &t.tex_lock,
                        detour_tex_lock as *const () as usize,
                        &ORIG_TEX_LOCK,
                        &mut report,
                    );
                    if ok {
                        CLAIMED_TEX_LOCK.store(t.tex_lock.rva, Ordering::Release);
                    }
                    ok
                }
            };

            if ok_create && ok_lock {
                WCHEAP_ACTIVE.store(true, Ordering::Release);
                if crate::ls_streaming_hooks::is_rva_claimed(t.gbuf_create_resource.rva)
                    || crate::ls_streaming_hooks::is_rva_claimed(t.tex_lock.rva)
                {
                    crate::ls_streaming_hooks::wcheap_hooked(true);
                }
                report.wcheap_active = true;
            } else {
                tracing::warn!(
                    ok_create,
                    ok_lock,
                    "ls_buf_hooks: gbuf_create_resource or tex_lock detour failed; wcheap classification disarmed"
                );
            }

            if finals_on {
                let taken_hooks = [
                    detour_taken_rings::<0> as *const () as usize,
                    detour_taken_rings::<1> as *const () as usize,
                    detour_taken_rings::<2> as *const () as usize,
                    detour_taken_rings::<3> as *const () as usize,
                ];
                for ((f, hook), orig) in t.taken_rings.iter().zip(taken_hooks).zip(&ORIG_TAKEN_RINGS) {
                    let _ = unsafe { install_one(base, image_size, f, hook, orig, &mut report) };
                }
            }

            let obj_hooks = [detour_object_rings::<0> as *const () as usize];
            for ((f, hook), orig) in t.object_rings.iter().zip(obj_hooks).zip(&ORIG_OBJECT_RINGS) {
                let _ = unsafe { install_one(base, image_size, f, hook, orig, &mut report) };
            }

            // Borrowed-memory release (`gbuf_release`, shared RVA `0x04FA_FDB0`).
            let ok_buf_rel = unsafe {
                install_one(
                    base,
                    image_size,
                    &t.gbuf_release,
                    detour_gbuf_release as *const () as usize,
                    &ORIG_GBUF_RELEASE,
                    &mut report,
                )
            };
            if ok_buf_rel {
                CLAIMED_GBUF_RELEASE.store(t.gbuf_release.rva, Ordering::Release);
                (callbacks.wcheap_borrowed_releases_seen)();
                report.borrowed_releases_seen = true;
            }

            // Diagnostics-only ring lock watcher.
            #[cfg(feature = "diagnostics")]
            {
                let watched = &t.watched_rings;
                for ((global, name), &rva) in WATCHED_RINGS.iter().zip(watched.rings) {
                    global.store(base + rva, Ordering::Relaxed);
                    name.store(rva, Ordering::Relaxed);
                }
                (callbacks.wcheap_watch_rings)(S2RingWatch {
                    tls_index: crate::title_tls_index(),
                    flags_at: watched.thread_flags,
                    flags_mask: watched.thread_mask,
                    live_counter: base + watched.live_counter,
                    snapshot_counter: base + watched.snapshot_counter,
                });
                let _ = unsafe {
                    install_one(
                        base,
                        image_size,
                        &t.gbuf_ring_lock_write,
                        detour_ring_lock as *const () as usize,
                        &ORIG_RING_LOCK,
                        &mut report,
                    )
                };
            }
        } else {
            tracing::warn!(
                ok_parts,
                ok_unlock,
                ok_ring_fill,
                "ls_buf_hooks: wcheap end-window detour chain incomplete; leaving wcheap/bufobj disarmed"
            );
        }

        // Root SRV size hooks (`gctx_set_root_srv`, `cctx_set_root_srv`).
        if finals_on {
            let ok_g = if crate::ls_streaming_hooks::is_rva_claimed(t.gctx_set_root_srv.rva) {
                tracing::info!(
                    name = t.gctx_set_root_srv.name,
                    rva = format_args!("{:#x}", t.gctx_set_root_srv.rva),
                    "ls_buf_hooks: gctx_set_root_srv owned by S4 pieces (rootsize already wired; no double hook)"
                );
                true
            } else {
                unsafe {
                    install_one(
                        base,
                        image_size,
                        &t.gctx_set_root_srv,
                        detour_gctx_root_srv as *const () as usize,
                        &ORIG_GCTX_ROOT_SRV,
                        &mut report,
                    )
                }
            };
            let ok_c = if crate::ls_streaming_hooks::is_rva_claimed(t.cctx_set_root_srv.rva) {
                tracing::info!(
                    name = t.cctx_set_root_srv.name,
                    rva = format_args!("{:#x}", t.cctx_set_root_srv.rva),
                    "ls_buf_hooks: cctx_set_root_srv owned by S4 pieces (rootsize already wired; no double hook)"
                );
                true
            } else {
                unsafe {
                    install_one(
                        base,
                        image_size,
                        &t.cctx_set_root_srv,
                        detour_cctx_root_srv as *const () as usize,
                        &ORIG_CCTX_ROOT_SRV,
                        &mut report,
                    )
                }
            };
            if ok_g && ok_c {
                (callbacks.rootsize_hooked)();
                report.rootsize_hooked = true;
            } else {
                tracing::warn!(
                    ok_g,
                    ok_c,
                    "ls_buf_hooks: root SRV size hooks incomplete; rootsize remains unhooked"
                );
            }
        }
    }

    // 2. Write-combined heap demand commit (`wcdemand`).
    if wcdemand_on {
        let alloc_f = &t.wc_heap_alloc;
        let free_f = &t.wc_heap_free;
        let alloc_ok_bytes = alloc_f.rva + alloc_f.entry.len() <= image_size
            && unsafe { std::slice::from_raw_parts((base + alloc_f.rva) as *const u8, alloc_f.entry.len()) }
                == alloc_f.entry;
        let free_ok_bytes = free_f.rva + free_f.entry.len() <= image_size
            && unsafe { std::slice::from_raw_parts((base + free_f.rva) as *const u8, free_f.entry.len()) }
                == free_f.entry;

        if alloc_ok_bytes && free_ok_bytes {
            // Alloc first: alone it only commits already-committed pages if free fails.
            let ok_a = unsafe {
                install_one(
                    base,
                    image_size,
                    alloc_f,
                    detour_wc_heap_alloc as *const () as usize,
                    &ORIG_WC_HEAP_ALLOC,
                    &mut report,
                )
            };
            let ok_f = ok_a
                && unsafe {
                    install_one(
                        base,
                        image_size,
                        free_f,
                        detour_wc_heap_free as *const () as usize,
                        &ORIG_WC_HEAP_FREE,
                        &mut report,
                    )
                };
            if ok_a && ok_f {
                (callbacks.wcdemand_arm)(base + t.wc_heap_allocator);
                report.wcdemand_armed = true;
            }
        } else {
            if !alloc_ok_bytes && alloc_f.rva + alloc_f.entry.len() <= image_size {
                let found = unsafe {
                    std::slice::from_raw_parts((base + alloc_f.rva) as *const u8, alloc_f.entry.len())
                };
                tracing::error!(
                    name = alloc_f.name,
                    rva = format_args!("{:#x}", alloc_f.rva),
                    expected = %hex_bytes(alloc_f.entry),
                    found = %hex_bytes(found),
                    "ls_buf_hooks: wcdemand alloc prologue mismatch; leaving wcdemand disarmed"
                );
                report.hooks_failed += 1;
            }
            if !free_ok_bytes && free_f.rva + free_f.entry.len() <= image_size {
                let found = unsafe {
                    std::slice::from_raw_parts((base + free_f.rva) as *const u8, free_f.entry.len())
                };
                tracing::error!(
                    name = free_f.name,
                    rva = format_args!("{:#x}", free_f.rva),
                    expected = %hex_bytes(free_f.entry),
                    found = %hex_bytes(found),
                    "ls_buf_hooks: wcdemand free prologue mismatch; leaving wcdemand disarmed"
                );
                report.hooks_failed += 1;
            }
        }

        // Expand console WC heap capacity constants to 3.75 GiB (0xF000_0000).
        for &(rva, expected_size) in &t.wc_heap_sizes {
            if rva + 8 > image_size {
                tracing::error!(
                    rva = format_args!("{rva:#x}"),
                    image_size = format_args!("{image_size:#x}"),
                    "ls_buf_hooks: wc_heap_size RVA out of bounds"
                );
                report.hooks_failed += 1;
                continue;
            }
            let expected = expected_size.to_le_bytes();
            let replacement = WC_HEAP_EXPANDED.to_le_bytes();
            let found = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, 8) };
            match unsafe { crate::detour::patch(base + rva, &expected, &replacement) } {
                Ok(()) => {
                    tracing::info!(
                        name = "wc_heap_size",
                        rva = format_args!("{rva:#x}"),
                        old_mb = expected_size >> 20,
                        new_mb = WC_HEAP_EXPANDED >> 20,
                        "ls_buf_hooks: patched write-combined heap capacity"
                    );
                    report.wc_heap_sizes_patched += 1;
                }
                Err(e) => {
                    tracing::error!(
                        name = "wc_heap_size",
                        rva = format_args!("{rva:#x}"),
                        expected = %hex_bytes(&expected),
                        found = %hex_bytes(found),
                        error = %e,
                        "ls_buf_hooks: wc_heap_size patch failed"
                    );
                    report.hooks_failed += 1;
                }
            }
        }
    }

    // §10 concise startup summary with key hook counts & sizes.
    tracing::info!(
        finals = finals_on,
        bufobj = bufobj_on,
        wcdemand = wcdemand_on,
        hooks_installed = report.hooks_installed,
        hooks_failed = report.hooks_failed,
        wcheap_active = report.wcheap_active,
        borrowed_releases_seen = report.borrowed_releases_seen,
        rootsize_hooked = report.rootsize_hooked,
        wcdemand_armed = report.wcdemand_armed,
        wc_heap_sizes_patched = report.wc_heap_sizes_patched,
        wc_heap_expanded_mb = WC_HEAP_EXPANDED >> 20,
        "ls_buf_hooks: S2 install summary"
    );

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop_title_wc_heap(_: usize) {}
    fn noop_creating(_: u16, _: u16, _: bool, _: bool) {}
    fn noop_created(_: S2Resource, _: bool) {}
    fn noop_created_borrowed(_: S2Resource) {}
    fn noop_create_ended(_: bool) {}
    fn noop_locked(_: S2Lock) {}
    fn noop_unlocking(_: S2Lock) {}
    fn noop_released(_: usize, _: u8) {}
    fn noop_buf_releasing(_: S2Resource) {}
    fn noop_flag(_: bool) {}
    fn noop_unit() {}
    #[cfg(feature = "diagnostics")]
    fn noop_watch(_: S2RingWatch) {}
    #[cfg(feature = "diagnostics")]
    fn noop_watched(_: usize, _: usize, _: Option<u8>, _: [usize; 3], _: u8, _: u64) {}
    fn noop_rootsize(_: bool, _: u64, _: u64) {}
    fn noop_arm(_: usize) {}
    fn noop_alloc(_: usize, _: usize, _: usize) {}
    fn noop_free(_: usize, _: usize) {}

    fn dummy_callbacks() -> S2Callbacks {
        S2Callbacks {
            title_wc_heap: noop_title_wc_heap,
            wcheap_creating: noop_creating,
            wcheap_created: noop_created,
            wcheap_created_borrowed: noop_created_borrowed,
            wcheap_create_ended: noop_create_ended,
            wcheap_locked: noop_locked,
            wcheap_unlocking: noop_unlocking,
            wcheap_released: noop_released,
            wcheap_buffer_releasing: noop_buf_releasing,
            wcheap_ring_filling: noop_flag,
            wcheap_taken_rings_making: noop_flag,
            wcheap_object_rings_making: noop_flag,
            wcheap_borrowed_releases_seen: noop_unit,
            #[cfg(feature = "diagnostics")]
            wcheap_watch_rings: noop_watch,
            #[cfg(feature = "diagnostics")]
            wcheap_watched_ring_locked: noop_watched,
            rootsize_hooked: noop_unit,
            rootsize_learned: noop_rootsize,
            wcdemand_arm: noop_arm,
            wcdemand_allocated: noop_alloc,
            wcdemand_freeing: noop_free,
        }
    }

    #[test]
    fn default_off_install_is_strict_noop() {
        // When all VICTORY_LS_{FINALS,BUFOBJ,WCDEMAND} are unset/OFF, install
        // touches zero memory even with base=0 / table=None.
        if !larp_bus::ls_s2_any_on() {
            let report = unsafe { install(None, 0, 0, dummy_callbacks()) };
            assert_eq!(report, InstallReport::default());
            assert!(!is_rva_claimed(0x0006_DC20));
            assert!(!is_rva_claimed(0x04FA_FDB0));
            assert!(!is_rva_claimed(0x0512_1690));
            assert!(!is_rva_claimed(0x04E8_ABE0));
        }
    }

    #[test]
    fn hex_bytes_formats_uppercase_spaced() {
        assert_eq!(hex_bytes(&[0x41, 0x57, 0x05]), "41 57 05");
        assert_eq!(hex_bytes(&[]), "");
    }
}
