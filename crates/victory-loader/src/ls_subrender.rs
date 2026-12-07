//! Real larp Group 19: more subrender recording threads than the build has (5 -> 6/7/8),
//! gated behind `VICTORY_LS_SUBRENDER=5|6|7|8` (default `0` = OFF).
//!
//! Ported 1:1 from `larp-amd-main/apps/larp/src/subrender.rs`:
//!
//! 1. Every static per-worker / per-slot / per-thread / per-rank array (52 tables) is moved
//!    to memory near the image with room behind it, and every instruction that addresses it
//!    (4,224 RIP-relative xrefs + 1 extra + 3 fields) is aimed there (`crate::relocate::move_data`).
//! 2. An added thread gets an unused index byte (`21..=25`), so its elements lie in that room.
//! 3. All 100 setters that change "all six" are detoured to `victory_replay_thunk`
//!    (`crate::replay`), enabled on the first `frame_run_render_phases` call AFTER static
//!    initialisers have populated the build's own elements.
//! 4. On that same first `frame_run_render_phases` call (`FIRST.call_once`), all 21 `Fill::Copy`
//!    tables are cloned from the build's last element (with `TABLES[1]` self-pointer fixups at
//!    `[0x8, 0x190]`), wait semaphores are created via `frame_sema_create(0)` (`0x0166_2430`)
//!    into `TABLES[13]`, and `replay_for(live.added)` activates setter fan-out.
//! 5. Arrays inside objects (particle manager, async queue, render-phase viewports),
//!    19 `call_after` sites (18 `built` + `track_made`), `TRACK` (`&'static [AtomicU64; 6]`),
//!    and `SHADOW_VIEWS` (`#[repr(C, align(16))] View([u8; 32])`) are wired identically to larp.
//! 6. Async compute (`0x019F_4F78: 1 -> 0`) is unconditionally turned off for 6/7/8 threads
//!    (hard 12-track-slot engine limit + 8-bit `context_slots` mask).
//! 7. When `VICTORY_TITLE_AFFINITY` is `fast` (the default), `+0x43C_3977` (`0x1F00 -> 0xFFFFFFFF`)
//!    is also patched so 6-8 recording threads are not crammed onto 5 logical processors.
//!
//! MUST run FIRST right after `tls::redirect`, before any other code hook.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use victory_core::larp_bus;
use victory_core::subrender::{Act, By, Fill, Site, Subrender, Table};

/// The build's recording threads, and the elements it has by slot (`BUILT + 1 = 6`).
const BUILT: usize = 5;

/// `mov dword ptr [rsp+20h], 0x1F00` inside `frame_run_render_phases` (`+0x43c38a0`).
/// Patched to `0xFFFFFFFF` when `VICTORY_TITLE_AFFINITY=fast` so 6-8 recording threads
/// are not constrained to 5 logical processors.
const AFFINITY_MASK_SITE: Site = Site {
    rva: 0x043C_3977,
    old: &[0xC7, 0x44, 0x24, 0x20, 0x00, 0x1F, 0x00, 0x00],
};
const AFFINITY_MASK_UNCONSTRAINED: [u8; 8] = [0xC7, 0x44, 0x24, 0x20, 0xFF, 0xFF, 0xFF, 0xFF];

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
pub(crate) fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

/// Copies a `Fill::Copy` element from `last` to `element` and relocates any
/// internal self-pointers listed in `fix` that point within `[last, last + stride)`.
///
/// # Safety
/// `last` and `element` are non-overlapping mapped buffers of at least `stride` bytes,
/// with `element` writable and every offset in `fix` aligned/within `stride - size_of::<usize>()`.
unsafe fn copy_and_fix_element(element: usize, last: usize, stride: usize, fix: &[usize]) {
    // SAFETY: by contract.
    unsafe {
        std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, stride);
        for &at in fix {
            let pointer = (element + at) as *mut usize;
            if let Some(inside) =
                pointer.read().checked_sub(last).filter(|&inside| inside < stride)
            {
                pointer.write(element + inside);
            }
        }
    }
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(
                    first + element(t.by, k, index) * t.stride,
                    first + (built - 1) * t.stride,
                );
            }
        }
    }
}

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
static TRACK: std::sync::RwLock<Option<std::collections::HashMap<usize, &'static [AtomicU64; 6]>>> =
    std::sync::RwLock::new(None);

