//! Which processors our own threads run on, where a processor has two kinds
//! of cores, and the whole process where it has two sizes of last-level cache
//! (`VICTORY_CACHE_CORES`). `cpu_sets` and `keep_on_fast_cores` are fxceless/victory-fork's
//! (`framelog.rs`, commit 0b0074e0, GPL-3.0-or-later, as this).

/// The system's processor sets of group 0: each one's id, its efficiency
/// class (higher is faster), its logical processor and its physical core index.
fn cpu_sets() -> Vec<(u32, u8, u8, u8)> {
    use windows_sys::Win32::System::SystemInformation::{GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe { GetSystemCpuSetInformation(buffer.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) };
    let mut sets = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
        // SAFETY: a record inside the buffer; each says its own size.
        let info = unsafe { &*(buffer.as_ptr().cast::<u8>().add(at).cast::<SYSTEM_CPU_SET_INFORMATION>()) };
        if info.Size == 0 {
            break;
        }
        // SAFETY: the record's type is CpuSet (the only one there is).
        let set = unsafe { &info.Anonymous.CpuSet };
        if set.Group == 0 {
            sets.push((set.Id, set.EfficiencyClass, set.LogicalProcessorIndex, set.CoreIndex));
        }
        at += info.Size as usize;
    }
    sets
}

/// The sets of the fastest class, if there are slower ones too.
fn fast_of(sets: &[(u32, u8)]) -> Vec<u32> {
    let best = sets.iter().map(|c| c.1).max().unwrap_or(0);
    let fast: Vec<u32> = sets.iter().filter(|c| c.1 == best).map(|c| c.0).collect();
    if fast.len() == sets.len() { Vec::new() } else { fast }
}

/// The sets of the fastest class from logical processor `from` on, if there
/// are slower ones too.
fn fast_from(sets: &[(u32, u8, u8, u8)], from: u8) -> Vec<u32> {
    let classes: Vec<(u32, u8)> = sets.iter().map(|c| (c.0, c.1)).collect();
    let fast = fast_of(&classes);
    sets.iter().filter(|c| c.2 >= from && fast.contains(&c.0)).map(|c| c.0).collect()
}

/// Group 0's last-level caches: the logical processors under each (a mask)
/// and its bytes.
fn last_level_caches() -> Vec<(usize, u32)> {
    use windows_sys::Win32::System::SystemInformation::{
        CACHE_RELATIONSHIP, GetLogicalProcessorInformationEx, RelationCache, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut bytes = 0u32;
    // SAFETY: a size query, then the call into a buffer of that size.
    unsafe { GetLogicalProcessorInformationEx(RelationCache, std::ptr::null_mut(), &mut bytes) };
    let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
    // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
    let ok = unsafe { GetLogicalProcessorInformationEx(RelationCache, buffer.as_mut_ptr().cast(), &mut bytes) };
    let (start, bytes) = (buffer.as_ptr().cast::<u8>(), bytes as usize);
    // A record is shorter than its type (a union of the kinds): its fields are read one by one.
    let body = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
    let mut caches: Vec<(u8, usize, u32)> = Vec::new();
    let mut at = 0usize;
    while ok != 0 && at + body <= bytes {
        // SAFETY: a record's relationship and size, inside the buffer.
        let (relationship, size) = unsafe { (start.add(at).cast::<i32>().read_unaligned(), start.add(at + 4).cast::<u32>().read_unaligned() as usize) };
        if size == 0 || at + size > bytes {
            break;
        }
        if relationship == RelationCache && size >= body + size_of::<CACHE_RELATIONSHIP>() {
            // SAFETY: a cache's record, whole inside the buffer; its first mask.
            let (cache, mask) = unsafe {
                let cache = start.add(at + body).cast::<CACHE_RELATIONSHIP>().read_unaligned();
                (cache, cache.Anonymous.GroupMask)
            };
            if mask.Group == 0 {
                caches.push((cache.Level, mask.Mask, cache.CacheSize));
            }
        }
        at += size;
    }
    let last = caches.iter().map(|c| c.0).max().unwrap_or(0);
    caches.into_iter().filter(|c| c.0 == last).map(|c| (c.1, c.2)).collect()
}

/// The sets (id, logical processor) under the largest last-level cache, if
/// others have a smaller one: the half with 3D V-Cache of a processor that has it on one only.
fn big_cache_of(sets: &[(u32, u8)], caches: &[(usize, u32)]) -> Vec<u32> {
    let most = caches.iter().map(|c| c.1).max().unwrap_or(0);
    let under = caches.iter().filter(|c| c.1 == most).fold(0usize, |all, c| all | c.0);
    let big: Vec<u32> = sets.iter().filter(|s| u32::from(s.1) < usize::BITS && under >> s.1 & 1 != 0).map(|s| s.0).collect();
    if big.len() == sets.len() { Vec::new() } else { big }
}

/// The ids of `sets` (id, class, logical processor, core index) under the largest of `caches` (mask, bytes) and the others,
/// where all cores are of one class and that part has 16 or more and no fewer than the rest (3D V-Cache).
fn split(sets: &[(u32, u8, u8, u8)], caches: &[(usize, u32)]) -> Option<(Vec<u32>, Vec<u32>)> {
    let classes: Vec<(u32, u8)> = sets.iter().map(|s| (s.0, s.1)).collect();
    if !fast_of(&classes).is_empty() {
        return None;
    }
    let places: Vec<(u32, u8)> = sets.iter().map(|s| (s.0, s.2)).collect();
    let big = big_cache_of(&places, caches);
    let rest: Vec<u32> = places.iter().map(|p| p.0).filter(|id| !big.contains(id)).collect();
    (big.len() >= 16 && big.len() >= rest.len()).then_some((big, rest))
}

/// How the submitting thread is placed on a dual-CCD V-Cache processor
/// (`VICTORY_SUBMIT_CORE`: `1` (default) = own dedicated physical core on the V-Cache half,
/// `0` = share all V-Cache cores, `ccd1` = dedicated physical core on the frequency half).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SubmitCore {
    Off,
    VcacheCore,
    OtherCore,
}

fn submit_core_mode() -> SubmitCore {
    static MODE: std::sync::OnceLock<SubmitCore> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_SUBMIT_CORE").ok().as_deref().map(str::trim) {
        Some("0") => SubmitCore::Off,
        Some("ccd1") | Some("other") => SubmitCore::OtherCore,
        _ => SubmitCore::VcacheCore,
    })
}

/// Splits one dedicated physical core (its primary logical processor's CPU set id)
/// out of `group` (removing both SMT siblings of that physical core from the remainder).
fn carve_core(sets: &[(u32, u8, u8, u8)], group: &[u32]) -> Option<(u32, Vec<u32>)> {
    let &(primary_id, _, _, core_idx) = sets.iter().find(|s| group.contains(&s.0))?;
    let others: Vec<u32> = sets
        .iter()
        .filter(|s| group.contains(&s.0) && s.3 != core_idx)
        .map(|s| s.0)
        .collect();
    (!others.is_empty()).then_some((primary_id, others))
}

/// This PC's [`split`].
fn halves() -> Option<&'static (Vec<u32>, Vec<u32>)> {
    static HALVES: std::sync::OnceLock<Option<(Vec<u32>, Vec<u32>)>> = std::sync::OnceLock::new();
    HALVES.get_or_init(|| split(&cpu_sets(), &last_level_caches())).as_ref()
}

/// Whether [`place_process`] put the process on one half.
static PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Reserved CPU set id for `victory-submit` when [`submit_core_mode`] carves a dedicated core.
static SUBMIT_SET: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Default CPU sets actually given to the process (for tests).
static PROCESS_SETS: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();

