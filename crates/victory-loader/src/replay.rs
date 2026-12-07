//! A title function run again for threads the title was not built for.
//!
//! The title keeps a copy of its render state per recording thread ("slot")
//! and its state setters have two ways through them: on a recording thread
//! (a flag byte in the thread's TLS block is 1) a setter changes that
//! thread's slot, found by an index byte beside the flag; on any other
//! thread it changes every slot, with code written out for the slots the
//! build has. Slots added behind the title's back are reached by the first
//! way and not by the second.
//!
//! So each such function is detoured to a thunk. On a recording thread the
//! thunk is a jump to the function. Elsewhere it first calls the function
//! once for every added slot with the thread's TLS bytes saying "recording
//! thread, that slot", so the function does for the added slot what it is
//! about to do for the title's own, by its own code; then, with the bytes
//! as they were, it calls it as the title did, last, so that what the
//! function leaves in the calling thread's own state is what the title
//! leaves there. Functions the function calls meanwhile see the same bytes
//! and follow. A detoured function entered while another one's call is
//! under way on the thread (flag 0) is not run again by itself: the outer
//! one's added runs went through it, once per slot.
//!
//! Some setters store to the calling thread's slot only and mark every
//! slot dirty. Those are not run again: the thunk sets their dirty bits in
//! the added slots' words after the call.
//!
//! The thunk passes on rcx, rdx, r8, r9, r10, xmm0 to xmm3 and eight
//! stack arguments, afresh for each run, and returns the last run's rax and
//! xmm0. Includes full Win64 `.seh_*` unwinder directives.
//!
//! Ported from `larp-loader/src/replay.rs` using `crate::relocate::decode_insn`
//! (zero-dependency x86-64 decoder instead of `iced-x86`).

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::detour::{DetourError, detour};
use crate::relocate::{Flow, MemDisp, decode_insn};

/// The most slots that can be added.
pub const MAX_ADDED: usize = 16;

/// Where the thread's TLS array holds the title's block (the index by 8),
/// and the offsets in the block of the flag and the index bytes.
static TLS_SLOT: AtomicUsize = AtomicUsize::new(0);
static FLAG_AT: AtomicUsize = AtomicUsize::new(0);
static INDEX_AT: AtomicUsize = AtomicUsize::new(0);
/// The index byte of each added slot's thread, and how many there are.
static ADDED: [AtomicU8; MAX_ADDED] = [const { AtomicU8::new(0) }; MAX_ADDED];
static ADDED_COUNT: AtomicUsize = AtomicUsize::new(0);
/// Calls that were run again (diagnostics).
static REPLAYED: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    /// Detoured functions under way on this thread with the flag 0, and the
    /// index byte the thread had before its first added run.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static INDEX_WAS: Cell<u8> = const { Cell::new(0) };
    /// The thread's two bytes are an added slot's now.
    static FAKED: Cell<bool> = const { Cell::new(false) };
}

/// Where the three rows of the slots' dirty words are (a word per slot).
static DIRTY_ROWS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// A detoured function: what runs it as it was. The thunk reads this at +0.
#[repr(C)]
struct Entry {
    original: AtomicUsize,
    /// Not 0: the function is not run again; these bits are set in the
    /// added slots' dirty words after it instead (off a recording thread it
    /// stores to the first slot only and marks every slot).
    dirty: u32,
}

/// The calling thread's block of the title's static TLS.
fn block() -> usize {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe {
        std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags))
    };
    // SAFETY: the array has a slot for every TLS index of the process.
    unsafe { ((array + TLS_SLOT.load(Ordering::Relaxed)) as *const usize).read() }
}

/// Called by the thunk with the flag 0, before the function's first run:
/// how many more runs follow it.
extern "C" fn begin(entry: *const Entry) -> u32 {
    // SAFETY: an entry of `replay_install`, never freed.
    if unsafe { (*entry).dirty } != 0 {
        // Not a call under way in the sense of the others: what it calls
        // is run again as if called by itself.
        return 0;
    }
    let depth = DEPTH.get();
    DEPTH.set(depth + 1);
    if depth > 0 {
        return 0;
    }
    ADDED_COUNT.load(Ordering::Relaxed) as u32
}