/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const AtomicU64 {
    let at = ((slot - BUILT) * 2 + kind).min(5);
    if let Some(cells) = TRACK
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry))
    {
        return &cells[at];
    }
    let mut map = TRACK.write().unwrap_or_else(|e| e.into_inner());
    let cells = *map
        .get_or_insert_with(Default::default)
        .entry(entry)
        .or_insert_with(|| Box::leak(Box::new([const { AtomicU64::new(0) }; 6])));
    &cells[at]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    if let Some(cells) = TRACK
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry))
    {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`rage_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// An added thread's views of the shadow maps' depth targets, by the row,
/// the thread and the target.
static SHADOW_VIEWS: std::sync::RwLock<Option<std::collections::HashMap<(usize, usize, usize), usize>>> =
    std::sync::RwLock::new(None);

/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let key = (row, scaled >> 4, index);
    let known = SHADOW_VIEWS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&key).copied());
    let view = known.unwrap_or_else(|| {
        let mut map = SHADOW_VIEWS.write().unwrap_or_else(|e| e.into_inner());
        *map.get_or_insert_with(Default::default)
            .entry(key)
            .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
    });
    // SAFETY: `row` points to the title's row of shadow-map view-pointer arrays,
    // and `first` points to a 32-byte `rage_tex_view`.
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

unsafe extern "C" {
    fn victory_shadow_view_r12();
    fn victory_shadow_view_r15();
    fn victory_track_load_first();
    fn victory_track_store_first();
    fn victory_track_clear_second();
    fn victory_track_load_second();
    fn victory_track_store_second();
    fn victory_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `victory_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl victory_track_cell
victory_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl victory_shadow_view
victory_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl victory_shadow_view_r12
victory_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call victory_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl victory_shadow_view_r15
victory_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call victory_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl victory_track_load_first
victory_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl victory_track_store_first
victory_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl victory_track_clear_second
victory_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl victory_track_load_second
victory_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl victory_track_store_second
victory_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl victory_track_clear_first
victory_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call victory_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    copy_and_fix_element(element, last, t.stride, t.fix);
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize =
            unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe {
            (element as *mut usize).write(create(0));
        });
        crate::replay::replay_for(live.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    original(list, b, c, d)
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe {
            std::ptr::write_bytes(element as *mut u8, 0xFF, stride);
        });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([
        built.call.bytes[1],
        built.call.bytes[2],
        built.call.bytes[3],
        built.call.bytes[4],
    ]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => {
                        std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride);
                    }
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize =
            std::mem::transmute(live.base + v.allocate);
        for &index in live.added {
            // A thread's slot, and the one after it.
            for entry in [index as usize + 1, index as usize + 2] {
                let mut viewport = table.add(entry).read();
                if viewport == 0 {
                    viewport = allocate(v.size);
                    if viewport == 0 {
                        continue;
                    }
                }
                std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
                table.add(entry).write(viewport);
            }
        }
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
pub(crate) fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize =
        unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
pub(crate) fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8)
        .next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call (forwarding all 4 Win64
/// register args `this, b, c, d`), then an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([
        q.construct.bytes[1],
        q.construct.bytes[2],
        q.construct.bytes[3],
        q.construct.bytes[4],
    ]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize =
            std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
pub(crate) fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
pub(crate) fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// True when `VICTORY_TITLE_AFFINITY` is `fast` (either explicit or default when unset).
/// Matches `victory-hle/src/modules/kernel.rs::title_affinity()`.
pub(crate) fn title_affinity_is_fast(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim), Some("free") | Some("keep"))
}

