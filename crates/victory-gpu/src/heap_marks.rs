//! The heaps' records asked for at the title's submit
//! (`VICTORY_HEAP_SYNC_AT_SUBMIT=1`, off by default).
//!
//! Ported from Belobug/VIctory-Belobug-AMD 673be0e and a609a2f (renderer
//! port 7, its heaps' records part; there under `VICTORY_PORT_JOURNAL` with
//! the journal in parts, which is not taken here). There the submitting lane
//! waited 4.5-5.2 ms a frame for the heaps' records, and port 7 took 2.4 ms
//! off the lane. Here it waited 2.7-5.8 ms a frame (release run 233354).
//!
//! A round of the heap-sync thread (`crate::descriptor::sync_heaps`) is asked
//! for when the title submits ([`round_after`]), so it runs while the
//! submission waits in the line (12-15 submissions a frame are in it when one
//! is added), and the submitting thread waits for that round, or for a later
//! one if (a) a wait of its queue that was met in memory went since (the
//! queue's floor, `queue/behind.rs` `State::floors`) or (b) a step of ours
//! wrote, or may have written, a heap's title memory while preparing an
//! earlier submission ([`prep_wrote`]). A submission that waited for flights
//! to land begins a round of its own after the wait (`crate::host`).
//!
//! Why a submission's records are what they were: a round reads the title's
//! records as they are when it runs. The records a submission's lists use are
//! written by the title before its submit call, or, for a part behind a wait
//! for a memory value or a fence, before that wait is met. A round asked for
//! at the submit call (or, behind a wait, the first round to begin after the
//! line saw the wait met) begins after those writes: it sees all of them, as
//! the round begun at the preparing did. What changes: a record the title
//! writes for a submission after submitting it is left to a later round (the
//! console's card could miss it as well).

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Whether the switch is on.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_SYNC_AT_SUBMIT"))
}

/// With rounds `asked` asked for and `done` done (one runs at a time, in
/// order; round `k` begins only once `k - 1` is done and `k` has been asked
/// for): the number of a round that begins after now, and whether it has to
/// be asked for (it is `asked + 1` then). A round asked for and not begun
/// yet (`asked >= done + 2`: the one before it is not done) begins after
/// now; with `asked == done + 1` round `asked` may be running already.
pub(crate) fn round_after(asked: u64, done: u64) -> (u64, bool) {
    if asked >= done + 2 { (asked, false) } else { (asked + 1, true) }
}

#[inline]
fn w4_prep_coherency() -> bool {
    crate::asked_for!("VICTORY_W4_PREP_COHERENCY") && !crate::host::upcheck::on()
}

#[inline]
fn w4_coherency_verify() -> bool {
    crate::asked_for!("VICTORY_W4_COHERENCY_VERIFY")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkOutcome {
    Explicit,
    NoMark,
    ReusedPostRun,
}

/// Per-thread state on `victory-submit` (`crate::queue::behind`):
/// - `mark`: active mark for the current `Job::Run` / `Job::Joined` (`0` outside a marked run).
/// - `last_run_mark`: highest non-zero mark set by a `Job::Run` / `Job::Joined` on this lane
///   thread during the current `VICTORY_W4_PREP_COHERENCY=1` phase (`0` on non-lane threads, at
///   startup before the first marked run, or right after any `0 -> 1` / `1 -> 0` live toggle).
/// - `was_coherency_on`: last observed `VICTORY_W4_PREP_COHERENCY` value on this thread.
///
/// Why reusing `last_run_mark.max(PREP_FLOOR)` on an unmarked `victory-submit` submission is
/// sound: `queue::behind` sets `mark > 0` before every `Job::Run` / `Job::Joined` and clears it to
/// `0` after `Job::go`. The only unmarked `late` submission on `victory-submit` is `Job::Present`
/// (`Host::present_planes` -> `Host::execute_own`, `publish = false`), which runs our internal
/// present-composite list after `wait_sent()` has already drained all prior published title
/// submissions (and their `SyncedHeaps` rounds up to `last_run_mark`). Reusing
/// `last_run_mark.max(PREP_FLOOR)` avoids launching and synchronously waiting 3.6-9.3 ms on a
/// redundant `sync_heaps` round at every Present while still honouring `PREP_FLOOR` and
/// `waited_for_flights`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LaneMarkState {
    mark: u64,
    last_run_mark: u64,
    was_coherency_on: bool,
}

