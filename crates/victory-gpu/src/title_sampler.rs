//! Non-intrusive multi-thread stack sampler for title-thread CPU spikes
//! (`> 50 ms` spent outside [`crate::host`] `Presenter::show()`).
//!
//! Controlled by `VICTORY_SPIKE_SAMPLER` (default ON unless `0`/`off`/`false`).
//!
//! ## Safety invariants
//! - The present thread registers its own thread ID and a duplicated real handle
//!   (`THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION`)
//!   on `show()` entry once `frame > 100` (and refreshes if the thread ID changes).
//! - Title submission threads calling `Host::submit` or `host::qpc_ticks` register
//!   via lock-free [`note_submit_thread`] (steady-state `AtomicU32` TID check,
//!   filtering out our own `victory-*` worker threads so `VICTORY_ASYNC_SUBMIT=1`
//!   still tracks RAGE 9's actual `D3D12 Submission Thread`).
//! - While inside `show()`, `IN_SHOW` is `true` so the background sampler skips
//!   suspending our own presenter path.
//! - On `show()` exit, `FRAME_GEN` advances, `FRAME_EXIT_US` is stamped, and
//!   `IN_SHOW` becomes `false` (all with Release/Acquire ordering).
//! - The background thread (`victory-spike-sampler`) pre-allocates its stack
//!   copy buffer once at startup. Between `SuspendThread` and `ResumeThread`,
//!   zero heap allocations and zero user-mode locks are taken; an RAII guard
//!   (`ResumeOnDrop`) calls `ResumeThread` unconditionally even if
//!   `GetThreadContext` fails, and at most one thread is suspended at a time.
//! - On the rare spike path (`>= 50 ms`, max 2 samples/frame), peer title threads
//!   are also scanned (registered submit threads + bounded `CreateToolhelp32Snapshot`
//!   sweep capped at `MAX_PEER_SCAN` suspends), with every snapshot and
//!   `OpenThread` handle closed unconditionally via RAII `OwnedHandle`.
//! - Stack unwinding (`RtlLookupFunctionEntry` + `RtlVirtualUnwind`) runs
//!   strictly offline AFTER `ResumeThread` over the copied `[Rsp .. Rsp + len]`
//!   snapshot (`AlignedContext` with 16-byte alignment), matching
//!   `victory-loader/src/crash.rs::unwind_copy`. Never uses
//!   `GetCurrentThreadStackLimits` (which would return the sampler's own stack).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, ReadProcessMemory, RtlLookupFunctionEntry,
    RtlVirtualUnwind, UNW_FLAG_NHANDLER,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThread, GetCurrentThreadId,
    GetThreadDescription, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};

/// Maximum stack frames captured per sample (deep enough to see past
/// `WaitOnAddress` / `sysIpcLightSema::WaitSlow` wrappers).
const MAX_FRAMES: usize = 12;
/// First sample threshold: 50 ms outside `show()`.
const FIRST_SAMPLE_US: u64 = 50_000;
/// Optional second sample threshold if still stuck: 200 ms outside `show()`.
const SECOND_SAMPLE_US: u64 = 200_000;
/// Maximum samples recorded per frame interval.
const MAX_SAMPLES_PER_FRAME: usize = 2;
/// Background sampler poll interval (ms).
const POLL_MS: u64 = 12;
/// Stack bytes copied from `Rsp` upward while suspended (64 KiB).
const COPY_BYTES: usize = 64 << 10;
/// Trailing zero slack so unwind reads slightly past `len` never fault.
const COPY_SLACK: usize = 64 << 10;
/// Frame index threshold before activating the sampler (matches `[SPIKE]`).
const MIN_FRAME: u64 = 100;
/// Maximum distinct title submission threads tracked via [`note_submit_thread`].
const MAX_SUBMIT_THREADS: usize = 2;
/// Maximum own-worker TIDs cached lock-free as ignored in [`note_submit_thread`].
const MAX_IGNORED_SUBMIT_TIDS: usize = 16;
/// Maximum active peer title threads attached per spike sample.
const MAX_PEERS: usize = 2;
/// Maximum peer threads suspended per spike sample so the sweep finishes in `< 2 ms`.
const MAX_PEER_SCAN: usize = 32;
/// Maximum formatted frames kept per peer thread in `[SPIKE]` lines.
const MAX_PEER_FRAMES: usize = 6;
/// Hard byte cap for the inner `| peers=[...]` payload so `[SPIKE]` stays bounded.
const MAX_PEERS_SUFFIX_LEN: usize = 768;
/// Known idle semaphore / wait-loop RVA suffixes observed in RAGE 9 (`143a28c2`)
/// and Win11 `KERNELBASE.dll` (`WaitForSingleObjectEx` / `sysIpcLightSema::WaitSlow` /
/// worker idle loop). Matched case-insensitively on exact `+<hex>` suffix.
const IDLE_WAIT_RVAS: &[&str] = &["+0x56a0d", "+0x4e7f358", "+0x6259"];

/// A `CONTEXT` aligned to 16 bytes as required by `GetThreadContext` and
/// `RtlVirtualUnwind` (aligned XMM moves). `windows-sys` declares `CONTEXT`
/// with 8-byte alignment, which can fault with `#GP(0)` on an 8-mod-16 stack slot.
#[repr(C, align(16))]
pub(crate) struct AlignedContext(pub(crate) CONTEXT);

/// Owned Win32 kernel handle (thread or ToolHelp snapshot) closed on drop.
struct OwnedHandle(HANDLE);

impl OwnedHandle {
    #[inline]
    fn from_raw(handle: HANDLE) -> Option<Self> {
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(Self(handle))
        }
    }
}

// SAFETY: Win32 kernel handles are process-global handles safe to send/share.
unsafe impl Send for OwnedHandle {}
// SAFETY: Win32 kernel handles are process-global handles safe to send/share.
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: owned kernel handle created by `DuplicateHandle`,
            // `OpenThread`, or `CreateToolhelp32Snapshot`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Unconditionally resumes a suspended thread handle when dropped.
struct ResumeOnDrop(HANDLE);

