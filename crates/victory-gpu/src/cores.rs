//! Which processors our own threads run on, where a processor has two kinds
//! of cores. `cpu_sets` and `keep_on_fast_cores` are fxceless/victory-fork's
//! (`framelog.rs`, commit 0b0074e0, GPL-3.0-or-later, as this).

/// The system's processor sets of group 0: each one's id, physical core index,
/// and efficiency class (higher is faster).
fn cpu_sets() -> Vec<(u32, u8, u8)> {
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
            sets.push((set.Id, set.CoreIndex, set.EfficiencyClass));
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

/// Dedicated core plan: one primary logical thread on an exclusive physical core
/// for `victory-submit` (keeping its SMT sibling free), and the remaining fast
/// sets for every other worker thread.
struct CorePlan {
    submit_id: Option<u32>,
    submit_core: Option<u8>,
    other_fast: Vec<u32>,
    total: usize,
}

fn plan_cores(sets: &[(u32, u8, u8)], isolate_submit: bool) -> CorePlan {
    let total = sets.len();
    let best = sets.iter().map(|c| c.2).max().unwrap_or(0);
    let best_sets: Vec<(u32, u8)> = sets.iter().filter(|c| c.2 == best).map(|c| (c.0, c.1)).collect();
    let mut cores: Vec<u8> = best_sets.iter().map(|c| c.1).collect();
    cores.sort_unstable();
    cores.dedup();
    if isolate_submit && cores.len() >= 8 {
        // Only dedicate an exclusive physical core (2 SMT threads) to `victory-submit`
        // on 8+ physical core CPUs; on 6-core CPUs (e.g. Ryzen 5 5600X) removing an
        // entire core from the 17+ worker threads (`victory-list`, `victory-wide`,
        // `victory-land`) starves translation and slows `prepare` by ~15-20 ms.
        let chosen_core = cores[1];
        let submit_id = best_sets.iter().find(|&&(_, core)| core == chosen_core).map(|&(id, _)| id);
        let other_fast: Vec<u32> = best_sets
            .iter()
            .filter(|&&(_, core)| core != chosen_core)
            .map(|&(id, _)| id)
            .collect();
        return CorePlan {
            submit_id,
            submit_core: Some(chosen_core),
            other_fast,
            total,
        };
    }
    let flat: Vec<(u32, u8)> = sets.iter().map(|&(id, _, eff)| (id, eff)).collect();
    CorePlan {
        submit_id: None,
        submit_core: None,
        other_fast: fast_of(&flat),
        total,
    }
}

/// Whether `victory-submit` gets its own physical core with its SMT sibling
/// kept free of our worker threads (`VICTORY_SUBMIT_CORE`, on unless `0`).
fn submit_core_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SUBMIT_CORE").is_none_or(|v| v != "0"))
}

fn cached_plan() -> &'static CorePlan {
    static PLAN: std::sync::OnceLock<CorePlan> = std::sync::OnceLock::new();
    PLAN.get_or_init(|| {
        let sets = cpu_sets();
        plan_cores(&sets, submit_core_on())
    })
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

/// Pins the single-threaded submission critical path (`victory-submit`) to one
/// exclusive physical core (leaving its SMT sibling free of our workers) on
/// CPUs with >= 4 physical cores, falling back to [`keep_on_fast_cores`].
pub(crate) fn keep_submit_core(what: &str) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    if stage() == 0 {
        return;
    }
    let plan = cached_plan();
    if let Some(id) = plan.submit_id {
        let ids = [id];
        // SAFETY: our own thread and a valid system CpuSet ID.
        let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), ids.as_ptr(), 1) };
        if ok == 0 {
            tracing::warn!(what, id, error = %std::io::Error::last_os_error(), "could not pin thread to dedicated submit core");
        } else {
            tracing::info!(
                what,
                cpu_set_id = id,
                core_index = plan.submit_core.unwrap_or(0),
                other_fast = plan.other_fast.len(),
                of = plan.total,
                "the submit thread is pinned to an exclusive physical core (VICTORY_SUBMIT_CORE=0: off)"
            );
        }
        return;
    }
    keep_on_fast_cores(what);
}

/// Asks the system to run the calling thread, which a frame waits for, on
/// the fast cores only, where the processor has two kinds. That fork's submit
/// thread was found on a slow one in 1,529 looks of 24,021. (A selection of
/// processors is a preference the scheduler keeps unless nothing of it is
/// free.) The title's threads are not asked for.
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

fn ask(what: &str, from: u32) {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadSelectedCpuSets};
    let plan = cached_plan();
    // When `victory-submit` owns a dedicated physical core, keep even stage-3
    // background workers off that core and its SMT sibling.
    let isolate_all = plan.submit_id.is_some() && stage() >= 1;
    if !isolate_all && stage() < from {
        return;
    }
    if plan.other_fast.is_empty() {
        return;
    }
    // SAFETY: our own thread and a list of the system's own set ids.
    let ok = unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), plan.other_fast.as_ptr(), plan.other_fast.len() as u32) };
    if ok == 0 {
        tracing::warn!(what, error = %std::io::Error::last_os_error(), "the thread could not be kept on the fast cores");
    } else {
        tracing::info!(what, fast = plan.other_fast.len(), of = plan.total, "the thread is kept on the fast cores (VICTORY_FAST_CORES=0: not)");
    }
}

/// Whether the threads the submitting thread waits for run at its priority
/// (`VICTORY_HELPER_PRIORITY`, on unless `0`; `VICTORY_AB` can flip it while
/// the title runs): above normal, ahead of the title's threads and of the
/// threads that translate lists. They are the threads that spread its work
/// (`shadow::wide`, the pools of `land`), the one that makes the heaps'
/// records and the one that passes over the heap's views beside the lists.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fast_cores_are_those_of_the_best_class_if_there_is_a_worse_one() {
        assert_eq!(fast_of(&[(256, 1), (257, 1), (258, 0)]), [256, 257]);
        assert!(fast_of(&[(256, 0), (257, 0)]).is_empty());
        assert!(fast_of(&[]).is_empty());
        assert!(!cpu_sets().is_empty());
        std::thread::spawn(|| keep_on_fast_cores("test")).join().unwrap();
    }

    #[test]
    fn homogeneous_smt_isolates_submit_core_and_excludes_its_sibling() {
        // 6-core / 12-thread CPU: do NOT isolate (starves worker pools on 6 cores).
        let six_core: Vec<(u32, u8, u8)> = (0..12u32).map(|i| (256 + i, (i / 2) as u8, 0)).collect();
        let plan6 = plan_cores(&six_core, true);
        assert_eq!(plan6.submit_id, None);
        assert!(plan6.other_fast.is_empty());

        // 8-core / 16-thread homogeneous Ryzen (EfficiencyClass = 0 everywhere).
        let sets: Vec<(u32, u8, u8)> = (0..16u32).map(|i| (256 + i, (i / 2) as u8, 0)).collect();
        let plan = plan_cores(&sets, true);
        // Core 1 owns sets 258 (primary) and 259 (SMT sibling): submit gets 258, others get neither.
        assert_eq!(plan.submit_id, Some(258));
        assert_eq!(plan.submit_core, Some(1));
        assert_eq!(plan.other_fast.len(), 14);
        assert!(!plan.other_fast.contains(&258));
        assert!(!plan.other_fast.contains(&259));
        let off = plan_cores(&sets, false);
        assert_eq!(off.submit_id, None);
        assert!(off.other_fast.is_empty());
    }
}