/// Gives the title in the image at `base` the recording threads `VICTORY_LS_SUBRENDER`
/// asks for (`5` = stock no-op, `6|7|8` = larp Group 19), if `table` is `Some`.
///
/// MUST be called FIRST right after `tls::redirect`, before ANY other hook is placed
/// (a detour's moved instructions would keep an address this aims elsewhere) and before
/// any title code runs.
pub fn recording_threads(table: Option<&'static Subrender>, base: usize) {
    let asked = larp_bus::ls_subrender_workers() as usize;
    if asked == 0 {
        return;
    }
    if asked == BUILT {
        tracing::info!(
            "VICTORY_LS_SUBRENDER=5: stock 5 recording threads (larp Group 19 no-op)"
        );
        return;
    }
    let Some(s) = table else {
        tracing::warn!(
            "VICTORY_LS_SUBRENDER={asked}: no Group 19 table for this build; the title keeps its {BUILT}"
        );
        return;
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let most = (BUILT + s.added.len().min(crate::replay::MAX_ADDED)).min(8);
    if !(BUILT + 1..=most).contains(&asked) {
        tracing::warn!(
            "VICTORY_LS_SUBRENDER={asked} is outside {}..={most}; the title keeps its {BUILT}",
            BUILT + 1
        );
        return;
    }
    let threads = asked;
    let added = &s.added[..threads - BUILT];
    let Some(tls) = crate::tls::title_tls_index() else {
        tracing::warn!(
            "VICTORY_LS_SUBRENDER: the title's TLS index is not known; the title keeps its {BUILT}"
        );
        return;
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // 1. The arrays.
    let moved: Vec<crate::relocate::Moved> = s
        .tables
        .iter()
        .map(|t| crate::relocate::Moved {
            rva: t.rva as u32,
            len: t.len as u32,
            room: room(t, highest) as u32,
            sites: t.sites,
            extra: t.extra,
            fields: t.fields,
        })
        .collect();
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no other hook is placed.
    let homes = match unsafe { crate::relocate::move_data(base, &moved) } {
        Ok(homes) => homes,
        Err(e) => {
            tracing::warn!(
                "VICTORY_LS_SUBRENDER: the title's arrays not moved: {e}; the title keeps its {BUILT}"
            );
            return;
        }
    };
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!(
        "VICTORY_LS_SUBRENDER: {} arrays moved, {sites} instructions aimed at them",
        s.tables.len()
    );
    let live = LIVE.get_or_init(|| Live { table: s, base, homes, added });
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe {
                std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride);
            });
        }
    }

    match place(s, base, tls, threads) {
        Ok(replayed) => {
            let call_after_count = s.built.len() + 1;
            tracing::info!(
                "VICTORY_LS_SUBRENDER on: larp Group 19 subrender recording threads = {threads} ({} arrays, {replayed} setters, {call_after_count} call_after, async_compute=off)",
                s.tables.len(),
            );
            tracing::debug!(
                index_bytes = format_args!("{added:?}"),
                sites,
                "VICTORY_LS_SUBRENDER details"
            );
        }
        Err(e) => {
            tracing::warn!("VICTORY_LS_SUBRENDER: {e}; the title keeps its {BUILT}");
        }
    }
}