impl Drop for ResumeOnDrop {
    fn drop(&mut self) {
        // SAFETY: constructed immediately after `SuspendThread(self.0)` succeeded.
        unsafe {
            let _ = ResumeThread(self.0);
        }
    }
}

/// A captured peer title-thread stack sample alongside a primary spike sample.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeerSample {
    pub(crate) tid: u32,
    /// Optional short role tag (e.g. `Some("sub")` for a registered submission
    /// thread distinct from the present thread; `None` for ToolHelp peers).
    pub(crate) role: Option<&'static str>,
    pub(crate) frames: Vec<String>,
}

/// A single captured title-thread stack sample during a frame interval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FrameSample {
    pub(crate) elapsed_ms: u64,
    pub(crate) frames: Vec<String>,
    pub(crate) peers: Vec<PeerSample>,
}

/// Bounded deduplicating tracker for registered title submission threads.
struct SubmitSlot<T> {
    entries: Vec<(u32, T)>,
}

impl<T> SubmitSlot<T> {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn contains(&self, tid: u32) -> bool {
        self.entries.iter().any(|(t, _)| *t == tid)
    }

    /// Inserts `(tid, value)` if `tid` is non-zero and not already tracked;
    /// evicts the oldest entry when at capacity (`MAX_SUBMIT_THREADS`).
    fn insert(&mut self, tid: u32, value: T) -> bool {
        if tid == 0 || self.contains(tid) {
            return false;
        }
        if self.entries.len() >= MAX_SUBMIT_THREADS {
            self.entries.remove(0);
        }
        self.entries.push((tid, value));
        true
    }

    fn tids(&self) -> [u32; MAX_SUBMIT_THREADS] {
        let mut out = [0u32; MAX_SUBMIT_THREADS];
        for (dst, (tid, _)) in out.iter_mut().zip(self.entries.iter()) {
            *dst = *tid;
        }
        out
    }
}

/// Per-frame sample buffer guarded by a monotonic generation counter so late
/// samples from an earlier frame can never leak into the next frame.
#[derive(Default)]
struct SampleSlot {
    generation: u64,
    samples: Vec<FrameSample>,
}

impl SampleSlot {
    fn push(&mut self, generation: u64, sample: FrameSample) -> usize {
        if self.generation != generation {
            self.generation = generation;
            self.samples.clear();
        }
        if self.samples.len() < MAX_SAMPLES_PER_FRAME {
            self.samples.push(sample);
        }
        self.samples.len()
    }

    fn clear_for(&mut self, generation: u64) {
        self.generation = generation;
        self.samples.clear();
    }

    fn drain_for(&mut self, generation: u64) -> Vec<FrameSample> {
        if self.generation != generation {
            self.samples.clear();
            return Vec::new();
        }
        std::mem::take(&mut self.samples)
    }
}

static EPOCH: OnceLock<Instant> = OnceLock::new();
static ENABLED: OnceLock<bool> = OnceLock::new();
static STARTED: Once = Once::new();

static IN_SHOW: AtomicBool = AtomicBool::new(true);
static FRAME_EXIT_US: AtomicU64 = AtomicU64::new(0);
static FRAME_GEN: AtomicU64 = AtomicU64::new(0);
static SAMPLES_TAKEN: AtomicU8 = AtomicU8::new(0);
static REGISTERED_TID: AtomicU32 = AtomicU32::new(0);
static SUBMIT_TIDS: [AtomicU32; MAX_SUBMIT_THREADS] =
    [const { AtomicU32::new(0) }; MAX_SUBMIT_THREADS];
static IGNORED_SUBMIT_TIDS: [AtomicU32; MAX_IGNORED_SUBMIT_TIDS] =
    [const { AtomicU32::new(0) }; MAX_IGNORED_SUBMIT_TIDS];

static TARGET: Mutex<Option<(u32, Arc<OwnedHandle>)>> = Mutex::new(None);
static SUBMIT_TARGETS: Mutex<SubmitSlot<Arc<OwnedHandle>>> = Mutex::new(SubmitSlot::new());
static SAMPLES: Mutex<SampleSlot> = Mutex::new(SampleSlot {
    generation: 0,
    samples: Vec::new(),
});

/// Parses `VICTORY_SPIKE_SAMPLER` (default ON unless `0`, `off`, `false`, or `no`).
pub(crate) fn parse_env(value: Option<&str>) -> bool {
    match value.map(str::trim) {
        None | Some("") => true,
        Some(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"),
    }
}

#[inline]
fn enabled() -> bool {
    *ENABLED.get_or_init(|| {
        let raw = std::env::var("VICTORY_SPIKE_SAMPLER").ok();
        parse_env(raw.as_deref())
    })
}

/// Monotonic microsecond clock (`>= 1` so `0` means "unset").
#[inline]
fn now_us() -> u64 {
    (EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64).saturating_add(1)
}

/// Whether another sample should be taken for this frame given `taken` samples
/// already captured and `elapsed_us` elapsed since the last `show()` exit.
#[inline]
pub(crate) fn should_sample(taken: u8, elapsed_us: u64) -> bool {
    match taken {
        0 => elapsed_us >= FIRST_SAMPLE_US,
        1 => elapsed_us >= SECOND_SAMPLE_US,
        _ => false,
    }
}

/// Returns `true` if a formatted stack frame belongs to the loaded title image
/// (`victory-image-*.dll+0x...`).
#[inline]
pub(crate) fn is_title_image_frame(frame: &str) -> bool {
    let lower = frame.to_ascii_lowercase();
    lower.starts_with("victory-image-") && lower.contains(".dll+")
}

/// Returns `true` if at least one frame in `frames` lies inside `victory-image-*.dll`.
#[inline]
pub(crate) fn has_title_image_frame(frames: &[String]) -> bool {
    frames.iter().any(|f| is_title_image_frame(f))
}

/// Returns `true` if `frames` sits in a known idle semaphore /
/// `WaitForSingleObject` / `sysIpcLightSema::WaitSlow` wait site.
pub(crate) fn is_idle_sema_wait(frames: &[String]) -> bool {
    frames.iter().any(|frame| {
        let lower = frame.to_ascii_lowercase();
        IDLE_WAIT_RVAS.iter().any(|suffix| lower.ends_with(suffix))
            || lower.contains("waitforsingleobject")
            || lower.contains("sysipclightsema")
    })
}

/// Returns `true` if a peer thread's stack is an active (non-idle) RAGE 9
/// title thread (`victory-image-*.dll` present and not idle in a known sema wait).
#[inline]
pub(crate) fn is_active_title_peer(frames: &[String]) -> bool {
    has_title_image_frame(frames) && !is_idle_sema_wait(frames)
}

/// Whether peer title threads should be captured alongside the primary thread
/// (true when the primary thread sits in an idle semaphore wait OR whenever
/// `elapsed_us >= FIRST_SAMPLE_US` = 50 ms).
#[inline]
pub(crate) fn should_capture_peers(elapsed_us: u64, primary_frames: &[String]) -> bool {
    elapsed_us >= FIRST_SAMPLE_US || is_idle_sema_wait(primary_frames)
}

/// Returns `true` if a Win32 thread description belongs to one of VIctory's
/// own Rust worker threads (excluded from title submit registration and
/// ToolHelp peer suspension).
pub(crate) fn is_own_worker_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("victory-")
        || lower.starts_with("victory ")
        || lower.starts_with("uploads ahead")
        || lower == "card accounting"
        || lower == "pop watch"
}