/// The whole process, the title's threads too, on the part with the larger cache ([`halves`]),
/// with `VICTORY_CACHE_CORES=1` (off by default), unless the process was started with an
/// affinity mask.
///
/// Off by default: on a 9950X3D with an RTX 5080 (Series X, 1440p, DLSS Performance, RT off,
/// `main` at `923e38c`, the prologue's cutscenes then a minute on Jason's boat, runs
/// alternating in one afternoon), placed: median 27.9 / 28.8 / 24.9 fps, cutscenes 36.2 / 40.2 /
/// 34.9, the boat 43.2 / 43.2 / 41.1; not placed: median 38.8 / 37.9, cutscenes 53.1 / 54.0, the
/// boat 39.3 / 39.0. The boat gains about 9 %, the rest loses more: the title's threads, which
/// stream and animate in cutscenes, are short of processors on one half.
pub(crate) fn place_process() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask, SetProcessDefaultCpuSets};
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        if allow_priority_boost() {
            enable_process_priority_boost();
        }
        let Some((big, rest)) = halves() else {
            tracing::info!("no larger cache on a part of 16 logical processors or more: the process is not placed");
            carve_submit_core_alone();
            if w4_sched_relief() {
                reconcile_w4_sched_relief(true);
            }
            return;
        };
        let sets = cpu_sets();
        let mode = submit_core_mode();
        let (proc_sets, carved) = match mode {
            SubmitCore::VcacheCore => match carve_core(&sets, big) {
                Some((id, others)) => (others, Some(id)),
                None => (big.clone(), None),
            },
            SubmitCore::OtherCore => (big.clone(), carve_core(&sets, rest).map(|(id, _)| id)),
            SubmitCore::Off => (big.clone(), None),
        };
        let lps = sets.iter().filter(|s| proc_sets.contains(&s.0)).fold(0usize, |m, s| m | 1 << s.2);
        let every = sets.iter().fold(0usize, |m, s| m | 1 << s.2);
        let on = format!("{lps:#x}");
        if std::env::var_os("VICTORY_CACHE_CORES").is_none_or(|v| v != "1") {
            tracing::info!(on, "the process is not put on the logical processors under the larger cache (VICTORY_CACHE_CORES=1: it is)");
            carve_submit_core_alone();
            if w4_sched_relief() {
                reconcile_w4_sched_relief(true);
            }
            return;
        }
        let (mut ours, mut all) = (0usize, 0usize);
        // SAFETY: this process's own masks.
        if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut ours, &mut all) } != 0 && ours & every != every {
            tracing::warn!(on, mask = %format!("{ours:#x}"), "the process was started with an affinity mask: it is not placed");
            return;
        }
        // SAFETY: our own process and a list of the system's own set ids.
        if unsafe { SetProcessDefaultCpuSets(GetCurrentProcess(), proc_sets.as_ptr(), proc_sets.len() as u32) } == 0 {
            tracing::warn!(error = %std::io::Error::last_os_error(), "the process could not be put on the larger cache's processors");
            return;
        }
        let _ = PROCESS_SETS.set(proc_sets);
        if let Some(id) = carved {
            SUBMIT_SET.store(id, std::sync::atomic::Ordering::Release);
        }
        PLACED.store(true, std::sync::atomic::Ordering::Release);
        tracing::info!(
            on,
            others = rest.len(),
            submit_core = ?mode,
            submit_set = carved.unwrap_or(0),
            "the process runs on the logical processors under the larger cache, pipeline makers, DirectStorage and the runtime's background compiles on the others (VICTORY_CACHE_CORES=1)"
        );
        let watch = std::thread::Builder::new().name("victory-cores".to_owned()).spawn(|| {
            keep_off_the_frames_cores("victory-cores");
            loop {
                keep_runtime_compiles_off_the_frames_cores();
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
        });
        if let Err(error) = watch {
            tracing::warn!(%error, "the runtime's background compiles stay on the frames' cores");
        }
    });
}

/// Where the process is not put on one half ([`place_process`]): on a processor of one core class
/// with two logical processors a core and six cores or more, one physical core (both its logical
/// processors) is kept for `victory-submit` alone, every other thread of the process off it, as
/// [`SubmitCore::VcacheCore`] does on a V-Cache half. The frame waits for that one thread; with an
/// SMT sibling running the title's or the translating threads it ran slower (Ryzen 7 H 260, 8 cores,
/// 16 threads: the submitting thread 50 ms a frame, the card idle behind it 16-63 ms).
/// The last core is taken (core 0 takes most interrupts). Off unless `VICTORY_SUBMIT_CORE_ALONE=1`
/// (and never with `VICTORY_SUBMIT_CORE=0`): on that laptop, median fps 19.0 with it against 19.6
/// without (one run each, inside the run-to-run noise of about 1.5 fps), 20.2-20.5 with it and
/// `VICTORY_WAIT_SPIN=500`; not shown to help yet.
/// On a single-class SMT processor with six physical cores or more, selects the
/// highest-numbered physical core (away from core 0's interrupt load) for
/// `victory-submit` alone: returns `(core_index, primary_set_id, non_submit_set_ids)`.
fn plan_submit_core_alone(sets: &[(u32, u8, u8, u8)]) -> Option<(u8, u32, Vec<u32>)> {
    let classes: Vec<(u32, u8)> = sets.iter().map(|s| (s.0, s.1)).collect();
    // Two kinds of cores: the submitting thread is kept on the fast ones already.
    if !fast_of(&classes).is_empty() {
        return None;
    }
    let mut cores: Vec<u8> = sets.iter().map(|s| s.3).collect();
    cores.sort_unstable();
    cores.dedup();
    if cores.len() < 6 || sets.len() < cores.len() * 2 {
        return None;
    }
    let core = *cores.last()?;
    let &(id, ..) = sets.iter().filter(|s| s.3 == core).min_by_key(|s| s.2)?;
    let others: Vec<u32> = sets.iter().filter(|s| s.3 != core).map(|s| s.0).collect();
    (!others.is_empty()).then_some((core, id, others))
}

fn carve_submit_core_alone() {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask, SetProcessDefaultCpuSets};
    if submit_core_mode() == SubmitCore::Off || std::env::var_os("VICTORY_SUBMIT_CORE_ALONE").is_none_or(|v| v != "1") {
        return;
    }
    let sets = cpu_sets();
    let Some((core, id, others)) = plan_submit_core_alone(&sets) else {
        let classes: Vec<(u32, u8)> = sets.iter().map(|s| (s.0, s.1)).collect();
        if fast_of(&classes).is_empty() {
            let mut cores: Vec<u8> = sets.iter().map(|s| s.3).collect();
            cores.sort_unstable();
            cores.dedup();
            tracing::info!(cores = cores.len(), logical = sets.len(), "no core kept for the submitting thread: fewer than six cores, or no SMT");
        }
        return;
    };
    let every = sets.iter().fold(0usize, |m, s| m | 1 << s.2);
    let (mut ours, mut all) = (0usize, 0usize);
    // SAFETY: this process's own masks.
    if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut ours, &mut all) } != 0 && ours & every != every {
        tracing::warn!(mask = %format!("{ours:#x}"), "the process was started with an affinity mask: no core kept for the submitting thread");
        return;
    }
    // SAFETY: our own process and a list of the system's own set ids.
    if unsafe { SetProcessDefaultCpuSets(GetCurrentProcess(), others.as_ptr(), others.len() as u32) } == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "no core kept for the submitting thread: the process's sets were refused");
        return;
    }
    let _ = PROCESS_SETS.set(others);
    SUBMIT_SET.store(id, std::sync::atomic::Ordering::Release);
    SUBMIT_ALONE.store(true, std::sync::atomic::Ordering::Release);
    tracing::info!(core, set = id, "a physical core kept for the submitting thread alone, every other thread off it (VICTORY_SUBMIT_CORE_ALONE=1)");
}

/// Whether [`carve_submit_core_alone`] kept a core for the submitting thread.
static SUBMIT_ALONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Whether `VICTORY_W4_SCHED_RELIEF` currently owns the carved submit core.
static W4_CARVED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Serializes live `0 -> 1 -> 0` updates of process CPU sets and host worker priorities.
static W4_SCHED_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
/// Duplicated Win32 handle of `victory-submit`, for live `VICTORY_AB` reconciliation.
static SUBMIT_THREAD: std::sync::Mutex<Option<usize>> = std::sync::Mutex::new(None);
/// Duplicated Win32 handles of `victory-list-*` (`THIN`), for live `VICTORY_AB` reconciliation.
static LIST_THREADS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
static W4_TEST_TRACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn w4_sched_can_activate_from(env_val: Option<&std::ffi::OsStr>, in_ab: bool) -> bool {
    in_ab || env_val.is_some_and(|v| v == "1")
}