/// Before each added run (`left` of them still to make, this one counted):
/// the thread's bytes say it records for that slot.
extern "C" fn pass(_entry: *const Entry, left: u32) {
    let count = ADDED_COUNT.load(Ordering::Relaxed);
    let Some(slot) = count.checked_sub(left as usize) else { return };
    let block = block();
    // SAFETY: the title's TLS block of this thread, which a thread running
    // title code has, at the offsets of the title's two bytes.
    unsafe {
        let index = (block + INDEX_AT.load(Ordering::Relaxed)) as *mut u8;
        if slot == 0 {
            INDEX_WAS.set(index.read());
            FAKED.set(true);
            REPLAYED.fetch_add(1, Ordering::Relaxed);
        }
        index.write(ADDED[slot].load(Ordering::Relaxed));
        ((block + FLAG_AT.load(Ordering::Relaxed)) as *mut u8).write(1);
    }
}

/// After the added runs, before the function runs as the title called it
/// (last, so what it leaves in the calling thread's own state is what the
/// title left there): the thread's two bytes as they were.
extern "C" fn restore(_entry: *const Entry) {
    if !FAKED.replace(false) {
        return;
    }
    let block = block();
    // SAFETY: as in `pass`.
    unsafe {
        ((block + INDEX_AT.load(Ordering::Relaxed)) as *mut u8).write(INDEX_WAS.get());
        ((block + FLAG_AT.load(Ordering::Relaxed)) as *mut u8).write(0);
    }
}

extern "C" fn end(entry: *const Entry) {
    // SAFETY: an entry of `replay_install`, never freed.
    let dirty = unsafe { (*entry).dirty };
    if dirty == 0 {
        DEPTH.set(DEPTH.get() - 1);
        return;
    }
    for added in &ADDED[..ADDED_COUNT.load(Ordering::Acquire)] {
        let slot = added.load(Ordering::Relaxed) as usize + 1;
        for row in &DIRTY_ROWS {
            // SAFETY: a dirty word of an added slot, in memory the caller
            // of `replay_dirty` keeps for good; its thread clears bits in
            // it meanwhile.
            unsafe {
                (*((row.load(Ordering::Relaxed) + slot * 4)
                    as *const std::sync::atomic::AtomicU32))
                    .fetch_or(dirty, Ordering::Relaxed)
            };
        }
    }
}

/// One run of the function at [rbx] with the arguments the thunk saved.
macro_rules! run {
    () => {
        "
        lea rsi, [rbp + 0x30]
        lea rdi, [rsp + 0x20]
        mov ecx, 8
        rep movsq
        mov rcx, [rsp + 0x80]
        mov rdx, [rsp + 0x88]
        mov r8, [rsp + 0x90]
        mov r9, [rsp + 0x98]
        mov r10, [rsp + 0xA0]
        movaps xmm0, [rsp + 0xB0]
        movaps xmm1, [rsp + 0xC0]
        movaps xmm2, [rsp + 0xD0]
        movaps xmm3, [rsp + 0xE0]
        call qword ptr [rbx]
        "
    };
}