/// Compacts a peer's unwound frames to at most `max_frames` entries while
/// preserving the first `victory-image-*.dll` caller frame even when buried
/// below Win32/HLE wrapper frames.
pub(crate) fn compact_peer_frames(frames: &[String], max_frames: usize) -> Vec<String> {
    if frames.len() <= max_frames || max_frames < 4 {
        return frames.iter().take(max_frames).cloned().collect();
    }
    let first_title = frames.iter().position(|f| is_title_image_frame(f));
    match first_title {
        Some(idx) if idx >= max_frames => {
            let tail_count = (frames.len() - idx).min(2);
            let head_count = max_frames.saturating_sub(1 + tail_count);
            let mut out = Vec::with_capacity(max_frames);
            out.extend(frames.iter().take(head_count).cloned());
            out.push("..".into());
            out.extend(frames[idx..idx + tail_count].iter().cloned());
            out
        }
        _ => frames.iter().take(max_frames).cloned().collect(),
    }
}

#[inline]
fn is_tid_in(slots: &[AtomicU32], tid: u32) -> bool {
    slots.iter().any(|slot| slot.load(Ordering::Relaxed) == tid)
}

/// Whether `addr` is a canonical user-mode virtual address on Windows x64.
#[inline]
fn is_canonical_user_va(addr: u64) -> bool {
    (0x10000..0x0000_8000_0000_0000).contains(&addr)
}

/// Records the calling thread as a title GPU submission thread (zero lock on
/// steady state via `AtomicU32` TID check). Skips VIctory's own Rust worker
/// threads (`victory-submit`, `victory-list-*`, etc.) so `VICTORY_ASYNC_SUBMIT=1`
/// still tracks RAGE 9's actual `D3D12 Submission Thread`.
pub(crate) fn note_submit_thread() {
    if !enabled() {
        return;
    }
    // SAFETY: plain Win32 TEB query for the calling thread ID.
    let cur_tid = unsafe { GetCurrentThreadId() };
    if cur_tid == 0
        || is_tid_in(&SUBMIT_TIDS, cur_tid)
        || is_tid_in(&IGNORED_SUBMIT_TIDS, cur_tid)
    {
        return;
    }
    register_submit_thread(cur_tid);
}

fn register_submit_thread(cur_tid: u32) {
    // SAFETY: `GetCurrentThread()` pseudo-handle is valid for `GetThreadDescription`.
    if thread_description(unsafe { GetCurrentThread() })
        .as_deref()
        .is_some_and(is_own_worker_name)
    {
        for slot in &IGNORED_SUBMIT_TIDS {
            let cur = slot.load(Ordering::Relaxed);
            if cur == cur_tid {
                return;
            }
            if cur == 0
                && slot
                    .compare_exchange(0, cur_tid, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                return;
            }
        }
        return;
    }

    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates the calling thread's pseudo-handle into a real handle
    // in the current process with suspend/context/query rights only.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
            0,
            0,
        )
    };
    if ok == 0 {
        return;
    }
    let Some(owned) = OwnedHandle::from_raw(handle) else {
        return;
    };
    let mut targets = SUBMIT_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
    if targets.insert(cur_tid, Arc::new(owned)) {
        let tids = targets.tids();
        for (slot, tid) in SUBMIT_TIDS.iter().zip(tids) {
            slot.store(tid, Ordering::Release);
        }
    }
}

/// Called on `Presenter::show()` entry. Marks `IN_SHOW = true` immediately so
/// the sampler skips our presenter path, and registers the present thread once
/// `frame > 100` (updating if the thread ID changes).
pub(crate) fn on_show_enter(frame: u64) {
    IN_SHOW.store(true, Ordering::Release);
    if frame <= MIN_FRAME || !enabled() {
        return;
    }
    // SAFETY: plain Win32 query for the calling thread ID.
    let cur_tid = unsafe { GetCurrentThreadId() };
    if REGISTERED_TID.load(Ordering::Relaxed) != cur_tid {
        register_current_thread(cur_tid);
    }
}

/// Drains samples captured during the title-CPU interval preceding the current
/// `show()` call. Called inside `Meter::frame()` before `on_show_exit()`.
pub(crate) fn take_frame_samples() -> Vec<FrameSample> {
    if !enabled() || SAMPLES_TAKEN.load(Ordering::Acquire) == 0 {
        return Vec::new();
    }
    let generation = FRAME_GEN.load(Ordering::Acquire);
    let mut slot = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    let out = slot.drain_for(generation);
    SAMPLES_TAKEN.store(0, Ordering::Release);
    out
}

/// Called on `Presenter::show()` exit (after `[SPIKE]` has already drained the
/// previous interval's samples). Arms the sampler for the next frame interval.
pub(crate) fn on_show_exit(frame: u64) {
    if frame <= MIN_FRAME || !enabled() {
        return;
    }
    let next_gen = FRAME_GEN.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    if SAMPLES_TAKEN.swap(0, Ordering::AcqRel) != 0 {
        let mut slot = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
        slot.clear_for(next_gen);
    }
    FRAME_EXIT_US.store(now_us(), Ordering::Release);
    IN_SHOW.store(false, Ordering::Release);
}

