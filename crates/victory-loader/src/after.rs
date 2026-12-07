//! Something of ours done right after one call in the title's code returns,
//! whatever the function called takes and returns.
//!
//! The call (`E8 rel32`) is aimed at a stub that names the site and jumps
//! to a thunk. The thunk keeps the return address aside, puts its own
//! second half in its place and jumps to the function the title called,
//! which so runs with the argument registers (rcx, rdx, r8, r9, r10, xmm0
//! to xmm3) and the stack exactly as the title set them. When it returns,
//! the thunk calls what was asked for, with the first argument (rcx) the
//! function was called with, and returns to the title with the function's
//! rax and xmm0. While the function runs, a walk of the thread's stack is
//! wrong above it: the address it returns to is no function's.
//!
//! Ported from `larp-loader/src/after.rs` (Group 19 + shared S2/S3/S4/S5/S7/S13 primitive).

use std::cell::RefCell;
use std::sync::Mutex;

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

use crate::detour::{DetourError, call_site};

/// A site: the function its call named, and what runs after it (with the
/// call's rcx and the site's cookie).
#[derive(Clone, Copy)]
struct Site {
    callee: usize,
    after: fn(usize, usize),
    cookie: usize,
}

static SITES: Mutex<Vec<Site>> = Mutex::new(Vec::new());

thread_local! {
    /// The calls under way on this thread: site, return address, rcx.
    static UNDER_WAY: RefCell<Vec<(usize, usize, usize)>> = const { RefCell::new(Vec::new()) };
}

extern "C" fn enter(site: usize, back: usize, first: usize) -> usize {
    UNDER_WAY.with_borrow_mut(|calls| calls.push((site, back, first)));
    SITES.lock().unwrap_or_else(|e| e.into_inner())[site].callee
}

extern "C" fn leave() -> usize {
    let (site, back, first) =
        UNDER_WAY.with_borrow_mut(|calls| calls.pop()).expect("a call that was entered");
    let site = SITES.lock().unwrap_or_else(|e| e.into_inner())[site];
    (site.after)(first, site.cookie);
    back
}

unsafe extern "C" {
    fn victory_after_thunk();
}

std::arch::global_asm!(
    "
    .globl victory_after_thunk
    .def victory_after_thunk; .scl 2; .type 32; .endef
victory_after_thunk:
    push rcx
    push rdx
    push r8
    push r9
    sub rsp, 0x68
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    mov [rsp + 0x60], r10
    mov r8, rcx
    mov rdx, [rsp + 0x88]
    mov rcx, r11
    call {enter}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    mov r10, [rsp + 0x60]
    add rsp, 0x68
    pop r9
    pop r8
    pop rdx
    pop rcx
    lea r11, [rip + 2f]
    mov [rsp], r11
    jmp rax
2:
    sub rsp, 0x40
    mov [rsp + 0x20], rax
    movups [rsp + 0x28], xmm0
    call {leave}
    mov r11, rax
    mov rax, [rsp + 0x20]
    movups xmm0, [rsp + 0x28]
    add rsp, 0x40
    jmp r11
    ",
    enter = sym enter,
    leave = sym leave,
);