/// Steps 3 to 5, the count last: with any of them missing the title keeps
/// its five threads.
fn place(s: &'static Subrender, base: usize, tls: u32, threads: usize) -> Result<usize, String> {
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        crate::detour::patch(base + rva, old, new)
            .map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { crate::relocate::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| {
                end.map(|end| (base + start, base + end as usize))
                    .ok_or_else(|| format!("title+{start:#x} is no function of the image"))
            })
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { crate::replay::detour_found(start, end, hook, original) }
            .map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    // 3. The setters (ADDED_COUNT remains 0 until first `frame_run_render_phases` call!).
    crate::replay::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = LIVE.get().map_or(0, |live| live.homes[s.dirty_words]);
    crate::replay::replay_dirty(std::array::from_fn(|row| {
        dirty + s.tables[s.dirty_words].rows[row]
    }));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?
        .iter()
        .zip(s.replay)
        .map(|(&(start, end), &(_, dirty))| (start, end, dirty))
        .collect();
    let failed = unsafe { crate::replay::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!(
            "{} of {} setters not detoured, the first at {at:#x}: {e}",
            failed.len(),
            s.replay.len()
        ));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch(
            "a particle array's offset",
            rva,
            &(p.arrays[array].0 as u32).to_le_bytes(),
            &(arrays[array].0 as u32).to_le_bytes(),
        )?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe {
        crate::detour::call_site(
            base + q.construct.rva,
            &q.construct.bytes,
            async_queue as *const () as usize,
        )
    }
    .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    for (k, b) in s.built.iter().enumerate() {
        unsafe { crate::after::call_after(base + b.call.rva, &b.call.bytes, built, k) }
            .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))?;
    }
    for (site, size) in s.grown {
        patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes()))?;
    }
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    unsafe { crate::detour::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { crate::detour::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch(
            "a rank bound",
            bound.rva,
            bound.old,
            &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]),
        )?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        victory_track_load_first,
        victory_track_store_first,
        victory_track_clear_second,
        victory_track_load_second,
        victory_track_store_second,
        victory_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { crate::detour::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [victory_shadow_view_r12, victory_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { crate::detour::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { crate::after::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch(
        "the contexts' slot mask",
        s.context_slots.rva,
        s.context_slots.old,
        &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]),
    )?;
    detour("frame_run_render_phases", s.run_phases, run_phases as *const () as usize, &RUN_PHASES)?;
    // Unconditionally turn off async compute (`0x019F_4F78: 1 -> 0`) for 6/7/8 threads
    // (hard 12-track-slot engine limit + 8-bit `context_slots` mask).
    patch(
        "async compute's switch",
        s.async_compute.rva,
        s.async_compute.old,
        &with_last(&s.async_compute, &[0]),
    )?;
    // Prevent 6-8 recording threads from being crammed onto 5 logical processors under
    // `VICTORY_TITLE_AFFINITY=fast` (the default).
    let aff_env = std::env::var("VICTORY_TITLE_AFFINITY").ok();
    if title_affinity_is_fast(aff_env.as_deref()) {
        match patch(
            "subrender affinity mask",
            AFFINITY_MASK_SITE.rva,
            AFFINITY_MASK_SITE.old,
            &AFFINITY_MASK_UNCONSTRAINED,
        ) {
            Ok(()) => tracing::debug!(
                rva = format_args!("{:#x}", AFFINITY_MASK_SITE.rva),
                "VICTORY_LS_SUBRENDER: patched subrender affinity mask 0x1F00 -> 0xFFFFFFFF (VICTORY_TITLE_AFFINITY=fast)"
            ),
            Err(e) => tracing::warn!(
                error = %e,
                "VICTORY_LS_SUBRENDER: could not patch subrender affinity mask 0x1F00 -> 0xFFFFFFFF"
            ),
        }
    }
    // Count last: any failure above leaves the title at 5 threads.
    patch(
        "the count",
        s.count.rva,
        s.count.old,
        &with_last(&s.count, &(threads as u32).to_le_bytes()),
    )?;
    Ok(s.replay.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READ, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[test]
    fn fill_copy_and_self_pointer_fixup_matches_tables_1() {
        // Synthetic buffer mirroring `TABLES[1]` (`slot_state_1280b`, stride = 1280, fix = &[0x8, 0x190]).
        const STRIDE: usize = 1280;
        let mut buf = vec![0u8; STRIDE * 3];
        let base = buf.as_mut_ptr() as usize;
        let last = base;
        let added0 = base + STRIDE;
        let added1 = base + STRIDE * 2;

        // Populate `last`: payload pattern + two self-pointers (at +0x8 -> last+0x40, at +0x190 -> last+0x200)
        // plus an external pointer at +0x10 that must NOT be rewritten.
        buf[0x20] = 0xAB;
        buf[0x300] = 0xCD;
        let external_ptr: usize = 0x0000_7FF7_1234_5678;
        unsafe {
            ((last + 0x8) as *mut usize).write(last + 0x40);
            ((last + 0x10) as *mut usize).write(external_ptr);
            ((last + 0x190) as *mut usize).write(last + 0x200);
            copy_and_fix_element(added0, last, STRIDE, &[0x8, 0x190]);
            copy_and_fix_element(added1, last, STRIDE, &[0x8, 0x190]);

            assert_eq!(*((added0 + 0x20) as *const u8), 0xAB);
            assert_eq!(*((added0 + 0x300) as *const u8), 0xCD);
            assert_eq!(((added0 + 0x8) as *const usize).read(), added0 + 0x40);
            assert_eq!(((added0 + 0x10) as *const usize).read(), external_ptr);
            assert_eq!(((added0 + 0x190) as *const usize).read(), added0 + 0x200);

            assert_eq!(((added1 + 0x8) as *const usize).read(), added1 + 0x40);
            assert_eq!(((added1 + 0x190) as *const usize).read(), added1 + 0x200);
        }
    }

    #[test]
    fn track_cell_and_track_made_and_view_alignment() {
        assert_eq!(std::mem::align_of::<View>(), 16);
        assert_eq!(std::mem::size_of::<View>(), 32);

        let fake_record = 0xDEAD_BEEF_1000usize;
        let p5_0 = track_cell(fake_record, 5, 0);
        let p5_1 = track_cell(fake_record, 5, 1);
        let p7_1 = track_cell(fake_record, 7, 1);
        unsafe {
            (*p5_0).store(0x1111, Ordering::Relaxed);
            (*p5_1).store(0x2222, Ordering::Relaxed);
            (*p7_1).store(0x3333, Ordering::Relaxed);
            assert_eq!((*track_cell(fake_record, 5, 0)).load(Ordering::Relaxed), 0x1111);
            assert_eq!((*track_cell(fake_record, 5, 1)).load(Ordering::Relaxed), 0x2222);
            assert_eq!((*track_cell(fake_record, 7, 1)).load(Ordering::Relaxed), 0x3333);
            track_made(fake_record, 0);
            assert_eq!((*p5_0).load(Ordering::Relaxed), 0);
            assert_eq!((*p5_1).load(Ordering::Relaxed), 0);
            assert_eq!((*p7_1).load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn affinity_fast_predicate_matches_kernel() {
        assert!(title_affinity_is_fast(None));
        assert!(title_affinity_is_fast(Some("")));
        assert!(title_affinity_is_fast(Some("fast")));
        assert!(title_affinity_is_fast(Some(" fast ")));
        assert!(!title_affinity_is_fast(Some("free")));
        assert!(!title_affinity_is_fast(Some("keep")));
    }

    #[test]
    fn index_store_and_tag_stubs_execute_live() {
        // Build minimal Subrender stub config with flag_at = 0x1110, index_at = 0x1294, added = &[21..=25].
        let mut tls_buf = vec![0u8; 0x1400];
        let tls_ptr = tls_buf.as_mut_ptr() as usize;

        let index_old: &[u8] = &[0xC6, 0x80, 0x10, 0x11, 0x00, 0x00, 0x01];
        let tag_old: &[u8] = &[0x44, 0x0F, 0xB6, 0x90, 0x94, 0x12, 0x00, 0x00];

        let mut idx_stub = index_old.to_vec();
        idx_stub.extend([0x40, 0x80, 0xFE, 5, 0x72, 0x04]);
        idx_stub.extend([0x40, 0x80, 0xC6, 16]);
        idx_stub.extend([0x40, 0x88, 0xB0]);
        idx_stub.extend((0x1294u32).to_le_bytes());
        idx_stub.push(0xC3);

        let mut tg_stub = tag_old.to_vec();
        tg_stub.extend([0x41, 0x80, 0xFA, 21, 0x72, 0x04]);
        tg_stub.extend([0x41, 0x83, 0xEA, 16]);
        tg_stub.push(0xC3);

        let page = crate::tls::near(index_store_and_tag_stubs_execute_live as *const () as usize, 0).unwrap() as usize;
        // Wrapper 1 at page+0: `mov rax, rcx; mov sil, dl; call idx_stub; ret`
        // Wrapper 2 at page+0x80: `mov rax, rcx; call tg_stub; mov eax, r10d; ret`
        let idx_stub_addr = page + 0x100;
        let tg_stub_addr = page + 0x180;
        unsafe {
            std::ptr::copy_nonoverlapping(idx_stub.as_ptr(), idx_stub_addr as *mut u8, idx_stub.len());
            std::ptr::copy_nonoverlapping(tg_stub.as_ptr(), tg_stub_addr as *mut u8, tg_stub.len());

            // Wrap idx_stub: push rsi; mov rax, rcx; mov rsi, rdx; call idx_stub; pop rsi; ret
            let mut w1 = vec![0x56, 0x48, 0x89, 0xC8, 0x48, 0x89, 0xD6, 0xE8];
            let rel1 = (idx_stub_addr as i64 - (page as i64 + w1.len() as i64 + 4)) as i32;
            w1.extend_from_slice(&rel1.to_le_bytes());
            w1.extend_from_slice(&[0x5E, 0xC3]);
            std::ptr::copy_nonoverlapping(w1.as_ptr(), page as *mut u8, w1.len());

            // Wrap tg_stub: mov rax, rcx; call tg_stub; mov eax, r10d; ret
            let w2_addr = page + 0x80;
            let mut w2 = vec![0x48, 0x89, 0xC8, 0xE8];
            let rel2 = (tg_stub_addr as i64 - (w2_addr as i64 + w2.len() as i64 + 4)) as i32;
            w2.extend_from_slice(&rel2.to_le_bytes());
            w2.extend_from_slice(&[0x44, 0x89, 0xD0, 0xC3]);
            std::ptr::copy_nonoverlapping(w2.as_ptr(), w2_addr as *mut u8, w2.len());

            let mut old = 0u32;
            assert_ne!(VirtualProtect(page as *const _, 4096, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), page as *const _, 4096);

            let run_store: extern "system" fn(usize, u64) = std::mem::transmute(page);
            let run_tag: extern "system" fn(usize) -> u32 = std::mem::transmute(w2_addr);

            for (worker_id, expected_idx) in [(0u64, 0u8), (4, 4), (5, 21), (6, 22), (7, 23)] {
                tls_buf[0x1110] = 0;
                tls_buf[0x1294] = 0xAA;
                run_store(tls_ptr, worker_id);
                assert_eq!(tls_buf[0x1110], 1);
                assert_eq!(tls_buf[0x1294], expected_idx);
                assert_eq!(run_tag(tls_ptr), worker_id as u32);
            }
        }
    }
}