fn format_peer(peer: &PeerSample) -> String {
    match peer.role {
        Some(role) => format!("{role}:t{}: {}", peer.tid, peer.frames.join(", ")),
        None => format!("t{}: {}", peer.tid, peer.frames.join(", ")),
    }
}

fn truncate_ellipsis(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes.saturating_sub(3);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 3);
    out.push_str(&s[..end]);
    out.push_str("...");
    out
}

/// Formats captured samples as the suffix appended to `[SPIKE]` lines.
/// Returns an empty string when no sample was captured. Appends ` | peers=[...]`
/// only when peer stacks were captured, bounded to `MAX_PEERS_SUFFIX_LEN` bytes.
pub(crate) fn format_spike_suffix(samples: &[FrameSample]) -> String {
    match samples {
        [] => String::new(),
        [only] => {
            let mut out = format!(" | stack=[{}]", only.frames.join(", "));
            if !only.peers.is_empty() {
                let body: Vec<String> = only.peers.iter().map(format_peer).collect();
                let peers_text = truncate_ellipsis(&body.join("; "), MAX_PEERS_SUFFIX_LEN);
                out.push_str(" | peers=[");
                out.push_str(&peers_text);
                out.push(']');
            }
            out
        }
        many => {
            let parts: Vec<String> = many
                .iter()
                .map(|s| format!("@{}ms: {}", s.elapsed_ms, s.frames.join(", ")))
                .collect();
            let mut out = format!(" | stack=[{}]", parts.join("; "));
            let peer_parts: Vec<String> = many
                .iter()
                .filter(|s| !s.peers.is_empty())
                .map(|s| {
                    let body: Vec<String> = s.peers.iter().map(format_peer).collect();
                    format!("@{}ms: {}", s.elapsed_ms, body.join("; "))
                })
                .collect();
            if !peer_parts.is_empty() {
                let peers_text = truncate_ellipsis(&peer_parts.join("; "), MAX_PEERS_SUFFIX_LEN);
                out.push_str(" | peers=[");
                out.push_str(&peers_text);
                out.push(']');
            }
            out
        }
    }
}

fn register_current_thread(cur_tid: u32) {
    let mut handle: HANDLE = std::ptr::null_mut();
    // SAFETY: duplicates the calling thread's pseudo-handle into a real handle
    // in the current process with suspend/context/query rights only.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut handle,
            THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
            0,
            0,
        )
    };
    if ok == 0 {
        return;
    }
    let Some(owned) = OwnedHandle::from_raw(handle) else {
        return;
    };
    {
        let mut target = TARGET.lock().unwrap_or_else(|e| e.into_inner());
        *target = Some((cur_tid, Arc::new(owned)));
    }
    REGISTERED_TID.store(cur_tid, Ordering::Release);
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("victory-spike-sampler".into())
            .spawn(sampler_loop);
    });
}

/// Queries a thread's Win32 description (`GetThreadDescription`), freeing the
/// returned buffer via `LocalFree`. Must never be called while any thread is
/// suspended.
fn thread_description(handle: HANDLE) -> Option<String> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut text = std::ptr::null_mut();
    // SAFETY: `handle` grants `THREAD_QUERY_INFORMATION` or is the current thread
    // pseudo-handle; non-null `text` is freed via `LocalFree`.
    let hr = unsafe { GetThreadDescription(handle, &mut text) };
    if hr < 0 || text.is_null() {
        return None;
    }
    // SAFETY: `GetThreadDescription` returns a NUL-terminated UTF-16 buffer.
    let name = unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        let _ = LocalFree(text.cast());
        s
    };
    (!name.is_empty()).then_some(name)
}

/// Enumerates all thread IDs belonging to `own_pid` via a ToolHelp snapshot.
/// The snapshot handle is closed via RAII [`OwnedHandle`] before returning,
/// so it is never held open while any thread is suspended.
fn enumerate_process_tids(own_pid: u32) -> Vec<u32> {
    // SAFETY: creates a process-wide thread snapshot; closed via `OwnedHandle`.
    let Some(snapshot) =
        OwnedHandle::from_raw(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })
    else {
        return Vec::new();
    };
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut tids = Vec::new();
    // SAFETY: `snapshot` is valid and `entry.dwSize` is initialized.
    let mut more = unsafe { Thread32First(snapshot.0, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == own_pid && entry.th32ThreadID != 0 {
            tids.push(entry.th32ThreadID);
        }
        // SAFETY: `snapshot` is valid and `entry.dwSize` remains initialized.
        more = unsafe { Thread32Next(snapshot.0, &mut entry) } != 0;
    }
    tids
}