// In: r11 = the function's `Entry`; everything else as the function's
// caller left it. rax and r11 carry nothing between functions in the
// title's calling convention.
std::arch::global_asm!(
    concat!(
        "
        .globl victory_replay_thunk
        .def victory_replay_thunk; .scl 2; .type 32; .endef
        .seh_proc victory_replay_thunk
    victory_replay_thunk:
        mov rax, gs:[0x58]
        add rax, [rip + {tls_slot}]
        mov rax, [rax]
        add rax, [rip + {flag_at}]
        cmp byte ptr [rax], 0
        je 2f
        jmp qword ptr [r11]
    2:
        push rbp
        .seh_pushreg rbp
        mov rbp, rsp
        .seh_setframe rbp, 0
        push rbx
        .seh_pushreg rbx
        push rsi
        .seh_pushreg rsi
        push rdi
        .seh_pushreg rdi
        push r12
        .seh_pushreg r12
        sub rsp, 0x100
        .seh_stackalloc 0x100
        .seh_endprologue
        mov [rsp + 0x80], rcx
        mov [rsp + 0x88], rdx
        mov [rsp + 0x90], r8
        mov [rsp + 0x98], r9
        mov [rsp + 0xA0], r10
        movaps [rsp + 0xB0], xmm0
        movaps [rsp + 0xC0], xmm1
        movaps [rsp + 0xD0], xmm2
        movaps [rsp + 0xE0], xmm3
        mov rbx, r11
        mov rcx, rbx
        call {begin}
        mov r12d, eax
    3:
        test r12d, r12d
        jz 4f
        mov rcx, rbx
        mov edx, r12d
        call {pass}
        ",
        run!(),
        "
        dec r12d
        jmp 3b
    4:
        mov rcx, rbx
        call {restore}
        ",
        run!(),
        "
        mov [rsp + 0xA8], rax
        movaps [rsp + 0xF0], xmm0
        mov rcx, rbx
        call {end}
        mov rax, [rsp + 0xA8]
        movaps xmm0, [rsp + 0xF0]
        add rsp, 0x100
        pop r12
        pop rdi
        pop rsi
        pop rbx
        pop rbp
        ret
        .seh_endproc
        "
    ),
    tls_slot = sym TLS_SLOT,
    flag_at = sym FLAG_AT,
    begin = sym begin,
    pass = sym pass,
    restore = sym restore,
    end = sym end,
);

unsafe extern "C" {
    fn victory_replay_thunk();
}

/// The first whole instructions of the function at `target`, five bytes or
/// more, with the offsets of the 32-bit fields that are relative to the
/// instruction's end (RIP-relative operands, direct calls): what a detour
/// displaces. `None` if they hold a branch, or if code of the function up
/// to `end` branches into them.
///
/// # Safety
/// `[target, end)` is mapped code that starts at an instruction.
pub(crate) unsafe fn displaced(target: usize, end: usize) -> Option<(Vec<u8>, Vec<usize>)> {
    if end <= target {
        return None;
    }
    // SAFETY: by contract.
    let code = unsafe { std::slice::from_raw_parts(target as *const u8, end - target) };
    displaced_slice(target, code)
}

/// Pure slice version of [`displaced`] (used by both runtime and unit tests).
pub(crate) fn displaced_slice(target: usize, code: &[u8]) -> Option<(Vec<u8>, Vec<usize>)> {
    let mut len = 0usize;
    let mut relative = Vec::new();
    while len < 5 {
        let ins = decode_insn(&code[len..])?;
        match ins.flow {
            Flow::Next => {
                if let Some(MemDisp::RipRel(disp_off)) = ins.mem_disp {
                    relative.push(len + disp_off);
                }
            }
            // `call rel32`: its field is aimed like a RIP-relative one (also covers
            // TLS-redirected `mov r64, gs:[0x58]` -> `call thunks[r]; nop4`, e.g. setter[37]).
            Flow::CallDirect(disp_off) if ins.len == 5 && code[len] == 0xE8 => {
                relative.push(len + disp_off);
            }
            _ => return None,
        }
        len += ins.len;
    }
    let mut pos = len;
    while pos < code.len() {
        let Some(ins) = decode_insn(&code[pos..]) else {
            break;
        };
        if matches!(ins.flow, Flow::ConditionalBranch(_) | Flow::UnconditionalBranch(_)) {
            if let Some(to) = ins.branch_target(target + pos, &code[pos..pos + ins.len]) {
                if to > target && to < target + len {
                    return None;
                }
            }
        }
        pos += ins.len;
    }
    Some((code[..len].to_vec(), relative))
}