/// Makes the call at `target` (the bytes `old`, `E8 rel32`) run `after`
/// when the function it names has returned, with the rcx that function
/// was called with and `cookie`.
///
/// # Safety
/// `target` is a call instruction of mapped title code with the bytes
/// `old`; the function it names returns to its caller (no jump out past
/// it, no exception through it); no title code runs yet.
pub unsafe fn call_after(
    target: usize,
    old: &[u8; 5],
    after: fn(usize, usize),
    cookie: usize,
) -> Result<(), DetourError> {
    const STUB: usize = 24;
    let callee =
        (target + 5).wrapping_add_signed(i32::from_le_bytes([old[1], old[2], old[3], old[4]]) as isize);
    let site = {
        let mut sites = SITES.lock().unwrap_or_else(|e| e.into_inner());
        sites.push(Site { callee, after, cookie });
        sites.len() - 1
    };
    // `mov r11, site; mov rax, thunk; jmp rax`, in a page of its own.
    let mut code = [0xCCu8; STUB];
    code[..2].copy_from_slice(&[0x49, 0xBB]);
    code[2..10].copy_from_slice(&(site as u64).to_le_bytes());
    code[10..12].copy_from_slice(&[0x48, 0xB8]);
    code[12..20].copy_from_slice(&(victory_after_thunk as *const () as u64).to_le_bytes());
    code[20..22].copy_from_slice(&[0xFF, 0xE0]);
    // SAFETY: a fresh allocation of ours, written and then made executable;
    // the call is replaced as `call_site` requires, by contract.
    unsafe {
        let stub = VirtualAlloc(std::ptr::null(), STUB, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) as usize;
        if stub == 0 {
            return Err(DetourError::NoRoom(target));
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), stub as *mut u8, STUB);
        let mut was = 0u32;
        VirtualProtect(stub as *const _, STUB, PAGE_EXECUTE_READ, &mut was);
        FlushInstructionCache(GetCurrentProcess(), stub as *const _, STUB);
        call_site(target, old, stub)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static LOG: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

    fn record_after(first: usize, cookie: usize) {
        LOG.lock().unwrap().push((first, cookie));
    }

    extern "system" fn callee_int(a: usize, b: usize, c: usize, d: usize) -> usize {
        a.wrapping_mul(1000) + b * 100 + c * 10 + d
    }

    extern "system" fn callee_f64(a: f64, b: f64, c: f64, d: f64) -> f64 {
        a * 8.0 + b * 4.0 + c * 2.0 + d
    }

    fn make_caller(callee: usize) -> (usize, [u8; 5]) {
        let page = crate::tls::near(callee, 0).unwrap() as usize;
        let rel = (callee as i64 - (page as i64 + 9)) as i32;
        let mut code = vec![0x48, 0x83, 0xEC, 0x28, 0xE8];
        code.extend_from_slice(&rel.to_le_bytes());
        code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);
        let call_bytes: [u8; 5] = code[4..9].try_into().unwrap();
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page as *mut u8, code.len());
            let mut old = 0u32;
            assert_ne!(VirtualProtect(page as *const _, 4096, PAGE_EXECUTE_READ, &mut old), 0);
            FlushInstructionCache(GetCurrentProcess(), page as *const _, code.len());
        }
        (page, call_bytes)
    }

    #[test]
    fn call_after_live_preserves_args_returns_and_nested() {
        LOG.lock().unwrap().clear();

        // 1. Integer args (rcx, rdx, r8, r9) + rax return + after(rcx, cookie).
        let (int_caller, int_call_bytes) = make_caller(callee_int as *const () as usize);
        unsafe { call_after(int_caller + 4, &int_call_bytes, record_after, 0xC001) }.unwrap();
        let f_int: extern "system" fn(usize, usize, usize, usize) -> usize =
            unsafe { std::mem::transmute(int_caller) };
        assert_eq!(f_int(1, 2, 3, 4), 1234);

        // 2. Float args (xmm0..xmm3) + xmm0 return.
        let (flt_caller, flt_call_bytes) = make_caller(callee_f64 as *const () as usize);
        unsafe { call_after(flt_caller + 4, &flt_call_bytes, record_after, 0xC002) }.unwrap();
        let f_flt: extern "system" fn(f64, f64, f64, f64) -> f64 =
            unsafe { std::mem::transmute(flt_caller) };
        assert!((f_flt(1.5, 2.0, 3.0, 0.25) - 26.25).abs() < 1e-12);

        // 3. Nested call_after (inner called inside outer's callee).
        static INNER_FN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        INNER_FN.store(int_caller, std::sync::atomic::Ordering::Release);
        extern "system" fn outer_callee(tag: usize) -> usize {
            let inner: extern "system" fn(usize, usize, usize, usize) -> usize =
                unsafe { std::mem::transmute(INNER_FN.load(std::sync::atomic::Ordering::Acquire)) };
            inner(tag + 1, 0, 0, 5) + 1
        }
        let (outer_caller, outer_call_bytes) = make_caller(outer_callee as *const () as usize);
        unsafe { call_after(outer_caller + 4, &outer_call_bytes, record_after, 0xC003) }.unwrap();
        let f_outer: extern "system" fn(usize) -> usize =
            unsafe { std::mem::transmute(outer_caller) };
        assert_eq!(f_outer(4), 5006);

        let log = LOG.lock().unwrap().clone();
        assert_eq!(log.len(), 4);
        assert_eq!(log[0], (1, 0xC001));
        assert_eq!(log[1].1, 0xC002);
        // Inner returns before outer, so inner's after runs first!
        assert_eq!(log[2], (5, 0xC001));
        assert_eq!(log[3], (4, 0xC003));
    }
}