/// Captures up to `MAX_PEERS` active RAGE 9 title peer threads alongside the
/// primary sampled thread:
/// 1. Registered title submission thread(s) from [`SUBMIT_TARGETS`] (prioritized
///    so `ASYNC_SUBMIT=1` always sees RAGE 9's `D3D12 Submission Thread`).
/// 2. Bounded ToolHelp peer sweep (`MAX_PEER_SCAN` suspends max), keeping only
///    distinct non-idle threads containing a `victory-image-*.dll` frame.
fn capture_peer_samples(
    primary_tid: u32,
    generation: u64,
    stack_buf: &mut [u8],
) -> Vec<PeerSample> {
    // SAFETY: plain Win32 TEB/PEB queries.
    let self_tid = unsafe { GetCurrentThreadId() };
    let own_pid = unsafe { GetCurrentProcessId() };

    let mut peers: Vec<PeerSample> = Vec::with_capacity(MAX_PEERS);
    let mut checked_tids: Vec<u32> = Vec::with_capacity(MAX_SUBMIT_THREADS + 2);
    checked_tids.push(self_tid);
    checked_tids.push(primary_tid);

    let mut idle_submit_fallback: Option<PeerSample> = None;

    // Phase 1: registered title submission thread(s) (drop mutex before capturing).
    let submit_targets = {
        let guard = SUBMIT_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.clone()
    };
    for (tid, handle) in submit_targets {
        if checked_tids.contains(&tid) {
            continue;
        }
        checked_tids.push(tid);
        if IN_SHOW.load(Ordering::Acquire) || FRAME_GEN.load(Ordering::Acquire) != generation {
            return peers;
        }
        let Some(addrs) = capture_remote_frames(handle.0, tid, stack_buf) else {
            continue;
        };
        let formatted: Vec<String> = addrs.into_iter().map(format_address).collect();
        if formatted.is_empty() {
            continue;
        }
        let compact = compact_peer_frames(&formatted, MAX_PEER_FRAMES);
        let sample = PeerSample {
            tid,
            role: Some("sub"),
            frames: compact,
        };
        if is_idle_sema_wait(&formatted) {
            if idle_submit_fallback.is_none() {
                idle_submit_fallback = Some(sample);
            }
        } else if !peers.iter().any(|p| p.frames == sample.frames) {
            peers.push(sample);
            if peers.len() >= MAX_PEERS {
                return peers;
            }
        }
    }

    // Phase 2: ToolHelp peer sweep for active `victory-image-*.dll` threads.
    let process_tids = enumerate_process_tids(own_pid);
    let mut scanned = 0usize;
    for tid in process_tids {
        if peers.len() >= MAX_PEERS || scanned >= MAX_PEER_SCAN {
            break;
        }
        if checked_tids.contains(&tid) {
            continue;
        }
        if IN_SHOW.load(Ordering::Acquire) || FRAME_GEN.load(Ordering::Acquire) != generation {
            break;
        }
        // SAFETY: opens a peer thread in our own process; closed via `OwnedHandle`.
        let Some(thread) = OwnedHandle::from_raw(unsafe {
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                tid,
            )
        }) else {
            continue;
        };

        // Skip VIctory's own Rust worker threads before suspending (not counted against scan cap).
        if thread_description(thread.0)
            .as_deref()
            .is_some_and(is_own_worker_name)
        {
            continue;
        }

        scanned += 1;
        let Some(addrs) = capture_remote_frames(thread.0, tid, stack_buf) else {
            continue;
        };
        // Thread is already resumed; close the `OpenThread` handle before symbol formatting.
        drop(thread);

        let formatted: Vec<String> = addrs.into_iter().map(format_address).collect();
        if !is_active_title_peer(&formatted) {
            continue;
        }
        let compact = compact_peer_frames(&formatted, MAX_PEER_FRAMES);
        if !peers.iter().any(|p| p.frames == compact) {
            peers.push(PeerSample {
                tid,
                role: None,
                frames: compact,
            });
        }
    }

    if peers.is_empty()
        && let Some(fallback) = idle_submit_fallback
    {
        peers.push(fallback);
    }
    peers
}

fn sampler_loop() {
    let mut stack_buf = vec![0u8; COPY_BYTES + COPY_SLACK];
    loop {
        std::thread::sleep(Duration::from_millis(POLL_MS));
        if IN_SHOW.load(Ordering::Acquire) {
            continue;
        }
        let generation = FRAME_GEN.load(Ordering::Acquire);
        let exit_us = FRAME_EXIT_US.load(Ordering::Acquire);
        if exit_us == 0 {
            continue;
        }
        let elapsed_us = now_us().saturating_sub(exit_us);
        let taken = SAMPLES_TAKEN.load(Ordering::Acquire);
        if !should_sample(taken, elapsed_us) {
            continue;
        }
        let target = TARGET.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some((title_tid, handle)) = target else {
            continue;
        };
        // Re-check after reading target handle so we don't suspend if `show()` just started.
        if IN_SHOW.load(Ordering::Acquire) || FRAME_GEN.load(Ordering::Acquire) != generation {
            continue;
        }
        let Some(addrs) = capture_remote_frames(handle.0, title_tid, &mut stack_buf) else {
            continue;
        };
        let formatted: Vec<String> = addrs.into_iter().map(format_address).collect();
        if formatted.is_empty() {
            continue;
        }
        let peers = if should_capture_peers(elapsed_us, &formatted) {
            capture_peer_samples(title_tid, generation, &mut stack_buf)
        } else {
            Vec::new()
        };
        let mut slot = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
        if FRAME_GEN.load(Ordering::Acquire) == generation {
            let count = slot.push(
                generation,
                FrameSample {
                    elapsed_ms: elapsed_us / 1000,
                    frames: formatted,
                    peers,
                },
            );
            SAMPLES_TAKEN.store(count as u8, Ordering::Release);
        }
    }
}