impl LaneMarkState {
    #[inline]
    fn sync_switch(&mut self, coherency_on: bool) {
        if self.was_coherency_on != coherency_on {
            // Conservatively drop cached state across both 0 -> 1 and 1 -> 0 live transitions:
            // after 0 -> 1, any unmarked submission before the next marked `Job::Run` asks a
            // fresh round (`NoMark`), and after 1 -> 0 stock behaviour resumes immediately.
            self.last_run_mark = 0;
            self.was_coherency_on = coherency_on;
        }
    }

    #[inline]
    fn set(&mut self, mark: u64, coherency_on: bool) {
        self.sync_switch(coherency_on);
        self.mark = mark;
        if coherency_on && mark != 0 {
            self.last_run_mark = self.last_run_mark.max(mark);
        }
    }

    #[inline]
    fn resolve(&mut self, prep_floor: u64, coherency_on: bool) -> (u64, MarkOutcome) {
        self.sync_switch(coherency_on);
        if self.mark != 0 {
            return (self.mark.max(prep_floor), MarkOutcome::Explicit);
        }
        if coherency_on && self.last_run_mark != 0 {
            return (self.last_run_mark.max(prep_floor), MarkOutcome::ReusedPostRun);
        }
        (0, MarkOutcome::NoMark)
    }
}

#[inline]
fn verify_reused_mark_ok(reused: u64, last_run_mark: u64, prep_floor: u64, next_round_mark: u64) -> bool {
    reused != 0
        && last_run_mark != 0
        && reused >= last_run_mark
        && reused >= prep_floor
        && next_round_mark > 1
        && reused <= next_round_mark
}

thread_local! {
    /// On the submitting thread: the current submission's mark and the last
    /// marked run's round under `VICTORY_W4_PREP_COHERENCY=1`.
    static LANE_MARK: std::cell::Cell<LaneMarkState> = const {
        std::cell::Cell::new(LaneMarkState {
            mark: 0,
            last_run_mark: 0,
            was_coherency_on: false,
        })
    };
}

/// The line is about to do a submission that needs round `mark`.
pub(crate) fn set_mark(mark: u64) {
    let coherency_on = w4_prep_coherency();
    LANE_MARK.with(|cell| {
        let mut state = cell.get();
        state.set(mark, coherency_on);
        cell.set(state);
    });
}

/// The round every submission prepared from now on needs at least: one that
/// began after a step of a submission being prepared wrote, or may have
/// written, title memory of a heap of descriptors ([`prep_wrote`]).
static PREP_FLOOR: AtomicU64 = AtomicU64::new(0);

/// A step of the submission being prepared wrote, or may have written, title
/// memory of a heap of descriptors: every submission prepared after it waits
/// for a round begun after now.
pub(crate) fn prep_wrote() {
    PREP_FLOOR.fetch_max(crate::descriptor::round_mark(), Relaxed);
    STATS[PREP_WRITES].fetch_add(1, Relaxed);
}

/// The round the submission about to be prepared needs (its mark, at least
/// [`PREP_FLOOR`]); 0 if none is known (or the switch is off).
pub(crate) fn needed() -> u64 {
    if !on() {
        return 0;
    }
    let coherency_on = w4_prep_coherency();
    let floor = PREP_FLOOR.load(Relaxed);
    let (resolved, outcome, last_run) = LANE_MARK.with(|cell| {
        let mut state = cell.get();
        let (resolved, outcome) = state.resolve(floor, coherency_on);
        cell.set(state);
        (resolved, outcome, state.last_run_mark)
    });
    match outcome {
        MarkOutcome::Explicit => resolved,
        MarkOutcome::NoMark => {
            STATS[NO_MARK].fetch_add(1, Relaxed);
            0
        }
        MarkOutcome::ReusedPostRun => {
            W4_STATS[W4_REUSED_POST_RUN].fetch_add(1, Relaxed);
            if w4_coherency_verify() {
                W4_STATS[W4_VERIFY_CHECKS].fetch_add(1, Relaxed);
                let next_round = crate::descriptor::round_mark();
                if !verify_reused_mark_ok(resolved, last_run, floor, next_round) {
                    let mismatches = W4_STATS[W4_VERIFY_MISMATCHES].fetch_add(1, Relaxed) + 1;
                    tracing::warn!(
                        resolved,
                        last_run,
                        floor,
                        next_round,
                        mismatches,
                        "VICTORY_W4_COHERENCY_VERIFY: heap_marks post-run mark failed audit; falling back to fresh round"
                    );
                    STATS[NO_MARK].fetch_add(1, Relaxed);
                    return 0;
                }
            }
            resolved
        }
    }
}

