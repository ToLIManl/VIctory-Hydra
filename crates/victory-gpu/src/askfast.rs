//! The submitting thread's write-watch asking without the reset
//! (`VICTORY_ASK_FAST=1`, off by default).
//!
//! `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` clears PTE dirty bits and triggers
//! cross-core TLB shootdown IPIs on every call (~70-105 us under load vs ~8.8 us
//! without reset). With `VICTORY_ASK_FAST=1`, the submitting thread calls
//! `GetWriteWatch(0)` (find-only), notes pages in the journal under its asking
//! number, and hands only the dirty page ranges to a background `victory-ask-reset`
//! helper thread that resets them off the critical path.

use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Condvar, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Off,
    On,
    All,
}

pub(crate) fn mode() -> Mode {
    static MODE: std::sync::OnceLock<Mode> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("VICTORY_ASK_FAST").as_deref().map(str::trim) {
            Ok("1") | Ok("on") => Mode::On,
            Ok("2") | Ok("all") => Mode::All,
            _ => Mode::Off,
        };
        if mode != Mode::Off {
            tracing::info!(?mode, "the submitting thread asks the write watch without the reset; a helper resets behind it (VICTORY_ASK_FAST)");
        }
        mode
    })
}

thread_local! {
    static SCOPE: std::cell::RefCell<Option<Vec<(usize, usize)>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) struct Scope(bool);

impl Scope {
    pub(crate) fn begin() -> Scope {
        if mode() == Mode::Off {
            return Scope(false);
        }
        SCOPE.with(|s| *s.borrow_mut() = Some(Vec::new()));
        Scope(true)
    }

    /// Begins a find-only scope for `watch::writes_with` when `VICTORY_ASK_FAST=all`
    /// and no outer scope is already active on this thread.
    pub(crate) fn begin_writes_with() -> Scope {
        if mode() != Mode::All {
            return Scope(false);
        }
        let already = SCOPE.with(|s| s.borrow().is_some());
        if already {
            return Scope(false);
        }
        SCOPE.with(|s| *s.borrow_mut() = Some(Vec::new()));
        Scope(true)
    }

    pub(crate) fn found(self) -> Vec<(usize, usize)> {
        if !self.0 {
            return Vec::new();
        }
        SCOPE.with(|s| s.borrow_mut().take()).unwrap_or_default()
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        if self.0 {
            SCOPE.with(|s| *s.borrow_mut() = None);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum How {
    Reset,
    FindOnly,
}

#[inline]
pub(crate) fn how() -> How {
    if mode() == Mode::Off {
        return How::Reset;
    }
    if SCOPE.with(|s| s.borrow().is_some()) {
        How::FindOnly
    } else {
        How::Reset
    }
}

pub(crate) fn found_at(first: usize, last: usize) {
    SCOPE.with(|s| {
        if let Some(found) = s.borrow_mut().as_mut() {
            found.push((first, last));
        }
    });
}

static PENDING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());
pub(crate) const MOST: usize = 1 << 15;

pub(crate) fn queue(ranges: Vec<(usize, usize)>, reset: fn(Vec<(usize, usize)>)) -> Result<(), Vec<(usize, usize)>> {
    if ranges.is_empty() {
        return Ok(());
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new().name("victory-ask-reset".into()).spawn(move || {
            crate::cores::keep_on_fast_cores("victory-ask-reset");
            loop {
                let batch = {
                    let mut pending = PENDING.0.lock().unwrap_or_else(|e| e.into_inner());
                    while pending.is_empty() {
                        pending = PENDING.1.wait(pending).unwrap_or_else(|e| e.into_inner());
                    }
                    std::mem::take(&mut *pending)
                };
                let began = std::time::Instant::now();
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reset(batch)));
                STATS[HELPER_ROUNDS].fetch_add(1, Relaxed);
                STATS[HELPER_NS].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
            }
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "the write-watch resetter could not be started: the submitting thread resets itself");
        }
    });
    let mut pending = PENDING.0.lock().unwrap_or_else(|e| e.into_inner());
    if pending.len() + ranges.len() > MOST {
        return Err(ranges);
    }
    STATS[QUEUED].fetch_add(ranges.len() as u64, Relaxed);
    pending.extend(ranges);
    drop(pending);
    PENDING.1.notify_one();
    Ok(())
}

/// Joins overlapping or adjacent 64 KiB page ranges (keeping non-overlapping
/// ranges separate so we never cross distinct OS reservations).
pub(crate) fn group(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize, Vec<(usize, usize)>)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    ranges.dedup();
    let mut out: Vec<(usize, usize, Vec<(usize, usize)>)> = Vec::new();
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a < last.1 => {
                last.1 = last.1.max(b);
                last.2.push((a, b));
            }
            _ => out.push((a, b, vec![(a, b)])),
        }
    }
    out
}

pub(crate) static STATS: [AtomicU64; 10] = [const { AtomicU64::new(0) }; 10];
pub(crate) const FIND_CALLS: usize = 0;
pub(crate) const FIND_NS: usize = 1;
pub(crate) const RESET_CALLS: usize = 2;
pub(crate) const RESET_NS: usize = 3;
pub(crate) const HELPER_ROUNDS: usize = 4;
pub(crate) const HELPER_NS: usize = 5;
pub(crate) const HELPER_CALLS: usize = 6;
pub(crate) const HELPER_FOUND: usize = 7;
pub(crate) const QUEUED: usize = 8;
pub(crate) const INLINE: usize = 9;

pub(crate) fn note_call(find_only: bool, ns: u64) {
    if find_only {
        STATS[FIND_CALLS].fetch_add(1, Relaxed);
        STATS[FIND_NS].fetch_add(ns, Relaxed);
    } else {
        STATS[RESET_CALLS].fetch_add(1, Relaxed);
        STATS[RESET_NS].fetch_add(ns, Relaxed);
    }
}

pub(crate) fn line(frames: f64) {
    if mode() == Mode::Off || frames <= 0.0 {
        return;
    }
    let s: [f64; 10] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed) as f64);
    tracing::info!(
        "ask-fast per frame (VICTORY_ASK_FAST=1): {:.1} find-only calls ({:.2} ms), {:.1} resetting calls ({:.2} ms); \
         helper: {:.1} rounds, {:.1} calls ({:.2} ms), {:.0} pages reset, {:.1} queued, {:.1} inline",
        s[FIND_CALLS] / frames,
        s[FIND_NS] / 1e6 / frames,
        s[RESET_CALLS] / frames,
        s[RESET_NS] / 1e6 / frames,
        s[HELPER_ROUNDS] / frames,
        s[HELPER_CALLS] / frames,
        s[HELPER_NS] / 1e6 / frames,
        s[HELPER_FOUND] / frames,
        s[QUEUED] / frames,
        s[INLINE] / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_merges_overlapping_only() {
        let g = group(vec![(10, 14), (12, 16), (20, 22), (10, 14)]);
        let spans: Vec<(usize, usize)> = g.iter().map(|&(a, b, _)| (a, b)).collect();
        assert_eq!(spans, vec![(10, 16), (20, 22)]);
        assert_eq!(g[0].2, vec![(10, 14), (12, 16)]);
    }
}