/// Suspends `handle` briefly (no allocations, no user-mode locks), captures its
/// `CONTEXT` and up to `COPY_BYTES` of committed stack from `Rsp`, resumes
/// unconditionally, then unwinds offline into up to `MAX_FRAMES` addresses.
fn capture_remote_frames(handle: HANDLE, title_tid: u32, stack_buf: &mut [u8]) -> Option<Vec<u64>> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    if stack_buf.len() < COPY_BYTES + COPY_SLACK {
        return None;
    }
    // SAFETY: plain Win32 query; never suspend the sampler thread itself.
    if unsafe { GetCurrentThreadId() } == title_tid {
        return None;
    }

    // SAFETY: zeroed `CONTEXT` is a valid initial representation before setting `ContextFlags`.
    let mut aligned_ctx = AlignedContext(unsafe { std::mem::zeroed() });
    aligned_ctx.0.ContextFlags = CONTEXT_FULL_AMD64;

    // SAFETY: `handle` is a valid thread handle for a different thread in this process.
    if unsafe { SuspendThread(handle) } == u32::MAX {
        return None;
    }
    // RAII guard ensures `ResumeThread` runs unconditionally before any unwind,
    // lock, allocation, or symbol lookup.
    let resume = ResumeOnDrop(handle);

    // SAFETY: `handle` is suspended and `aligned_ctx` is 16-byte aligned.
    let got_ctx = unsafe { GetThreadContext(handle, &mut aligned_ctx.0) } != 0;
    let mut copied = 0usize;
    if got_ctx && is_canonical_user_va(aligned_ctx.0.Rsp) {
        let rsp = aligned_ctx.0.Rsp as usize;
        // SAFETY: zeroed `MEMORY_BASIC_INFORMATION` is valid.
        let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: kernel syscall querying virtual memory bookkeeping (no user locks).
        let queried = unsafe {
            VirtualQuery(
                rsp as *const c_void,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried != 0
            && mbi.State == MEM_COMMIT
            && (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) == 0
        {
            let region_base = mbi.BaseAddress as usize;
            if let Some(region_end) = region_base.checked_add(mbi.RegionSize)
                && rsp >= region_base
                && rsp < region_end
            {
                let want = region_end.saturating_sub(rsp).min(COPY_BYTES);
                if want > 0 {
                    let mut read = 0usize;
                    // SAFETY: kernel syscall reading committed memory into pre-allocated
                    // `stack_buf[..want]` (zero allocations, zero user locks).
                    let _ = unsafe {
                        ReadProcessMemory(
                            GetCurrentProcess(),
                            rsp as *const c_void,
                            stack_buf.as_mut_ptr().cast(),
                            want,
                            &mut read,
                        )
                    };
                    copied = read.min(want);
                }
            }
        }
    }

    // Resume the title thread unconditionally before ANY unwinding or formatting.
    drop(resume);

    if !got_ctx {
        return None;
    }
    stack_buf[copied..].fill(0);
    let mut frames = Vec::with_capacity(MAX_FRAMES);
    unwind_copy(aligned_ctx.0, stack_buf, copied, &mut frames);
    (!frames.is_empty()).then_some(frames)
}

/// Offline stack unwind over a copied stack buffer `[Rsp .. Rsp + len]` with
/// trailing zero slack, matching `victory-loader/src/crash.rs::unwind_copy`.
fn unwind_copy(context: CONTEXT, copy: &[u8], len: usize, frames: &mut Vec<u64>) {
    let mut aligned = AlignedContext(context);
    let context = &mut aligned.0;
    if !is_canonical_user_va(context.Rip) {
        return;
    }
    frames.push(context.Rip);
    if len == 0 || copy.len() < len {
        return;
    }
    let real_lo = context.Rsp as usize;
    let buf_lo = copy.as_ptr() as usize;
    let (Some(real_hi), Some(buf_hi)) = (real_lo.checked_add(len), buf_lo.checked_add(len)) else {
        return;
    };
    let moved = |x: u64| -> u64 {
        let addr = x as usize;
        if addr >= buf_lo && addr < buf_hi {
            x
        } else if addr >= real_lo && addr < real_hi {
            (addr - real_lo + buf_lo) as u64
        } else {
            x
        }
    };
    let move_all = |c: &mut CONTEXT| {
        for r in [
            &mut c.Rbx,
            &mut c.Rbp,
            &mut c.Rsi,
            &mut c.Rdi,
            &mut c.R12,
            &mut c.R13,
            &mut c.R14,
            &mut c.R15,
        ] {
            *r = moved(*r);
        }
    };
    context.Rsp = buf_lo as u64;
    move_all(context);
    while frames.len() < MAX_FRAMES {
        let prev_rip = context.Rip;
        let prev_rsp = context.Rsp;
        let rsp = prev_rsp as usize;
        if rsp < buf_lo || rsp.checked_add(8).is_none_or(|end| end > buf_hi) {
            break;
        }
        let mut image = 0u64;
        // SAFETY: looks up the static/dynamic unwind table entry for `Rip`.
        let entry = unsafe { RtlLookupFunctionEntry(context.Rip, &mut image, std::ptr::null_mut()) };
        if entry.is_null() {
            // SAFETY: `[rsp .. rsp + 8]` lies within `copy[..len]`.
            context.Rip = unsafe { (rsp as *const u64).read_unaligned() };
            context.Rsp = context.Rsp.wrapping_add(8);
        } else {
            // SAFETY: `entry` is non-null from `RtlLookupFunctionEntry` for `image`.
            let unwind_rva = unsafe { (*entry).Anonymous.UnwindInfoAddress as usize };
            if unwind_rva & 1 != 0 {
                break;
            }
            let Some(info_addr) = (image as usize).checked_add(unwind_rva) else {
                break;
            };
            if !is_canonical_user_va(info_addr as u64) {
                break;
            }
            // SAFETY: byte +3 of `UNWIND_INFO` in `image` holds `FrameRegister` in bits 0..4.
            let frame_register = unsafe { (info_addr as *const u8).add(3).read() & 0x0F };
            if frame_register != 0 {
                let register = match frame_register {
                    1 => &mut context.Rcx,
                    2 => &mut context.Rdx,
                    3 => &mut context.Rbx,
                    4 => &mut context.Rsp,
                    5 => &mut context.Rbp,
                    6 => &mut context.Rsi,
                    7 => &mut context.Rdi,
                    8 => &mut context.R8,
                    9 => &mut context.R9,
                    10 => &mut context.R10,
                    11 => &mut context.R11,
                    12 => &mut context.R12,
                    13 => &mut context.R13,
                    14 => &mut context.R14,
                    15 => &mut context.R15,
                    _ => break,
                };
                *register = moved(*register);
                let at = *register as usize;
                if at < buf_lo || at >= buf_hi {
                    break;
                }
            }
            let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
            // SAFETY: `entry` belongs to `image`, `aligned` is 16-byte aligned,
            // and stack registers point inside `copy` (with trailing zero slack).
            unsafe {
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    image,
                    context.Rip,
                    entry,
                    context,
                    &mut data,
                    &mut frame,
                    std::ptr::null_mut(),
                );
            }
            context.Rsp = moved(context.Rsp);
            move_all(context);
        }
        if context.Rip == 0
            || !is_canonical_user_va(context.Rip)
            || (context.Rip == prev_rip && context.Rsp == prev_rsp)
        {
            break;
        }
        frames.push(context.Rip);
    }
}