/// Whether `VICTORY_W4_SCHED_RELIEF` is enabled statically (`=1`) or registered
/// in `VICTORY_AB`. When `false` (default), `keep_submit_core` and `keep_list_worker`
/// skip all handle duplication and mutex locks.
fn w4_sched_can_activate() -> bool {
    #[cfg(test)]
    if W4_TEST_TRACK.load(std::sync::atomic::Ordering::Acquire) {
        return true;
    }
    static CAN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CAN.get_or_init(|| {
        #[cfg(any(feature = "diagnostics", feature = "ab"))]
        let in_ab = crate::ab::bit("VICTORY_W4_SCHED_RELIEF").is_some();
        #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
        let in_ab = false;
        w4_sched_can_activate_from(std::env::var_os("VICTORY_W4_SCHED_RELIEF").as_deref(), in_ab)
    })
}

/// `VICTORY_W4_SCHED_RELIEF=1` (`0` / off by default; live-toggleable via `VICTORY_AB`):
/// isolates `victory-submit` onto its own physical core on 6C+/SMT homogeneous CPUs
/// and drops `victory-list-*` (`THIN`) from `ABOVE_NORMAL` (`+1`) to `NORMAL` (`0`) so
/// 5 command-recording workers do not preempt `victory-submit` or `+1` submit helpers.
fn w4_sched_relief() -> bool {
    crate::asked_for!("VICTORY_W4_SCHED_RELIEF")
}

// SAFETY: standard Win32 `kernel32.dll` priority-boost APIs with exact ABI signatures.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetProcessPriorityBoost(process: *mut std::ffi::c_void, disable_priority_boost: i32) -> i32;
    fn SetThreadPriorityBoost(thread: *mut std::ffi::c_void, disable_priority_boost: i32) -> i32;
    #[cfg(test)]
    fn GetThreadPriorityBoost(
        thread: *mut std::ffi::c_void,
        disable_priority_boost: *mut i32,
    ) -> i32;
}

fn allow_priority_boost_from(env_val: Option<&std::ffi::OsStr>) -> bool {
    env_val
        .and_then(|v| v.to_str())
        .is_some_and(|s| s.trim() == "1")
}

/// `VICTORY_ALLOW_PRIORITY_BOOST=1` (`0` / unset = off by default): keeps
/// Windows dynamic wakeup priority boosts enabled for the process,
/// `victory-submit`, and `victory-list-*`, and raises `victory-submit` to
/// `THREAD_PRIORITY_ABOVE_NORMAL` (`+1`) (unless `VICTORY_SUBMIT_PRIORITY`
/// overrides it) without carving CPU cores or demoting `victory-list-*`
/// (`THIN` workers keep their `+1` `VICTORY_HELPER_PRIORITY=1` priority).
fn allow_priority_boost() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        allow_priority_boost_from(std::env::var_os("VICTORY_ALLOW_PRIORITY_BOOST").as_deref())
    })
}

fn enable_process_priority_boost() {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: enables dynamic wakeup priority boost (`bDisablePriorityBoost = 0`) on our process.
    let ok = unsafe { SetProcessPriorityBoost(GetCurrentProcess(), 0) } != 0;
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::info!(
            ok,
            "process dynamic wakeup priority boost kept enabled (VICTORY_ALLOW_PRIORITY_BOOST=1)"
        );
    });
}

fn enable_submit_priority_boost(what: &str, priority: i32) {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
    // SAFETY: enables dynamic wakeup priority boost (`bDisablePriorityBoost = 0`) on our process and submitting thread.
    let (proc_ok, thread_ok) = unsafe {
        let p = SetProcessPriorityBoost(GetCurrentProcess(), 0) != 0;
        let t = SetThreadPriorityBoost(GetCurrentThread(), 0) != 0;
        (p, t)
    };
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::info!(
            what,
            priority,
            proc_ok,
            thread_ok,
            "submitting thread raised with OS dynamic priority boost enabled, THIN workers preserved (VICTORY_ALLOW_PRIORITY_BOOST=1)"
        );
    });
}

fn enable_thread_priority_boost() {
    use windows_sys::Win32::System::Threading::GetCurrentThread;
    // SAFETY: enables dynamic wakeup priority boost (`bDisablePriorityBoost = 0`) on the calling worker thread.
    unsafe {
        let _ = SetThreadPriorityBoost(GetCurrentThread(), 0);
    }
}

fn duplicate_current_thread() -> Option<usize> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread};
    let mut out = std::ptr::null_mut();
    // SAFETY: duplicates the current thread's pseudo-handle into a real handle in this process.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentThread(),
            GetCurrentProcess(),
            &mut out,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    (ok != 0 && !out.is_null()).then_some(out as usize)
}

fn thread_alive(handle: usize) -> bool {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    // SAFETY: zero-timeout query on a thread handle duplicated by this process.
    unsafe { WaitForSingleObject(handle as _, 0) != WAIT_OBJECT_0 }
}

fn w4_carve_candidate() -> Option<&'static (u8, u32, Vec<u32>)> {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    static CANDIDATE: std::sync::OnceLock<Option<(u8, u32, Vec<u32>)>> = std::sync::OnceLock::new();
    CANDIDATE
        .get_or_init(|| {
            if submit_core_mode() == SubmitCore::Off {
                return None;
            }
            let sets = cpu_sets();
            let (core, id, others) = plan_submit_core_alone(&sets)?;
            let every = sets
                .iter()
                .fold(0usize, |m, s| m | 1usize.checked_shl(u32::from(s.2)).unwrap_or(0));
            let (mut ours, mut all) = (0usize, 0usize);
            // SAFETY: queries this process's own affinity masks.
            if unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut ours, &mut all) } != 0
                && ours & every != every
            {
                return None;
            }
            Some((core, id, others))
        })
        .as_ref()
}

fn submit_priority_for(isolated: bool, override_val: Option<&str>) -> i32 {
    use windows_sys::Win32::System::Threading::{
        THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
    };
    match override_val.and_then(|v| v.trim().parse::<i32>().ok()) {
        Some(p) => p.clamp(-2, 2),
        None if isolated => THREAD_PRIORITY_HIGHEST,
        None => THREAD_PRIORITY_ABOVE_NORMAL,
    }
}

/// Updates process default CPU sets for `on` while holding [`W4_SCHED_LOCK`].
/// Returns `Some(Some((core, id, others_len)))` when newly carved, `Some(None)` when
/// restored to stock, or `None` when unchanged.
fn reconcile_w4_carve_locked(on: bool) -> Option<Option<(u8, u32, usize)>> {
    use std::sync::atomic::Ordering::{Acquire, Release};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessDefaultCpuSets};
    if PLACED.load(Acquire) || SUBMIT_ALONE.load(Acquire) {
        return None;
    }
    if on
        && !W4_CARVED.load(Acquire)
        && let Some(&(core, id, ref others)) = w4_carve_candidate()
    {
        // SAFETY: our own process and system CPU set ids from `GetSystemCpuSetInformation`.
        let set_ok = unsafe {
            SetProcessDefaultCpuSets(
                GetCurrentProcess(),
                others.as_ptr(),
                others.len() as u32,
            )
        } != 0;
        if set_ok {
            SUBMIT_SET.store(id, Release);
            W4_CARVED.store(true, Release);
            return Some(Some((core, id, others.len())));
        }
    } else if !on && W4_CARVED.load(Acquire) {
        // SAFETY: `(null, 0)` clears process default CPU sets back to unrestricted.
        let _ = unsafe { SetProcessDefaultCpuSets(GetCurrentProcess(), std::ptr::null(), 0) };
        SUBMIT_SET.store(0, Release);
        W4_CARVED.store(false, Release);
        return Some(None);
    }
    None
}