/// [`detour`] with the displaced instructions found by decoding the function
/// `[target, end)`: refused if its first five bytes hold a branch or are
/// branched into.
///
/// # Safety
/// As [`detour`]; `[target, end)` is a whole function of mapped code.
pub unsafe fn detour_found(
    target: usize,
    end: usize,
    hook: usize,
    original: &AtomicUsize,
) -> Result<(), DetourError> {
    // SAFETY: by contract.
    unsafe {
        match displaced(target, end) {
            Some((bytes, relative)) => detour(target, &bytes, &relative, hook, original),
            None => Err(DetourError::OtherCode(target)),
        }
    }
}

/// Says which TLS bytes the thunk and its helpers read: the title's TLS
/// index, and the offsets of the flag and the index bytes in its block.
pub fn replay_bytes(tls_index: u32, flag_at: usize, index_at: usize) {
    TLS_SLOT.store(tls_index as usize * 8, Ordering::Relaxed);
    FLAG_AT.store(flag_at, Ordering::Relaxed);
    INDEX_AT.store(index_at, Ordering::Relaxed);
}

/// The index bytes of the added slots' threads: from now on a detoured
/// function called off the recording threads runs once more for each.
pub fn replay_for(index_bytes: &[u8]) {
    let count = index_bytes.len().min(MAX_ADDED);
    for (slot, &byte) in ADDED.iter().zip(&index_bytes[..count]) {
        slot.store(byte, Ordering::Relaxed);
    }
    ADDED_COUNT.store(count, Ordering::Release);
}

/// Says where the three rows of the slots' dirty words are.
pub fn replay_dirty(rows: [usize; 3]) {
    for (to, row) in DIRTY_ROWS.iter().zip(rows) {
        to.store(row, Ordering::Relaxed);
    }
}

/// Calls run again since the process started.
pub fn replayed() -> usize {
    REPLAYED.load(Ordering::Relaxed)
}