/// Formats `rip` as `module+0xrva` using [`crate::titlewrite::place`], falling
/// back to a raw hex address if no loaded module contains `rip`.
pub(crate) fn format_address(rip: u64) -> String {
    match crate::titlewrite::place(rip as usize) {
        Some((image, offset)) => format!("{image}+{offset:#x}"),
        None => format!("{rip:#x}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_context_16() {
        assert!(std::mem::align_of::<AlignedContext>() >= 16);
        // SAFETY: zeroed `CONTEXT` is valid for testing alignment.
        let ctx = AlignedContext(unsafe { std::mem::zeroed() });
        let addr = (&raw const ctx.0) as usize;
        assert_eq!(addr % 16, 0, "AlignedContext must be 16-byte aligned on the stack");
    }

    #[test]
    fn parse_env_defaults_and_overrides() {
        assert!(parse_env(None));
        assert!(parse_env(Some("")));
        assert!(parse_env(Some("1")));
        assert!(parse_env(Some("on")));
        assert!(parse_env(Some("true")));
        assert!(!parse_env(Some("0")));
        assert!(!parse_env(Some("  0  ")));
        assert!(!parse_env(Some("off")));
        assert!(!parse_env(Some("OFF")));
        assert!(!parse_env(Some("false")));
        assert!(!parse_env(Some("False")));
        assert!(!parse_env(Some("no")));
    }

    #[test]
    fn should_sample_thresholds_and_cap() {
        assert!(!should_sample(0, 0));
        assert!(!should_sample(0, 49_999));
        assert!(should_sample(0, 50_000));
        assert!(should_sample(0, 120_000));
        assert!(!should_sample(1, 50_000));
        assert!(!should_sample(1, 199_999));
        assert!(should_sample(1, 200_000));
        assert!(!should_sample(2, 500_000));
    }

    #[test]
    fn format_spike_suffix_variants() {
        assert_eq!(format_spike_suffix(&[]), "");
        let one = [FrameSample {
            elapsed_ms: 54,
            frames: vec![
                "victory-image-abc.dll+0x1234".into(),
                "ntdll.dll+0x9abc".into(),
            ],
            peers: Vec::new(),
        }];
        assert_eq!(
            format_spike_suffix(&one),
            " | stack=[victory-image-abc.dll+0x1234, ntdll.dll+0x9abc]"
        );
        let two = [
            one[0].clone(),
            FrameSample {
                elapsed_ms: 210,
                frames: vec!["victory-fps2.exe+0x42".into()],
                peers: Vec::new(),
            },
        ];
        assert_eq!(
            format_spike_suffix(&two),
            " | stack=[@54ms: victory-image-abc.dll+0x1234, ntdll.dll+0x9abc; @210ms: victory-fps2.exe+0x42]"
        );
    }

    #[test]
    fn format_spike_suffix_with_peers_and_bound() {
        let single = [FrameSample {
            elapsed_ms: 60,
            frames: vec!["ntdll.dll+0x1".into(), "victory-image-abc.dll+0x6259".into()],
            peers: vec![
                PeerSample {
                    tid: 4000,
                    role: Some("sub"),
                    frames: vec![
                        "victory-image-abc.dll+0x100".into(),
                        "victory-image-abc.dll+0x200".into(),
                    ],
                },
                PeerSample {
                    tid: 1234,
                    role: None,
                    frames: vec!["victory-image-abc.dll+0x5678".into()],
                },
            ],
        }];
        assert_eq!(
            format_spike_suffix(&single),
            " | stack=[ntdll.dll+0x1, victory-image-abc.dll+0x6259] | peers=[sub:t4000: victory-image-abc.dll+0x100, victory-image-abc.dll+0x200; t1234: victory-image-abc.dll+0x5678]"
        );

        let multi = [
            FrameSample {
                elapsed_ms: 55,
                frames: vec!["victory-fps2.exe+0x10".into()],
                peers: vec![PeerSample {
                    tid: 1111,
                    role: None,
                    frames: vec!["victory-image-abc.dll+0xaaaa".into()],
                }],
            },
            FrameSample {
                elapsed_ms: 215,
                frames: vec!["victory-fps2.exe+0x20".into()],
                peers: vec![PeerSample {
                    tid: 2222,
                    role: Some("sub"),
                    frames: vec!["victory-image-abc.dll+0xbbbb".into()],
                }],
            },
        ];
        assert_eq!(
            format_spike_suffix(&multi),
            " | stack=[@55ms: victory-fps2.exe+0x10; @215ms: victory-fps2.exe+0x20] | peers=[@55ms: t1111: victory-image-abc.dll+0xaaaa; @215ms: sub:t2222: victory-image-abc.dll+0xbbbb]"
        );

        // Verify peer suffix is strictly bounded on overly long stacks.
        let huge = [FrameSample {
            elapsed_ms: 70,
            frames: vec!["ntdll.dll+0x1".into()],
            peers: vec![PeerSample {
                tid: 9999,
                role: None,
                frames: vec!["victory-image-0123456789abcdef.dll+0x12345678".into(); 40],
            }],
        }];
        let rendered = format_spike_suffix(&huge);
        let (_, peers_part) = rendered
            .split_once(" | peers=[")
            .expect("peers suffix must be present");
        let inner = peers_part
            .strip_suffix(']')
            .expect("peers suffix must end with ']'");
        assert!(inner.len() <= MAX_PEERS_SUFFIX_LEN);
        assert!(inner.ends_with("..."));
    }

    #[test]
    fn is_idle_sema_wait_detection() {
        assert!(is_idle_sema_wait(&[
            "ntdll.dll+0x160a64".into(),
            "KERNELBASE.dll+0x56a0d".into(),
            "victory-image-143a28c2.dll+0x1234".into(),
        ]));
        assert!(is_idle_sema_wait(&[
            "KERNELBASE.dll+0x56A0D".into(),
        ]));
        assert!(is_idle_sema_wait(&[
            "ntdll.dll+0x100".into(),
            "victory-fps2.exe+0x200".into(),
            "victory-image-143a28c2.dll+0x6259".into(),
        ]));
        assert!(is_idle_sema_wait(&[
            "victory-image-143a28c2.dll+0x4e7f358".into(),
        ]));
        assert!(is_idle_sema_wait(&[
            "KERNELBASE.dll!WaitForSingleObjectEx".into(),
        ]));
        assert!(is_idle_sema_wait(&[
            "rage::sysIpcLightSema::WaitSlow".into(),
        ]));

        // Active game frames and non-exact RVA suffix overlaps must NOT match.
        let active = vec![
            "victory-image-143a28c2.dll+0x1056a0d".into(),
            "victory-image-143a28c2.dll+0x16259".into(),
            "victory-image-143a28c2.dll+0x2481e90".into(),
        ];
        assert!(!is_idle_sema_wait(&active));
        assert!(has_title_image_frame(&active));
        assert!(is_active_title_peer(&active));

        // Idle title thread is NOT an active peer; non-title thread is NOT an active peer.
        let idle_title = vec![
            "ntdll.dll+0x160a64".into(),
            "victory-image-143a28c2.dll+0x6259".into(),
        ];
        assert!(!is_active_title_peer(&idle_title));
        assert!(!is_active_title_peer(&[
            "ntdll.dll+0x100".into(),
            "nvwgf2umx.dll+0x200".into(),
        ]));

        assert!(should_capture_peers(50_000, &active));
        assert!(!should_capture_peers(10_000, &active));
        assert!(should_capture_peers(10_000, &idle_title));

        assert!(is_own_worker_name("victory-submit"));
        assert!(is_own_worker_name("victory-list-0"));
        assert!(is_own_worker_name("victory stall report"));
        assert!(is_own_worker_name("uploads ahead 1"));
        assert!(!is_own_worker_name("D3D12 Submission Thread"));
        assert!(!is_own_worker_name("MainThread"));

        // `compact_peer_frames` preserves a deep `victory-image` caller past `MAX_PEER_FRAMES`.
        let deep = vec![
            "ntdll.dll+0x1".into(),
            "KERNELBASE.dll+0x2".into(),
            "victory-fps2.exe+0x3".into(),
            "victory-fps2.exe+0x4".into(),
            "victory-fps2.exe+0x5".into(),
            "victory-fps2.exe+0x6".into(),
            "victory-image-143a28c2.dll+0xaa".into(),
            "victory-image-143a28c2.dll+0xbb".into(),
        ];
        assert_eq!(
            compact_peer_frames(&deep, 6),
            vec![
                "ntdll.dll+0x1",
                "KERNELBASE.dll+0x2",
                "victory-fps2.exe+0x3",
                "..",
                "victory-image-143a28c2.dll+0xaa",
                "victory-image-143a28c2.dll+0xbb",
            ]
        );
    }

    #[test]
    fn note_submit_thread_dedup() {
        // Pure `SubmitSlot` deduplication and bounded eviction.
        let mut slot = SubmitSlot::new();
        assert!(!slot.insert(0, ()));
        assert!(slot.insert(101, ()));
        assert!(!slot.insert(101, ()));
        assert_eq!(slot.tids(), [101, 0]);
        assert!(slot.insert(202, ()));
        assert!(!slot.insert(202, ()));
        assert_eq!(slot.tids(), [101, 202]);
        // Third distinct TID evicts oldest (`101`).
        assert!(slot.insert(303, ()));
        assert_eq!(slot.tids(), [202, 303]);

        // Live `note_submit_thread` deduplicates repeated calls on the same thread
        // and ignores VIctory's own named worker threads.
        if enabled() {
            // SAFETY: plain Win32 query for current thread ID.
            let self_tid = unsafe { GetCurrentThreadId() };
            note_submit_thread();
            note_submit_thread();
            note_submit_thread();
            {
                let guard = SUBMIT_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
                let matches = guard.entries.iter().filter(|(t, _)| *t == self_tid).count();
                assert_eq!(matches, 1, "note_submit_thread must deduplicate repeated calls");
            }
            assert!(is_tid_in(&SUBMIT_TIDS, self_tid));

            let worker_tid = std::thread::Builder::new()
                .name("victory-submit".into())
                .spawn(|| {
                    // SAFETY: plain Win32 query for current thread ID.
                    let tid = unsafe { GetCurrentThreadId() };
                    note_submit_thread();
                    note_submit_thread();
                    tid
                })
                .expect("spawn victory-submit test thread")
                .join()
                .expect("join victory-submit test thread");
            {
                let guard = SUBMIT_TARGETS.lock().unwrap_or_else(|e| e.into_inner());
                assert!(
                    guard.entries.iter().all(|(t, _)| *t != worker_tid),
                    "victory-* worker thread must not be registered as a title submit thread"
                );
            }
        }
    }

    #[test]
    fn self_skip_refuses_current_thread() {
        let mut buf = vec![0u8; COPY_BYTES + COPY_SLACK];
        // SAFETY: plain query for current thread ID.
        let self_tid = unsafe { GetCurrentThreadId() };
        // Non-null sentinel handle: `capture_remote_frames` MUST bail on `self_tid`
        // BEFORE ever touching the handle.
        let fake_handle = 0x1234usize as HANDLE;
        assert!(capture_remote_frames(fake_handle, self_tid, &mut buf).is_none());
        assert!(capture_remote_frames(std::ptr::null_mut(), self_tid.wrapping_add(1), &mut buf).is_none());
    }

    #[test]
    fn sample_snapshot_lifecycle() {
        let mut slot = SampleSlot::default();
        assert!(slot.drain_for(1).is_empty());

        let s1 = FrameSample {
            elapsed_ms: 55,
            frames: vec!["a.dll+0x1".into()],
            peers: Vec::new(),
        };
        let s2 = FrameSample {
            elapsed_ms: 205,
            frames: vec!["b.dll+0x2".into()],
            peers: Vec::new(),
        };
        let s3 = FrameSample {
            elapsed_ms: 350,
            frames: vec!["c.dll+0x3".into()],
            peers: Vec::new(),
        };

        assert_eq!(slot.push(1, s1.clone()), 1);
        assert_eq!(slot.push(1, s2.clone()), 2);
        // Capped at MAX_SAMPLES_PER_FRAME (2).
        assert_eq!(slot.push(1, s3), 2);
        // Mismatched generation returns empty and discards stale data.
        assert!(slot.drain_for(2).is_empty());

        // Fresh generation stores cleanly and drains once.
        assert_eq!(slot.push(3, s1.clone()), 1);
        assert_eq!(slot.drain_for(3), vec![s1]);
        assert!(slot.drain_for(3).is_empty());

        // `clear_for` resets for the next interval.
        assert_eq!(slot.push(4, s2), 1);
        slot.clear_for(5);
        assert!(slot.drain_for(5).is_empty());
    }
}