/// Applies or restores `VICTORY_W4_SCHED_RELIEF` across process default CPU sets,
/// `victory-submit`, and `victory-list-*` (`0 -> 1 -> 0` live A/B safe).
pub(crate) fn reconcile_w4_sched_relief(on: bool) {
    use std::sync::atomic::Ordering::Acquire;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        SetThreadPriority, SetThreadSelectedCpuSets, THREAD_PRIORITY_NORMAL,
    };
    let submit_env = std::env::var("VICTORY_SUBMIT_PRIORITY").ok();
    let list_env = std::env::var("VICTORY_LIST_PRIORITY").ok();
    let helper_prio = helper_priority();
    let _ = w4_carve_candidate();

    let carved_change = {
        let _guard = W4_SCHED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let change = reconcile_w4_carve_locked(on);

        let isolated = PLACED.load(Acquire) || SUBMIT_ALONE.load(Acquire) || W4_CARVED.load(Acquire);
        let submit_prio = submit_priority_for(isolated, submit_env.as_deref());
        let submit_id = SUBMIT_SET.load(Acquire);
        {
            let mut slot = SUBMIT_THREAD.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = *slot {
                if !thread_alive(h) {
                    // SAFETY: closing an exited thread handle we duplicated.
                    unsafe { CloseHandle(h as _) };
                    *slot = None;
                } else {
                    // SAFETY: duplicated handle to `victory-submit`.
                    unsafe { SetThreadPriority(h as _, submit_prio) };
                    if submit_id != 0 {
                        let ids = [submit_id];
                        // SAFETY: duplicated handle and valid system CPU set id.
                        unsafe { SetThreadSelectedCpuSets(h as _, ids.as_ptr(), 1) };
                    } else {
                        let fast = if stage() >= 1 {
                            let sets = cpu_sets();
                            let classes: Vec<(u32, u8)> = sets.iter().map(|s| (s.0, s.1)).collect();
                            fast_of(&classes)
                        } else {
                            Vec::new()
                        };
                        let (ptr, len) = if fast.is_empty() {
                            (std::ptr::null(), 0)
                        } else {
                            (fast.as_ptr(), fast.len() as u32)
                        };
                        // SAFETY: duplicated handle and system CPU set ids (or empty to clear).
                        unsafe { SetThreadSelectedCpuSets(h as _, ptr, len) };
                    }
                }
            }
        }

        let placed_now = PLACED.load(Acquire);
        let target_list_prio =
            list_priority_for_w4(placed_now, on, list_env.as_deref(), helper_prio)
                .unwrap_or(THREAD_PRIORITY_NORMAL);
        {
            let mut list = LIST_THREADS.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|&h| {
                if !thread_alive(h) {
                    // SAFETY: closing an exited thread handle we duplicated.
                    unsafe { CloseHandle(h as _) };
                    return false;
                }
                // SAFETY: duplicated handle to a live `victory-list-*` thread.
                unsafe { SetThreadPriority(h as _, target_list_prio) };
                true
            });
        }
        change
    };

    match carved_change {
        Some(Some((core, set, others))) => tracing::info!(
            core,
            set,
            others,
            "dedicated physical core isolated for victory-submit (VICTORY_W4_SCHED_RELIEF=1)"
        ),
        Some(None) => tracing::info!(
            "dedicated victory-submit core restored to stock (VICTORY_W4_SCHED_RELIEF=0)"
        ),
        None => {}
    }
}

/// The runtime's "D3D Background Thread"s (shaders compiled again, for minutes after pipelines are
/// made or loaded) on the other half too: as threads of the process they take its default sets.
fn keep_runtime_compiles_off_the_frames_cores() {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcessId, GetThreadDescription, OpenThread, SetThreadSelectedCpuSets, THREAD_QUERY_LIMITED_INFORMATION,
        THREAD_SET_LIMITED_INFORMATION,
    };
    static MOVED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let Some((_, rest)) = placed() else { return };
    let mut moved = 0;
    // SAFETY: a snapshot of our own, walked with a sized entry; handles opened here are closed, names freed as asked.
    unsafe {
        let own = GetCurrentProcessId();
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return;
        }
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            let thread = if entry.th32OwnerProcessID == own {
                OpenThread(THREAD_QUERY_LIMITED_INFORMATION | THREAD_SET_LIMITED_INFORMATION, 0, entry.th32ThreadID)
            } else {
                std::ptr::null_mut()
            };
            if !thread.is_null() {
                let mut name = std::ptr::null_mut();
                if GetThreadDescription(thread, &mut name) >= 0 && !name.is_null() {
                    let len = (0..).take_while(|&i| *name.add(i) != 0).count();
                    let text = String::from_utf16_lossy(std::slice::from_raw_parts(name, len));
                    LocalFree(name.cast());
                    if text.starts_with("D3D") && text.to_lowercase().contains("background") {
                        moved += usize::from(SetThreadSelectedCpuSets(thread, rest.as_ptr(), rest.len() as u32) != 0);
                    }
                }
                CloseHandle(thread);
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    if moved > MOVED.swap(moved, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!(threads = moved, "the runtime's background compiles run on the half the frames' are not on");
    }
}

/// The half the process was put on and the other one; `None` where it was not put on one.
fn placed() -> Option<&'static (Vec<u32>, Vec<u32>)> {
    halves().filter(|_| PLACED.load(std::sync::atomic::Ordering::Relaxed))
}

/// Asks the system to run the calling thread, one below the frame's in priority (a pipeline maker, DirectStorage's), on
/// the half the process was not put on ([`place_process`]); nothing where it was not. Parking goes before it.
pub(crate) fn keep_off_the_frames_cores(what: &str) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    let Some((_, rest)) = placed() else { return };
    // SAFETY: our own thread and a list of the system's own set ids.
    if unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), rest.as_ptr(), rest.len() as u32) } == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), "the thread could not be kept off the frames' cores");
    }
}

/// `VICTORY_PIPELINE_FAST_CORES=n`: a pipeline worker making one that took
/// 10 s or more before (the slow list's time) is kept on the fast cores from
/// logical processor `n` on while it makes it, and let go after; the `n`
/// below it are left to other programs. Unset: off. A program that takes
/// minutes to translate can otherwise end up on a slow core.
pub(crate) fn hold_long_on_fast_cores() -> bool {
    long_from().is_some()
}

fn long_from() -> Option<u8> {
    static FROM: std::sync::OnceLock<Option<u8>> = std::sync::OnceLock::new();
    *FROM.get_or_init(|| {
        let v = std::env::var("VICTORY_PIPELINE_FAST_CORES").ok()?;
        v.trim().parse().ok()
    })
}

/// Keeps the calling thread on those cores (`hold`), or puts it back where
/// [`keep_off_the_frames_cores`] had it.
pub(crate) fn hold_on_fast_cores(hold: bool) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    static FAST: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    let fast = FAST.get_or_init(|| {
        let from = long_from().unwrap_or(0);
        let mut fast = fast_from(&cpu_sets(), from);
        if let Some((_, rest)) = placed() {
            fast.retain(|id| rest.contains(id));
        }
        tracing::info!(fast = fast.len(), from, "long pipelines are kept on the fast cores");
        fast
    });
    if fast.is_empty() {
        return;
    }
    let back = placed().map(|h| &h.1);
    let (list, n) = match (hold, back) {
        (true, _) => (fast.as_ptr(), fast.len() as u32),
        (false, Some(rest)) => (rest.as_ptr(), rest.len() as u32),
        (false, None) => (std::ptr::null(), 0),
    };
    // SAFETY: our own thread and a list of the system's own set ids (or none,
    // which clears the selection).
    if unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), list, n) } == 0 {
        tracing::warn!(hold, error = %std::io::Error::last_os_error(), "the pipeline worker's processors could not be set");
    }
}

/// The logical processors [`keep_off_the_frames_cores`] puts a thread on: the other half where
/// the process was placed, else all of them.
pub(crate) fn off_the_frames_cores() -> usize {
    placed().map_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get()), |h| h.1.len())
}