/// Since the last frame line: rounds asked for at a submit; submissions
/// that found their round asked earlier; preparings that wrote a heap's
/// memory (or may have); nanoseconds the submitting thread waited for the
/// heaps' records, and how many times; preparings with no mark; those whose
/// round had to be asked for at the preparing.
pub(crate) static STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];
pub(crate) const ROUNDS_ASKED: usize = 0;
pub(crate) const EARLY_ROUNDS: usize = 1;
const PREP_WRITES: usize = 2;
const HEAPS_NS: usize = 3;
const HEAPS: usize = 4;
const NO_MARK: usize = 5;
pub(crate) const LATE_ROUNDS: usize = 6;

static W4_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
const W4_REUSED_POST_RUN: usize = 0;
const W4_VERIFY_CHECKS: usize = 1;
const W4_VERIFY_MISMATCHES: usize = 2;

/// The submitting thread waited `ns` for the heaps' records.
pub(crate) fn heaps_waited(ns: u64) {
    STATS[HEAPS_NS].fetch_add(ns, Relaxed);
    STATS[HEAPS].fetch_add(1, Relaxed);
}

/// The frame line's, per frame.
pub(crate) fn line(frames: f64) {
    let s: [f64; 7] = std::array::from_fn(|i| STATS[i].swap(0, Relaxed) as f64);
    let w4_reused = W4_STATS[W4_REUSED_POST_RUN].swap(0, Relaxed) as f64;
    let w4_checks = W4_STATS[W4_VERIFY_CHECKS].swap(0, Relaxed) as f64;
    let w4_mismatches = W4_STATS[W4_VERIFY_MISMATCHES].load(Relaxed);
    if !on() {
        return;
    }
    let f = frames.max(1.0);
    tracing::info!(
        "the heaps' records asked for at the title's submit, per frame (VICTORY_HEAP_SYNC_AT_SUBMIT=1): the submitting thread \
         waited {:.2} ms in {:.1} preparings; {:.1} rounds asked for at a submit, {:.1} preparings found theirs asked earlier, \
         {:.1} asked it at the preparing, {:.1} had no mark; {:.1} preparings wrote a heap's memory",
        s[HEAPS_NS] / 1e6 / f,
        s[HEAPS] / f,
        s[ROUNDS_ASKED] / f,
        s[EARLY_ROUNDS] / f,
        s[LATE_ROUNDS] / f,
        s[NO_MARK] / f,
        s[PREP_WRITES] / f,
    );
    if w4_prep_coherency() || w4_coherency_verify() || w4_reused > 0.0 || w4_checks > 0.0 {
        tracing::info!(
            "the heaps' records post-run coherency fast-path, per frame (VICTORY_W4_PREP_COHERENCY): {:.1} unmarked present \
             preparings reused settled lane mark, {:.1} audit checks, {} total audit mismatches",
            w4_reused / f,
            w4_checks / f,
            w4_mismatches,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A round asked for and not begun is one that begins after now; one
    /// that may be running is not.
    #[test]
    fn a_round_is_one_that_begins_after_now() {
        // Nothing asked: ask for round 1.
        assert_eq!(round_after(0, 0), (1, true));
        // Round 3 asked for, 2 done: 3 may be running, ask for 4.
        assert_eq!(round_after(3, 2), (4, true));
        // Rounds up to 5 asked for, 2 done: 3 runs or waits, 5 cannot have
        // begun.
        assert_eq!(round_after(5, 2), (5, false));
        assert_eq!(round_after(4, 2), (4, false));
        // Everything done: ask anew.
        assert_eq!(round_after(7, 7), (8, true));
    }

    /// A simulation of the rounds' thread: whatever the times of asking,
    /// the round a caller is given begins after its call.
    #[test]
    fn the_round_given_begins_after_the_call() {
        let (mut asked, mut done) = (0u64, 0u64);
        // When each round began (in calls), and each caller's (call, round).
        let mut began: std::collections::HashMap<u64, u64> = Default::default();
        let mut given: Vec<(u64, u64)> = Vec::new();
        let mut running: Option<u64> = None;
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for call in 1..5000u64 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            match seed % 3 {
                0 => {
                    let (round, ask) = round_after(asked, done);
                    if ask {
                        asked += 1;
                    }
                    given.push((call, round));
                }
                1 => {
                    if let Some(r) = running.take() {
                        done = r;
                    }
                }
                _ => {
                    if running.is_none() && asked > done {
                        running = Some(done + 1);
                        began.insert(done + 1, call);
                    }
                }
            }
        }
        for (call, round) in given {
            if let Some(&at) = began.get(&round) {
                assert!(at > call, "round {round} began at {at}, before the call at {call}");
            }
        }
    }

    #[test]
    fn post_run_unmarked_submission_reuses_last_mark_only_when_coherency_is_on() {
        let mut off = LaneMarkState::default();
        off.set(42, false);
        assert_eq!(off.resolve(10, false), (42, MarkOutcome::Explicit));
        off.set(0, false);
        assert_eq!(off.resolve(10, false), (0, MarkOutcome::NoMark));

        let mut on = LaneMarkState::default();
        // Non-lane thread or startup before the first marked run: must ask a fresh round (0).
        assert_eq!(on.resolve(0, true), (0, MarkOutcome::NoMark));
        on.set(0, true);
        assert_eq!(on.resolve(5, true), (0, MarkOutcome::NoMark));

        // Normal `Job::Run` with mark 42 followed by `set_mark(0)` and `Job::Present` (`execute_own`).
        on.set(42, true);
        assert_eq!(on.resolve(10, true), (42, MarkOutcome::Explicit));
        on.set(0, true);
        assert_eq!(on.resolve(10, true), (42, MarkOutcome::ReusedPostRun));
        // If `prep_wrote` raised `PREP_FLOOR` above `last_run_mark`, the reused mark advances to the floor.
        assert_eq!(on.resolve(55, true), (55, MarkOutcome::ReusedPostRun));
    }

    #[test]
    fn live_toggle_zero_one_zero_discards_cached_mark_at_both_boundaries() {
        let mut state = LaneMarkState::default();
        // Phase 0 (OFF): runs with mark 30, then clears to 0.
        state.set(30, false);
        assert_eq!(state.resolve(0, false), (30, MarkOutcome::Explicit));
        state.set(0, false);
        assert_eq!(state.resolve(0, false), (0, MarkOutcome::NoMark));

        // Transition 0 -> 1 before any marked `Job::Run`: conservatively asks a fresh round (0).
        assert_eq!(state.resolve(0, true), (0, MarkOutcome::NoMark));

        // First marked `Job::Run` in ON phase establishes ground truth (mark 35).
        state.set(35, true);
        assert_eq!(state.resolve(0, true), (35, MarkOutcome::Explicit));
        state.set(0, true);
        assert_eq!(state.resolve(0, true), (35, MarkOutcome::ReusedPostRun));

        // Transition 1 -> 0: immediately drops `last_run_mark` and returns `NoMark`.
        assert_eq!(state.resolve(0, false), (0, MarkOutcome::NoMark));

        // Transition 0 -> 1 again: still `NoMark` until a new marked `Job::Run` in the new ON phase.
        assert_eq!(state.resolve(0, true), (0, MarkOutcome::NoMark));
        state.set(40, true);
        state.set(0, true);
        assert_eq!(state.resolve(0, true), (40, MarkOutcome::ReusedPostRun));
    }

    #[test]
    fn audit_verification_accepts_valid_marks_and_flags_stale_or_unstarted_rounds() {
        assert!(verify_reused_mark_ok(42, 42, 10, 43));
        assert!(verify_reused_mark_ok(55, 42, 55, 55));
        // Unstarted heap-sync thread (`round_mark` == 0 or 1) must fail verification.
        assert!(!verify_reused_mark_ok(42, 42, 0, 0));
        assert!(!verify_reused_mark_ok(42, 42, 0, 1));
        // Zero or below `last_run_mark` / `prep_floor` / above `next_round_mark` must fail.
        assert!(!verify_reused_mark_ok(0, 42, 0, 43));
        assert!(!verify_reused_mark_ok(41, 42, 0, 43));
        assert!(!verify_reused_mark_ok(42, 42, 50, 51));
        assert!(!verify_reused_mark_ok(44, 42, 0, 43));
    }
}