/// Detours each function of `functions` (its start, its end, and the dirty
/// bits it sets in the added slots instead of running again, or 0) to the
/// replay thunk. Returns the ones that could not be detoured, with why.
/// [`replay_bytes`] is called first.
///
/// # Safety
/// Each range is a whole function of mapped title code; no title code runs
/// yet.
pub unsafe fn replay_install(functions: &[(usize, usize, u32)]) -> Vec<(usize, DetourError)> {
    // One stub per function: `mov r11, entry; mov rax, thunk; jmp rax`.
    const STUB: usize = 24;
    let entries: &'static [Entry] = Vec::leak(
        functions
            .iter()
            .map(|&(.., dirty)| Entry { original: AtomicUsize::new(0), dirty })
            .collect(),
    );
    let bytes = (functions.len() * STUB).max(1);
    // SAFETY: a fresh allocation of ours.
    let stubs =
        unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) }
            as usize;
    let mut failed = Vec::new();
    if stubs == 0 {
        return functions
            .iter()
            .map(|&(target, ..)| (target, DetourError::NoRoom(target)))
            .collect();
    }
    for (i, entry) in entries.iter().enumerate() {
        let mut code = [0xCCu8; STUB];
        code[..2].copy_from_slice(&[0x49, 0xBB]);
        code[2..10].copy_from_slice(&(entry as *const Entry as u64).to_le_bytes());
        code[10..12].copy_from_slice(&[0x48, 0xB8]);
        code[12..20].copy_from_slice(&(victory_replay_thunk as *const () as u64).to_le_bytes());
        code[20..22].copy_from_slice(&[0xFF, 0xE0]);
        // SAFETY: inside the allocation above, still writable.
        unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), (stubs + i * STUB) as *mut u8, STUB) };
    }
    let mut old = 0u32;
    // SAFETY: the allocation above.
    unsafe {
        VirtualProtect(stubs as *const _, bytes, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), stubs as *const _, bytes);
    }
    for (i, &(target, end, _)) in functions.iter().enumerate() {
        // SAFETY: a whole function of mapped code, by contract; the detour
        // displaces whole instructions with no branch among them and none
        // into them, found by decoding.
        let placed = unsafe {
            match displaced(target, end) {
                Some((bytes, relative)) => {
                    detour(target, &bytes, &relative, stubs + i * STUB, &entries[i].original)
                }
                None => Err(DetourError::OtherCode(target)),
            }
        };
        if let Err(e) = placed {
            failed.push((target, e));
        }
    }
    failed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn displaced_accepts_tls_call_and_rip_rel_and_rejects_internal_branch() {
        // 1. Clean prologue with TLS-redirected `call rel32; nop4` (setter[37] pattern) + `ret`.
        let tls_setter = [
            0xE8, 0x34, 0x12, 0x00, 0x00, // call rel32 (5B -> displaced)
            0x0F, 0x1F, 0x40, 0x00,       // nop4
            0xC3,                         // ret
        ];
        let (bytes, rels) = displaced_slice(0x1_4000_1000, &tls_setter).unwrap();
        assert_eq!(bytes.len(), 5);
        assert_eq!(rels, vec![1]);

        // 2. Clean prologue with RIP-relative instruction + `ret`.
        let rip_setter = [
            0x48, 0x8D, 0x05, 0x10, 0x00, 0x00, 0x00, // lea rax, [rip+0x10] (7B)
            0xC3,
        ];
        let (bytes, rels) = displaced_slice(0x1_4000_2000, &rip_setter).unwrap();
        assert_eq!(bytes.len(), 7);
        assert_eq!(rels, vec![3]);

        // 3. Branch inside the function body jumping into offset +2 (inside 6-byte displaced prologue): MUST reject!
        let branch_into_prologue = [
            0x53,                   // +0: push rbx (1B)
            0x55,                   // +1: push rbp (1B)
            0x48, 0x83, 0xEC, 0x20, // +2: sub rsp, 0x20 (4B) -> displaced len = 6
            0x75, 0xFA,             // +6: jne -6 -> jumps to +2 (inside (target, target+6)!)
            0xC3,
        ];
        assert!(displaced_slice(0x1_4000_3000, &branch_into_prologue).is_none());

        // 4. Branch jumping to target+0 (function start) is allowed (matches larp: `to > target && to < target + len`).
        let loop_to_entry = [
            0x53,                   // +0
            0x55,                   // +1
            0x48, 0x83, 0xEC, 0x20, // +2..+6
            0x75, 0xF8,             // +6: jne -8 -> jumps to +0
            0xC3,
        ];
        assert!(displaced_slice(0x1_4000_4000, &loop_to_entry).is_some());

        // 5. Branch inside displaced prologue itself: MUST reject!
        let branch_in_prologue = [
            0x74, 0x04,             // +0: je +4
            0x48, 0x83, 0xEC, 0x20, // +2
            0xC3,
        ];
        assert!(displaced_slice(0x1_4000_5000, &branch_in_prologue).is_none());
    }

    #[test]
    fn replay_thunk_live_replays_added_slots_and_sets_dirty_bits() {
        // Reserve a small buffer in our own executable's static TLS slot 0 so `victory_replay_thunk`
        // can legally read/write `gs:[0x58][0] + flag_at / index_at` without touching any other TLS data.
        thread_local! {
            static FAKE_TLS: std::cell::Cell<[u8; 16]> = const { std::cell::Cell::new([0u8; 16]) };
        }
        let tls_array: usize;
        unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) tls_array, options(nostack, readonly, preserves_flags)) };
        let slot0_base = unsafe { (tls_array as *const usize).read() };
        let buf_addr = FAKE_TLS.with(|c| c.as_ptr() as usize);
        assert!(buf_addr >= slot0_base, "thread_local buffer must reside in static TLS slot 0");
        let flag_off = buf_addr - slot0_base;
        let index_off = flag_off + 1;

        static OBSERVED: Mutex<Vec<(u8, u8, usize, usize)>> = Mutex::new(Vec::new());
        static DIRTY_ROW0: [AtomicU32; 32] = [const { AtomicU32::new(0) }; 32];
        static DIRTY_ROW1: [AtomicU32; 32] = [const { AtomicU32::new(0) }; 32];
        static DIRTY_ROW2: [AtomicU32; 32] = [const { AtomicU32::new(0) }; 32];

        extern "system" fn body_replay(a: usize, b: usize) -> usize {
            let (flag, idx) = FAKE_TLS.with(|c| {
                let p = c.as_ptr() as *const u8;
                unsafe { (*p, *p.add(1)) }
            });
            OBSERVED.lock().unwrap().push((flag, idx, a, b));
            a + b + usize::from(idx)
        }

        extern "system" fn body_dirty(a: usize) -> usize {
            a * 3
        }

        // Build two tiny patchable functions in a near page that forward to `body_replay` / `body_dirty`.
        let make_tramp = |callee: usize| -> (usize, usize) {
            let page = crate::tls::near(callee, 0).unwrap() as usize;
            let rel = (callee as i64 - (page as i64 + 9)) as i32;
            // sub rsp, 0x28; call callee; add rsp, 0x28; ret  (14 bytes, clean prologue >= 5 bytes)
            let mut code = vec![0x48, 0x83, 0xEC, 0x28, 0xE8];
            code.extend_from_slice(&rel.to_le_bytes());
            code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
            unsafe {
                std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
                let mut old = 0u32;
                assert_ne!(VirtualProtect(page as *const _, 4096, PAGE_EXECUTE_READ, &mut old), 0);
                FlushInstructionCache(GetCurrentProcess(), page as *const _, code.len());
            }
            (page, page + code.len())
        };

        let (fn_replay, fn_replay_end) = make_tramp(body_replay as *const () as usize);
        let (fn_dirty, fn_dirty_end) = make_tramp(body_dirty as *const () as usize);

        replay_bytes(0, flag_off, index_off);
        replay_dirty([
            DIRTY_ROW0.as_ptr() as usize,
            DIRTY_ROW1.as_ptr() as usize,
            DIRTY_ROW2.as_ptr() as usize,
        ]);
        let failed = unsafe {
            replay_install(&[
                (fn_replay, fn_replay_end, 0),
                (fn_dirty, fn_dirty_end, 0x618),
            ])
        };
        assert!(failed.is_empty(), "replay_install failed: {failed:?}");

        // Activate 3 added recording threads (index bytes 21, 22, 23).
        replay_for(&[21, 22, 23]);

        // Call off a recording thread (flag = 0, index = 2): should replay for (1,21), (1,22), (1,23),
        // then run once with original (0,2), returning the original run's result.
        FAKE_TLS.with(|c| c.set([0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        OBSERVED.lock().unwrap().clear();
        let f: extern "system" fn(usize, usize) -> usize = unsafe { std::mem::transmute(fn_replay) };
        let res = f(10, 20);
        assert_eq!(res, 32);
        let seen = OBSERVED.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                (1, 21, 10, 20),
                (1, 22, 10, 20),
                (1, 23, 10, 20),
                (0, 2, 10, 20),
            ]
        );
        // TLS bytes restored after replay.
        let after = FAKE_TLS.with(|c| c.get());
        assert_eq!((after[0], after[1]), (0, 2));

        // On a recording thread (flag = 1, index = 22): thunk jumps directly to original (1 call only).
        FAKE_TLS.with(|c| c.set([1, 22, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        OBSERVED.lock().unwrap().clear();
        assert_eq!(f(10, 20), 52);
        assert_eq!(OBSERVED.lock().unwrap().as_slice(), &[(1, 22, 10, 20)]);

        // Dirty-setter off a recording thread (flag = 0): runs once and ORs 0x618 into slots 22, 23, 24 across all 3 rows.
        FAKE_TLS.with(|c| c.set([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        let fd: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(fn_dirty) };
        assert_eq!(fd(7), 21);
        for slot in [22usize, 23, 24] {
            assert_eq!(DIRTY_ROW0[slot].load(Ordering::Relaxed), 0x618);
            assert_eq!(DIRTY_ROW1[slot].load(Ordering::Relaxed), 0x618);
            assert_eq!(DIRTY_ROW2[slot].load(Ordering::Relaxed), 0x618);
        }
        assert_eq!(DIRTY_ROW0[5].load(Ordering::Relaxed), 0);
        // Reset global replay state so other tests are unaffected.
        replay_for(&[]);
    }
}