/// `VICTORY_FAST_CORES`: 0: no thread asks; 1: the threads a frame waits for
/// one by one; 2 (the default): the threads they share their work with too;
/// 3: those that work beside the rest as well (lists translated, descriptors
/// made): more threads by then than the fast cores run at a time, while the
/// slow ones stood idle.
fn stage() -> u32 {
    static STAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *STAGE.get_or_init(|| std::env::var("VICTORY_FAST_CORES").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(2))
}

/// Places the single submitting thread (`victory-submit`): on a dual-CCD V-Cache processor
/// with [`SubmitCore::VcacheCore`] / [`SubmitCore::OtherCore`], gives it its own dedicated
/// physical core (no SMT sibling contention) and `THREAD_PRIORITY_HIGHEST` (unless
/// `VICTORY_SUBMIT_PRIORITY` overrides it).
pub(crate) fn keep_submit_core(what: &str) {
    use std::sync::atomic::Ordering::Acquire;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, SetThreadSelectedCpuSets,
    };
    keep_on_fast_cores(what);
    let env = std::env::var("VICTORY_SUBMIT_PRIORITY").ok();
    if !w4_sched_can_activate() {
        let isolated = PLACED.load(Acquire) || SUBMIT_ALONE.load(Acquire);
        let prio = submit_priority_for(isolated, env.as_deref());
        // SAFETY: our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), prio) };
        if allow_priority_boost() {
            enable_submit_priority_boost(what, prio);
        }
        let id = SUBMIT_SET.load(Acquire);
        if id != 0 {
            let ids = [id];
            // SAFETY: our own thread and a valid system CPU set id.
            if unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), ids.as_ptr(), 1) } != 0 {
                tracing::info!(what, set = id, priority = prio, "submitting thread placed on dedicated core (VICTORY_SUBMIT_CORE)");
            } else {
                tracing::warn!(what, error = %std::io::Error::last_os_error(), "could not pin submitting thread to dedicated core");
            }
        }
        return;
    }

    let _ = w4_carve_candidate();
    let (carved_change, id, prio, pin_res) = {
        let _guard = W4_SCHED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let relief_now = w4_sched_relief();
        let change = reconcile_w4_carve_locked(relief_now);
        if let Some(dup) = duplicate_current_thread() {
            let mut slot = SUBMIT_THREAD.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(old) = slot.replace(dup) {
                // SAFETY: closing a previously duplicated thread handle we own.
                unsafe { CloseHandle(old as _) };
            }
        }
        let isolated = PLACED.load(Acquire) || SUBMIT_ALONE.load(Acquire) || W4_CARVED.load(Acquire);
        let prio = submit_priority_for(isolated, env.as_deref());
        // SAFETY: our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), prio) };
        if allow_priority_boost() {
            enable_submit_priority_boost(what, prio);
        }
        let id = SUBMIT_SET.load(Acquire);
        let pin_res = if id != 0 {
            let ids = [id];
            // SAFETY: our own thread and a valid system CPU set id.
            if unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), ids.as_ptr(), 1) } != 0 {
                Some(Ok(()))
            } else {
                Some(Err(std::io::Error::last_os_error()))
            }
        } else {
            None
        };
        (change, id, prio, pin_res)
    };

    if let Some(Some((core, set, others))) = carved_change {
        tracing::info!(
            core,
            set,
            others,
            "dedicated physical core isolated for victory-submit (VICTORY_W4_SCHED_RELIEF=1)"
        );
    }
    match pin_res {
        Some(Ok(())) => tracing::info!(
            what,
            set = id,
            priority = prio,
            "submitting thread placed on dedicated core (VICTORY_SUBMIT_CORE)"
        ),
        Some(Err(error)) => tracing::warn!(
            what,
            %error,
            "could not pin submitting thread to dedicated core"
        ),
        None => {}
    }
}

/// Asks the system to run the calling thread, which a frame waits for, on
/// the fast cores only, where the processor has two kinds. That fork's submit
/// thread was found on a slow one in 1,529 looks of 24,021. (A selection holds
/// unless its processors are parked.) The title's threads are not asked for.
pub(crate) fn keep_on_fast_cores(what: &str) {
    ask(what, 1);
}

/// [`keep_on_fast_cores`] for one of the threads a submission's preparing or
/// a landing shares its work with.
pub(crate) fn keep_helper_on_fast_cores(what: &str) {
    ask(what, 2);
}

/// [`keep_on_fast_cores`] for one of many threads whose work is ahead of what
/// a frame waits for.
pub(crate) fn keep_many_on_fast_cores(what: &str) {
    ask(what, 3);
}

/// `VICTORY_LIST_PRIORITY` (`-2..=2`) if set; else `BELOW_NORMAL` when placed
/// on one V-Cache CCD, or `helper_prio` (`VICTORY_HELPER_PRIORITY`) otherwise.
fn list_priority_for(is_placed: bool, override_val: Option<&str>, helper_prio: Option<i32>) -> Option<i32> {
    if let Some(p) = override_val.and_then(|v| v.trim().parse::<i32>().ok()) {
        return Some(p.clamp(-2, 2));
    }
    if is_placed {
        Some(windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL)
    } else {
        helper_prio
    }
}

fn list_priority_for_w4(
    is_placed: bool,
    w4_relief: bool,
    override_val: Option<&str>,
    helper_prio: Option<i32>,
) -> Option<i32> {
    if w4_relief && !is_placed && override_val.and_then(|v| v.trim().parse::<i32>().ok()).is_none() {
        return Some(windows_sys::Win32::System::Threading::THREAD_PRIORITY_NORMAL);
    }
    list_priority_for(is_placed, override_val, helper_prio)
}

/// Priority and core selection for command-list translators (`victory-list-*`).
/// When placed on one V-Cache CCD, inherits its CPU sets and yields via `BELOW_NORMAL`.
pub(crate) fn keep_list_worker(what: &str) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    select_fast_cores(what, 3);
    if allow_priority_boost() {
        enable_thread_priority_boost();
    }
    let env = std::env::var("VICTORY_LIST_PRIORITY").ok();
    let helper_prio = helper_priority();
    if !w4_sched_can_activate() {
        let placed_now = PLACED.load(std::sync::atomic::Ordering::Acquire);
        if let Some(priority) = list_priority_for(placed_now, env.as_deref(), helper_prio) {
            // SAFETY: this thread's own priority.
            let set = unsafe { SetThreadPriority(GetCurrentThread(), priority) } != 0;
            tracing::debug!(what, priority, set, "list translator priority (VICTORY_LIST_PRIORITY)");
        }
        return;
    }

    let applied = {
        let _guard = W4_SCHED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dup) = duplicate_current_thread() {
            let mut list = LIST_THREADS.lock().unwrap_or_else(|e| e.into_inner());
            list.retain(|&h| {
                let alive = thread_alive(h);
                if !alive {
                    // SAFETY: closing an exited thread handle we duplicated.
                    unsafe { CloseHandle(h as _) };
                }
                alive
            });
            list.push(dup);
        }
        let placed_now = PLACED.load(std::sync::atomic::Ordering::Acquire);
        let relief_now = w4_sched_relief();
        list_priority_for_w4(placed_now, relief_now, env.as_deref(), helper_prio).map(|priority| {
            // SAFETY: this thread's own priority, applied under `W4_SCHED_LOCK`.
            let set = unsafe { SetThreadPriority(GetCurrentThread(), priority) } != 0;
            (priority, set)
        })
    };
    if let Some((priority, set)) = applied {
        tracing::debug!(what, priority, set, "list translator priority (VICTORY_LIST_PRIORITY)");
    }
}

/// The priority our own threads that a frame waits for, and those they share
/// their work with, run at (`VICTORY_HELPER_PRIORITY=<n>`, a thread priority
/// from -2 to 2; not given: as made, normal, the submitting thread above
/// normal). On a placed V-Cache CCD, [`keep_list_worker`] overrides list
/// translators to `BELOW_NORMAL` so they yield to submit helpers and title work.
fn helper_priority() -> Option<i32> {
    static PRIORITY: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *PRIORITY.get_or_init(|| {
        std::env::var("VICTORY_HELPER_PRIORITY").ok().and_then(|v| v.trim().parse::<i32>().ok()).map(|p| p.clamp(-2, 2))
    })
}

fn ask(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    if let Some(priority) = helper_priority() {
        // SAFETY: this thread's own priority.
        let set = unsafe { SetThreadPriority(GetCurrentThread(), priority) } != 0;
        tracing::debug!(what, priority, set, "the thread's priority (VICTORY_HELPER_PRIORITY)");
    }
    select_fast_cores(what, from);
}

fn select_fast_cores(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    if stage() < from {
        return;
    }
    static FAST: std::sync::OnceLock<(Vec<u32>, usize)> = std::sync::OnceLock::new();
    let (fast, of) = FAST.get_or_init(|| {
        let sets = cpu_sets();
        let classes: Vec<(u32, u8)> = sets.iter().map(|s| (s.0, s.1)).collect();
        (fast_of(&classes), sets.len())
    });
    // All alike (or nothing known): nothing to ask for.
    if fast.is_empty() {
        return;
    }
    // SAFETY: our own thread and a list of the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), fast.as_ptr(), fast.len() as u32) };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), "the thread could not be kept on the fast cores");
    } else {
        tracing::info!(what, fast = fast.len(), of, "the thread is kept on the fast cores (VICTORY_FAST_CORES=0: not)");
    }
}

/// Whether the threads the submitting thread waits for run at its priority
/// (`VICTORY_HELPER_PRIORITY`, on unless `0`; `VICTORY_AB` can flip it while
/// the title runs): above normal, ahead of the title's threads and of the
/// threads that translate lists. They are the threads that spread its work
/// (`shadow::wide`, the pools of `land`), the one that makes the heaps'
/// records and the one that passes over the heap's views beside the lists.
///
/// On a processor with six cores (i5-12400F, 12 threads) the title's threads
/// and eight translating lists kept every core busy, and the submitting
/// thread (above normal since `queue::behind`) stood waiting for helpers at
/// normal priority that were not running. Measured with `VICTORY_AB` in one
/// run (run10, Series S at 540p, medians of 5-second windows in the world,
/// off / on): 8.6 / 9.6 fps, refreshes 23.1 / 17.6 ms a frame, waiting for
/// the heaps' records 6.2 / 2.5 ms, the card idle behind the submitting
/// thread 24.7 / 13.2 ms. Lowering the translating threads below normal as
/// well made each list call about 5 % slower, with no clear gain of its own.
fn helpers_raised() -> bool {
    crate::toggled!("VICTORY_HELPER_PRIORITY")
}

/// A helper's priority ([`helpers_raised`]). [`Self::keep`] is called before
/// each piece of work; it asks the system only when the switch has changed.
pub(crate) struct Priority {
    applied: Option<bool>,
}

impl Priority {
    pub(crate) fn new() -> Self {
        let mut priority = Self { applied: None };
        priority.keep();
        priority
    }

    pub(crate) fn keep(&mut self) {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
        };
        let on = helpers_raised();
        if self.applied == Some(on) {
            return;
        }
        let priority = if on { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL };
        // SAFETY: our own thread.
        unsafe { SetThreadPriority(GetCurrentThread(), priority) };
        self.applied = Some(on);
    }
}

/// `VICTORY_CPU_LOG=1`: once a second, for the title memory copies and the
/// heap pass, the time each thread spent at them by the logical processor it
/// was on when a piece ended (`GetCurrentProcessorNumber`), and the share of
/// it on the fast cores. Off by default.
pub(crate) mod log {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};

    pub(crate) const COPIES: usize = 0;
    pub(crate) const HEAP: usize = 1;
    const WHAT: [&str; 2] = ["copies", "heap pass"];
    const CPUS: usize = 64;

    static ON: LazyLock<bool> = LazyLock::new(|| std::env::var_os("VICTORY_CPU_LOG").is_some_and(|v| v == "1"));

    struct Thread {
        name: String,
        micros: [[AtomicU64; CPUS]; 2],
    }

    static THREADS: Mutex<Vec<Arc<Thread>>> = Mutex::new(Vec::new());

    thread_local! {
        static THIS: Arc<Thread> = {
            let this = Arc::new(Thread {
                name: std::thread::current().name().unwrap_or("title").to_owned(),
                micros: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
            });
            THREADS.lock().unwrap_or_else(|e| e.into_inner()).push(this.clone());
            this
        };
    }

    /// `us` spent at `what` by the calling thread.
    pub(crate) fn note(what: usize, us: u64) {
        if !*ON {
            return;
        }
        static WATCHER: std::sync::Once = std::sync::Once::new();
        WATCHER.call_once(|| {
            std::thread::Builder::new().name("victory-cpu-log".into()).spawn(watch).ok();
        });
        // SAFETY: no arguments; the calling thread's processor number.
        let cpu = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessorNumber() } as usize;
        THIS.with(|t| t.micros[what][cpu.min(CPUS - 1)].fetch_add(us, Ordering::Relaxed));
    }

    fn watch() {
        let sets = super::cpu_sets();
        let best = sets.iter().map(|c| c.1).max().unwrap_or(0);
        let fast = |cpu: usize| sets.iter().any(|c| c.2 as usize == cpu && c.1 == best);
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let threads = THREADS.lock().unwrap_or_else(|e| e.into_inner()).clone();
            for (what, name) in WHAT.iter().enumerate() {
                let (mut all, mut on_fast) = (0u64, 0u64);
                let mut by = std::collections::BTreeMap::<&str, ([u64; CPUS], usize)>::new();
                for t in &threads {
                    let taken: Vec<u64> = t.micros[what].iter().map(|m| m.swap(0, Ordering::Relaxed)).collect();
                    if taken.iter().all(|&us| us == 0) {
                        continue;
                    }
                    let entry = by.entry(&t.name).or_insert(([0; CPUS], 0));
                    entry.1 += 1;
                    for (cpu, &us) in taken.iter().enumerate() {
                        entry.0[cpu] += us;
                        all += us;
                        if fast(cpu) {
                            on_fast += us;
                        }
                    }
                }
                if all == 0 {
                    continue;
                }
                let threads: Vec<String> = by
                    .iter()
                    .map(|(name, (cpus, n))| {
                        let at: Vec<String> = cpus
                            .iter()
                            .enumerate()
                            .filter(|&(_, &us)| us >= 100)
                            .map(|(cpu, &us)| format!("{cpu}:{:.1}", us as f64 / 1e3))
                            .collect();
                        format!("{name} x{n} {:.1} ms [{}]", cpus.iter().sum::<u64>() as f64 / 1e3, at.join(" "))
                    })
                    .collect();
                tracing::info!(
                    "cpu {name} {:.1} ms, {:.0}% on the fast cores: {}",
                    all as f64 / 1e3,
                    on_fast as f64 * 100.0 / all as f64,
                    threads.join("; ")
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fast_cores_are_those_of_the_best_class_if_there_is_a_worse_one() {
        assert_eq!(fast_of(&[(256, 1), (257, 1), (258, 0)]), [256, 257]);
        assert!(fast_of(&[(256, 0), (257, 0)]).is_empty());
        assert!(fast_of(&[]).is_empty());
        assert_eq!(fast_from(&[(256, 1, 0, 0), (257, 1, 4, 2), (258, 0, 16, 8)], 4), [257]);
        assert_eq!(fast_from(&[(256, 1, 0, 0), (257, 1, 4, 2), (258, 0, 16, 8)], 0), [256, 257]);
        assert!(fast_from(&[(256, 0, 0, 0), (257, 0, 4, 2)], 0).is_empty());
        assert!(!cpu_sets().is_empty());
        std::thread::spawn(|| keep_on_fast_cores("test")).join().unwrap();
        std::thread::spawn(|| {
            hold_on_fast_cores(true);
            hold_on_fast_cores(false);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn the_cores_under_the_larger_cache_are_told_apart() {
        let sets = [(256, 0), (257, 1), (258, 2), (259, 3)];
        assert_eq!(big_cache_of(&sets, &[(0b0011, 96 << 20), (0b1100, 32 << 20)]), [256, 257]);
        assert!(big_cache_of(&sets[..2], &[(0b01, 32 << 20), (0b10, 32 << 20)]).is_empty());
        assert!(big_cache_of(&sets[..2], &[(0b11, 96 << 20)]).is_empty());
        assert!(big_cache_of(&sets, &[]).is_empty());
        assert!(big_cache_of(&[], &[(0b11, 96 << 20)]).is_empty());
        // 16 of 32 like logical processors under the larger cache: two halves; 12 of 24, or 8 of 32: none.
        let like = |n: u8| (0..n).map(|i| (256 + u32::from(i), 0u8, i, i / 2)).collect::<Vec<_>>();
        let low = |n: u8| (1usize << n) - 1;
        let two = |big: u8, all: u8| [(low(big), 96 << 20), (low(all) & !low(big), 32 << 20)];
        assert_eq!(split(&like(32), &two(16, 32)).map(|h| (h.0.len(), h.1.len())), Some((16, 16)));
        assert_eq!(split(&like(24), &two(12, 24)), None);
        assert_eq!(split(&like(32), &two(8, 32)), None);
        assert_eq!(split(&like(32), &[(low(32), 32 << 20)]), None);
        let mut hybrid = like(32);
        hybrid[31].1 = 1;
        assert_eq!(split(&hybrid, &two(16, 32)), None);
        let all32 = like(32);
        let (big32, _) = split(&all32, &two(16, 32)).unwrap();
        let (primary, others) = carve_core(&all32, &big32).unwrap();
        assert_eq!(primary, 256);
        assert_eq!(others.len(), 14);
        assert!(!others.contains(&256) && !others.contains(&257));
        // This PC's own, whatever it has: the part found is some of its sets, not all.
        let sets: Vec<(u32, u8)> = cpu_sets().iter().map(|s| (s.0, s.2)).collect();
        let big = big_cache_of(&sets, &last_level_caches());
        assert!(big.len() < sets.len().max(1) && big.iter().all(|id| sets.iter().any(|s| s.0 == *id)));
        println!("{} logical processors, {} under the larger cache, halves: {}", sets.len(), big.len(), halves().is_some());
    }

    /// With `VICTORY_TEST_PLACE=1`, for the cost tests after it in one process (`--include-ignored
    /// --test-threads=1 --exact`, by name): the process placed as in a run of the title.
    #[test]
    #[ignore]
    fn the_process_is_placed_for_later_tests() {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessDefaultCpuSets};
        if std::env::var_os("VICTORY_TEST_PLACE").is_none_or(|v| v != "1") {
            return;
        }
        place_process();
        let (mut ids, mut count) = ([0u32; 256], 0u32);
        // SAFETY: a query into a buffer of that many ids.
        assert!(unsafe { GetProcessDefaultCpuSets(GetCurrentProcess(), ids.as_mut_ptr(), ids.len() as u32, &mut count) } != 0);
        assert_eq!(ids[..count as usize], *PROCESS_SETS.get().map_or(&[][..], Vec::as_slice));
        println!("placed on {count} of {} logical processors", cpu_sets().len());
    }

    #[test]
    fn list_worker_priority_drops_below_normal_only_when_placed_or_overridden() {
        use windows_sys::Win32::System::Threading::THREAD_PRIORITY_BELOW_NORMAL;
        // When not placed on one CCD, preserve `VICTORY_HELPER_PRIORITY` behaviour.
        assert_eq!(list_priority_for(false, None, None), None);
        assert_eq!(list_priority_for(false, None, Some(1)), Some(1));
        assert_eq!(list_priority_for(false, Some("-1"), Some(1)), Some(-1));
        // When placed on one V-Cache CCD, drop below normal unless explicitly overridden.
        assert_eq!(list_priority_for(true, None, Some(1)), Some(THREAD_PRIORITY_BELOW_NORMAL));
        assert_eq!(list_priority_for(true, None, None), Some(THREAD_PRIORITY_BELOW_NORMAL));
        assert_eq!(list_priority_for(true, Some("0"), Some(1)), Some(0));
        assert_eq!(list_priority_for(true, Some("9"), Some(1)), Some(2));
        assert_eq!(list_priority_for(true, Some("-9"), Some(1)), Some(-2));
        assert_eq!(list_priority_for(true, Some("bad"), Some(1)), Some(THREAD_PRIORITY_BELOW_NORMAL));
    }

    #[test]
    fn six_core_twelve_thread_submit_core_and_w4_list_priorities() {
        use windows_sys::Win32::System::Threading::{
            THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST,
            THREAD_PRIORITY_NORMAL,
        };
        // Synthetic 6C/12T homogeneous SMT processor (e.g. Ryzen 5 5600X): Core 5 (LP 10..11) carved.
        let zen3_6c12t: Vec<(u32, u8, u8, u8)> =
            (0..12u8).map(|lp| (256 + u32::from(lp), 0, lp, lp / 2)).collect();
        let (core, submit_id, others) = plan_submit_core_alone(&zen3_6c12t).unwrap();
        assert_eq!(core, 5);
        assert_eq!(submit_id, 266); // LP 10 (primary SMT thread of Core 5)
        assert_eq!(others, (256..266).collect::<Vec<u32>>()); // Cores 0..4 (10 LPs), neither 266 nor 267

        // Fewer than 6 physical cores (4C/8T), no SMT (6C/6T), or hybrid P+E: no core carved.
        let zen_4c8t: Vec<(u32, u8, u8, u8)> =
            (0..8u8).map(|lp| (256 + u32::from(lp), 0, lp, lp / 2)).collect();
        assert_eq!(plan_submit_core_alone(&zen_4c8t), None);
        let no_smt_6c: Vec<(u32, u8, u8, u8)> =
            (0..6u8).map(|lp| (256 + u32::from(lp), 0, lp, lp)).collect();
        assert_eq!(plan_submit_core_alone(&no_smt_6c), None);
        let mut hybrid = zen3_6c12t.clone();
        hybrid[0].1 = 1;
        assert_eq!(plan_submit_core_alone(&hybrid), None);

        // Submit priority: ABOVE_NORMAL when shared, HIGHEST when isolated, clamped on override.
        assert_eq!(submit_priority_for(false, None), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(submit_priority_for(true, None), THREAD_PRIORITY_HIGHEST);
        assert_eq!(submit_priority_for(true, Some("0")), THREAD_PRIORITY_NORMAL);
        assert_eq!(submit_priority_for(false, Some("9")), THREAD_PRIORITY_HIGHEST);

        // W4 list priority (`0 -> 1 -> 0`): drops THIN from +1 to NORMAL (0) on non-placed 6C/12T,
        // restores helper_prio when off, and preserves Dual-CCD V-Cache BELOW_NORMAL and explicit overrides.
        assert_eq!(list_priority_for_w4(false, false, None, Some(1)), Some(THREAD_PRIORITY_ABOVE_NORMAL));
        assert_eq!(list_priority_for_w4(false, true, None, Some(1)), Some(THREAD_PRIORITY_NORMAL));
        assert_eq!(list_priority_for_w4(false, false, None, Some(1)), Some(THREAD_PRIORITY_ABOVE_NORMAL));
        assert_eq!(list_priority_for_w4(true, true, None, Some(1)), Some(THREAD_PRIORITY_BELOW_NORMAL));
        assert_eq!(list_priority_for_w4(false, true, Some("-1"), Some(1)), Some(THREAD_PRIORITY_BELOW_NORMAL));

        // Default-OFF gate: only `VICTORY_W4_SCHED_RELIEF=1` or `VICTORY_AB` activates handle tracking.
        assert!(!w4_sched_can_activate_from(None, false));
        assert!(!w4_sched_can_activate_from(Some(std::ffi::OsStr::new("0")), false));
        assert!(w4_sched_can_activate_from(Some(std::ffi::OsStr::new("1")), false));
        assert!(w4_sched_can_activate_from(None, true));
    }

    #[test]
    fn w4_sched_relief_reconciles_and_restores_zero_to_one_to_zero() {
        use std::sync::atomic::Ordering::Release;
        use std::sync::{Arc, Barrier, mpsc};
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcess, GetCurrentThread, GetProcessDefaultCpuSets, GetThreadPriority,
            SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL,
        };
        struct TrackGuard;
        impl Drop for TrackGuard {
            fn drop(&mut self) {
                W4_TEST_TRACK.store(false, Release);
            }
        }
        W4_TEST_TRACK.store(true, Release);
        let _track_guard = TrackGuard;

        let (tx, rx) = mpsc::channel();
        let done = Arc::new(Barrier::new(2));
        let d2 = done.clone();
        let worker = std::thread::spawn(move || {
            keep_list_worker("test-w4-list");
            // Stand in for `VICTORY_HELPER_PRIORITY=1` baseline before `0 -> 1`.
            // SAFETY: sets this test thread's priority.
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
            tx.send(duplicate_current_thread().unwrap()).unwrap();
            d2.wait();
        });
        let dup = rx.recv().unwrap();

        let placed_now = PLACED.load(std::sync::atomic::Ordering::Acquire);
        let list_env = std::env::var("VICTORY_LIST_PRIORITY").ok();
        let expected_on =
            list_priority_for_w4(placed_now, true, list_env.as_deref(), helper_priority())
                .unwrap_or(THREAD_PRIORITY_NORMAL);
        let expected_off =
            list_priority_for_w4(placed_now, false, list_env.as_deref(), helper_priority())
                .unwrap_or(THREAD_PRIORITY_NORMAL);

        // Phase 0 -> 1: list worker drops to NORMAL (unless `VICTORY_LIST_PRIORITY` overrides).
        reconcile_w4_sched_relief(true);
        // SAFETY: queries priority on our duplicated live thread handle.
        assert_eq!(unsafe { GetThreadPriority(dup as _) }, expected_on);

        // Phase 1 -> 0: restores stock state cleanly.
        reconcile_w4_sched_relief(false);
        // SAFETY: queries priority on our duplicated live thread handle.
        assert_eq!(unsafe { GetThreadPriority(dup as _) }, expected_off);
        if !placed_now && !SUBMIT_ALONE.load(std::sync::atomic::Ordering::Acquire) {
            let (mut ids, mut count) = ([0u32; 256], 0u32);
            // SAFETY: queries process default CPU sets into stack array.
            assert_ne!(
                unsafe { GetProcessDefaultCpuSets(GetCurrentProcess(), ids.as_mut_ptr(), ids.len() as u32, &mut count) },
                0
            );
            assert_eq!(count, 0, "process default CPU sets cleared on 1 -> 0");
        }

        done.wait();
        worker.join().unwrap();
        // SAFETY: closes the test's own duplicate handle, then prunes exited worker from `LIST_THREADS`.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(dup as _) };
        reconcile_w4_sched_relief(false);
    }

    #[test]
    fn allow_priority_boost_raises_submit_and_preserves_thin_list_workers() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
            THREAD_PRIORITY_HIGHEST, THREAD_PRIORITY_NORMAL,
        };

        // Default-OFF gate (`0` or unset = off; `1` = on).
        assert!(!allow_priority_boost_from(None));
        assert!(!allow_priority_boost_from(Some(std::ffi::OsStr::new("0"))));
        assert!(!allow_priority_boost_from(Some(std::ffi::OsStr::new("false"))));
        assert!(allow_priority_boost_from(Some(std::ffi::OsStr::new("1"))));
        assert!(allow_priority_boost_from(Some(std::ffi::OsStr::new(" 1 "))));

        // When `VICTORY_ALLOW_PRIORITY_BOOST=1` and `VICTORY_SUBMIT_PRIORITY` is unset:
        // `victory-submit` gets `THREAD_PRIORITY_ABOVE_NORMAL` (`+1`), while explicit overrides still win.
        assert_eq!(submit_priority_for(false, None), THREAD_PRIORITY_ABOVE_NORMAL);
        assert_eq!(submit_priority_for(false, Some("0")), THREAD_PRIORITY_NORMAL);
        assert_eq!(submit_priority_for(false, Some("2")), THREAD_PRIORITY_HIGHEST);

        // `victory-list-*` (`THIN`) MUST preserve `VICTORY_HELPER_PRIORITY=1` (`+1`), never demoted to `0`.
        assert_eq!(
            list_priority_for(false, None, Some(THREAD_PRIORITY_ABOVE_NORMAL)),
            Some(THREAD_PRIORITY_ABOVE_NORMAL)
        );
        assert_eq!(
            list_priority_for_w4(false, false, None, Some(THREAD_PRIORITY_ABOVE_NORMAL)),
            Some(THREAD_PRIORITY_ABOVE_NORMAL)
        );

        // Verify thread dynamic priority boost re-enables cleanly on a spawned worker thread.
        let handle = std::thread::spawn(|| {
            // SAFETY: operates only on this dedicated test thread's own handle.
            unsafe {
                let me = GetCurrentThread();
                assert_ne!(SetThreadPriorityBoost(me, 1), 0);
                let mut disabled = 0i32;
                assert_ne!(GetThreadPriorityBoost(me, &mut disabled), 0);
                assert_eq!(disabled, 1);

                let prio = submit_priority_for(false, None);
                assert_ne!(SetThreadPriority(me, prio), 0);
                enable_thread_priority_boost();

                assert_ne!(GetThreadPriorityBoost(me, &mut disabled), 0);
                assert_eq!(disabled, 0, "thread priority boost re-enabled");
                assert_eq!(GetThreadPriority(me), THREAD_PRIORITY_ABOVE_NORMAL);
            }
        });
        assert!(handle.join().is_ok());
    }

    /// Stand-ins for the title's threads beside the cost tests after this one: `VICTORY_TEST_LOAD=<n>` (none
    /// without), each through 4 MB of its own; prints their passes a second and one more thread's time for 256.
    #[test]
    #[ignore]
    fn the_tests_after_this_have_busy_threads_beside_them() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use std::time::{Duration, Instant};
        use windows_sys::Win32::System::Threading::GetCurrentProcessorNumber;
        static RAN_ON: AtomicUsize = AtomicUsize::new(0);
        static PASSES: AtomicU64 = AtomicU64::new(0);
        fn pass(words: &mut [u64], sum: &mut u64) {
            for word in words {
                *word = word.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(*sum);
                *sum ^= *word >> 7;
            }
            std::hint::black_box(*sum);
        }
        let Some(threads) = std::env::var("VICTORY_TEST_LOAD").ok().and_then(|v| v.trim().parse::<usize>().ok()) else { return };
        for t in 0..threads {
            std::thread::spawn(move || {
                let (mut words, mut sum) = (vec![t as u64; 4 << 17], 0u64);
                loop {
                    pass(&mut words, &mut sum);
                    PASSES.fetch_add(1, Ordering::Relaxed);
                    // SAFETY: a plain query.
                    RAN_ON.fetch_or(1 << unsafe { GetCurrentProcessorNumber() }, Ordering::Relaxed);
                }
            });
        }
        std::thread::sleep(Duration::from_millis(250));
        let (began, before) = (Instant::now(), PASSES.load(Ordering::Relaxed));
        std::thread::sleep(Duration::from_secs(1));
        let rate = (PASSES.load(Ordering::Relaxed) - before) as f64 / began.elapsed().as_secs_f64();
        let (mut words, mut sum, began) = (vec![1u64; 4 << 17], 0u64, Instant::now());
        for _ in 0..256 {
            pass(&mut words, &mut sum);
        }
        let one = began.elapsed().as_secs_f64() * 1e3;
        let on = RAN_ON.load(Ordering::Relaxed);
        println!("{threads} busy threads, on logical processors {on:#x}: {rate:.0} passes a second; one more thread: 256 passes in {one:.1} ms");
    }
}
