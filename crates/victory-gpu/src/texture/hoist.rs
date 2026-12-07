//! Uploads of textures picked by index put in the order lists are submitted,
//! not the order they were translated (`VICTORY_THIN_UPLOAD_ORDER`, on unless
//! `0`, with thin lists, `crate::list::thin`).
//!
//! With thin lists our threads translate lists out of the order they are
//! submitted. The texture pass (`crate::draw::State::heap_textures`) takes a
//! slot out of the queue of due slots and may write its descriptor at once,
//! while the upload into the host copy it points at waits for the pass's own
//! list's prelude at submission ([`super::prelude_uploads`]). A list translated
//! after the pass but submitted before the pass's list finds the slot not
//! due, reads it by index, and samples a host copy whose upload has not run
//! yet: a frame of black skin, or a poster with no alpha.
//!
//! So the uploads a texture pass records are also put in a queue here, and
//! each submission first claims what is queued, in front of its own uploads
//! ([`take`]). A pass holds an [`Open`] guard from before it takes slots out of
//! the queue until it ends; [`take`] closes the epoch and waits (at most
//! [`wait_limit`]) for the passes of the closed epoch.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::PreludeUpload;

/// Whether `VICTORY_THIN_UPLOAD_ORDER_V2=1` is asked for (off by default).
pub(crate) fn v2() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_THIN_UPLOAD_ORDER_V2").is_some_and(|v| v == "1"))
}

/// Whether `VICTORY_THIN_UPLOAD_ORDER_V2=1` or `VICTORY_THIN_UPLOAD_ORDER=1`
/// is asked for (both off by default).
fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        v2() || std::env::var_os("VICTORY_THIN_UPLOAD_ORDER").is_some_and(|v| v == "1")
    })
}

/// Whether uploads recorded by texture passes are claimed at the next
/// submission ([`take`]): asked, and lists are thin.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = wanted() && crate::list::thin::on();
        if on {
            tracing::info!(
                v2 = v2(),
                limit_us = wait_limit().as_micros() as u64,
                "thin lists: uploads recorded by texture passes are claimed by the next submission, ahead of its lists \
                 (VICTORY_THIN_UPLOAD_ORDER / VICTORY_THIN_UPLOAD_ORDER_V2)"
            );
        }
        on
    })
}

/// Wait limit when unset at a frame rate of `fps_tenths` (tenths of a frame per
/// second, `0` when not counted yet): `50 ms` floor, two frames on slower runs,
/// capped at `200 ms` (`VICTORY_THIN_UPLOAD_ORDER_V2=1`).
pub(crate) fn wait_limit_for(fps_tenths: u32) -> Duration {
    const FLOOR_US: u64 = 50_000;
    const CAP_US: u64 = 200_000;
    let two_frames = if fps_tenths == 0 {
        0
    } else {
        2 * 10_000_000 / u64::from(fps_tenths)
    };
    Duration::from_micros(two_frames.clamp(FLOOR_US, CAP_US))
}

/// How long a submission waits at most for the texture passes it may depend
/// on (`VICTORY_THIN_UPLOAD_WAIT_US`; when unset, `50_000 us` under V1 or
/// [`wait_limit_for`] `50..200 ms` under `VICTORY_THIN_UPLOAD_ORDER_V2=1`).
pub(crate) fn wait_limit() -> Duration {
    static US: OnceLock<Option<u64>> = OnceLock::new();
    let set = *US.get_or_init(|| {
        std::env::var("VICTORY_THIN_UPLOAD_WAIT_US")
            .ok()
            .and_then(|v| v.trim().parse().ok())
    });
    match set {
        Some(us) => Duration::from_micros(us),
        None if v2() => wait_limit_for(crate::host::METER_FPS_TENTHS.load(Relaxed)),
        None => Duration::from_micros(50_000),
    }
}

thread_local! {
    /// Guards this thread holds: a [`Hoist::take`] / [`Hoist::take_before`] on
    /// it does not wait for itself.
    static HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    /// Pass watermark (`Hoist::opened`) of the innermost [`Open`] guard held on
    /// this thread (`0` when none), tagging items pushed via [`Hoist::push`].
    static OPEN_MARK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A queue of `(mark, item)` entries, legacy two-sided epoch counters (`V1`),
/// and monotonic per-pass watermarks (`VICTORY_THIN_UPLOAD_ORDER_V2=1`).
pub(crate) struct Hoist<T> {
    queue: Mutex<Vec<(u64, T)>>,
    epoch: AtomicU64,
    open: [AtomicU64; 2],
    /// Takes waiting for a counter to reach zero.
    waiting: AtomicU64,
    lock: Mutex<()>,
    closed: Condvar,
    /// Passes opened so far, and the numbers of those still open
    /// ([`Hoist::take_before`]).
    opened: AtomicU64,
    live: Mutex<std::collections::BTreeSet<u64>>,
    ended: Condvar,
}

/// What [`Hoist::take`] or [`Hoist::take_before`] found.
pub(crate) struct Taken<T> {
    pub(crate) items: Vec<T>,
    pub(crate) waited: Duration,
    /// Passes being waited on were still open at the limit.
    pub(crate) timed_out: bool,
}

/// A pass of the current epoch, open until dropped.
pub(crate) struct Open<'a, T> {
    hoist: &'a Hoist<T>,
    side: usize,
    /// Counted in this thread's [`HELD`] (not for [`Hoist::open_detached`]).
    held: bool,
    /// Its number among the passes opened ([`Hoist::opened`]).
    number: u64,
    /// Previous [`OPEN_MARK`] on this thread when `held` is true.
    prev_mark: u64,
}

impl<T> Open<'_, T> {
    #[allow(dead_code)]
    pub(crate) fn number(&self) -> u64 {
        self.number
    }
}

impl<T> Hoist<T> {
    pub(crate) const fn new() -> Self {
        Self {
            queue: Mutex::new(Vec::new()),
            epoch: AtomicU64::new(0),
            open: [AtomicU64::new(0), AtomicU64::new(0)],
            waiting: AtomicU64::new(0),
            lock: Mutex::new(()),
            closed: Condvar::new(),
            opened: AtomicU64::new(0),
            live: Mutex::new(std::collections::BTreeSet::new()),
            ended: Condvar::new(),
        }
    }

    /// How many passes were opened so far: a list that records up to now read
    /// slots only those passes may have taken out ([`Hoist::take_before`]).
    pub(crate) fn opened(&self) -> u64 {
        self.opened.load(SeqCst)
    }

    /// Opens a pass in the current epoch.
    pub(crate) fn open(&self) -> Open<'_, T> {
        self.open_on(true)
    }

    /// As [`Hoist::open`], for a guard that may end on another thread.
    #[allow(dead_code)]
    pub(crate) fn open_detached(&self) -> Open<'_, T> {
        self.open_on(false)
    }

    fn open_on(&self, held: bool) -> Open<'_, T> {
        // Insert into `live` before publishing `opened` so any `take_before`
        // observing `opened >= number` is guaranteed to see `number` in `live`.
        let number = {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            let number = self.opened.load(SeqCst) + 1;
            live.insert(number);
            self.opened.store(number, SeqCst);
            number
        };
        loop {
            let epoch = self.epoch.load(SeqCst);
            let side = (epoch & 1) as usize;
            self.open[side].fetch_add(1, SeqCst);
            if self.epoch.load(SeqCst) == epoch {
                let prev_mark = if held {
                    HELD.set(HELD.get() + 1);
                    OPEN_MARK.replace(number)
                } else {
                    0
                };
                return Open { hoist: self, side, held, number, prev_mark };
            }
            self.close(side);
        }
    }

    fn close(&self, side: usize) {
        if self.open[side].fetch_sub(1, SeqCst) == 1 && self.waiting.load(SeqCst) > 0 {
            let _lock = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            self.closed.notify_all();
        }
    }

    pub(crate) fn push(&self, item: T) {
        let mark = match OPEN_MARK.get() {
            0 => self.opened.load(SeqCst),
            m => m,
        };
        self.push_marked(mark, item);
    }

    pub(crate) fn push_marked(&self, mark: u64, item: T) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).push((mark, item));
    }

    /// Closes the current epoch, waits at most `limit` for its passes to
    /// end, and takes all queued items (`V1`).
    pub(crate) fn take(&self, limit: Duration) -> Taken<T> {
        let started = Instant::now();
        let mut timed_out = false;
        {
            let mut lock = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            let side = (self.epoch.fetch_add(1, SeqCst) & 1) as usize;
            if HELD.get() == 0 {
                self.waiting.fetch_add(1, SeqCst);
                while self.open[side].load(SeqCst) > 0 {
                    let left = limit.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        timed_out = true;
                        break;
                    }
                    lock = self.closed.wait_timeout(lock, left).unwrap_or_else(|e| e.into_inner()).0;
                }
                self.waiting.fetch_sub(1, SeqCst);
            }
        }
        let waited = started.elapsed();
        let items = std::mem::take(&mut *self.queue.lock().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .map(|(_, item)| item)
            .collect();
        Taken { items, waited, timed_out }
    }

    /// Waits at most `limit` for open passes numbered `<= before` to end, and
    /// drains only queued items with `mark <= before`, leaving items from newer
    /// passes (`mark > before`) untouched in the queue (`VICTORY_THIN_UPLOAD_ORDER_V2=1`).
    pub(crate) fn take_before(&self, before: u64, limit: Duration) -> Taken<T> {
        let started = Instant::now();
        let mut timed_out = false;
        let mut waited = Duration::ZERO;
        if HELD.get() == 0 {
            let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
            while live.first().is_some_and(|&n| n <= before) {
                waited = started.elapsed().max(Duration::from_micros(1));
                let left = limit.saturating_sub(started.elapsed());
                if left.is_zero() {
                    timed_out = true;
                    break;
                }
                live = self.ended.wait_timeout(live, left).unwrap_or_else(|e| e.into_inner()).0;
                waited = started.elapsed().max(Duration::from_micros(1));
            }
        }
        let mut items = Vec::new();
        {
            let mut queue = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            let entries = std::mem::take(&mut *queue);
            for (mark, item) in entries {
                if mark <= before {
                    items.push(item);
                } else {
                    queue.push((mark, item));
                }
            }
        }
        Taken { items, waited, timed_out }
    }
}

impl<T> Drop for Open<'_, T> {
    fn drop(&mut self) {
        if self.held {
            HELD.set(HELD.get().saturating_sub(1));
            OPEN_MARK.set(self.prev_mark);
        }
        {
            let mut live = self.hoist.live.lock().unwrap_or_else(|e| e.into_inner());
            live.remove(&self.number);
        }
        self.hoist.ended.notify_all();
        self.hoist.close(self.side);
    }
}

static HOISTED: Hoist<PreludeUpload> = Hoist::new();
static SUBMIT_MARK: AtomicU64 = AtomicU64::new(u64::MAX);

/// Counts since the last five-second line: pushed, claimed by a submission
/// through here, found with nothing to claim, claimed already when their own
/// list came to them, claimed again by their own list (changed since), takes
/// that waited, wait us, longest wait us, timeouts.
static STATS: [AtomicU64; 9] = [const { AtomicU64::new(0) }; 9];

/// Taken by a texture pass before it takes slots out of the due queue, held
/// until it ends.
pub(crate) fn open() -> Open<'static, PreludeUpload> {
    HOISTED.open()
}

/// How many texture passes were opened so far (a list's `upload_mark`).
pub(crate) fn opened() -> u64 {
    HOISTED.opened()
}

/// Sets the per-submission `upload_mark` ceiling for the next [`take`] call.
#[allow(dead_code)]
pub(crate) fn set_submit_mark(before: u64) {
    SUBMIT_MARK.store(before, SeqCst);
}

/// An upload a texture pass recorded on its list.
pub(crate) fn push(upload: PreludeUpload) {
    STATS[0].fetch_add(1, Relaxed);
    HOISTED.push(upload);
}

fn record_taken(taken: Taken<PreludeUpload>) -> Vec<PreludeUpload> {
    let us = taken.waited.as_micros() as u64;
    if us > 0 {
        STATS[5].fetch_add(1, Relaxed);
        STATS[6].fetch_add(us, Relaxed);
        STATS[7].fetch_max(us, Relaxed);
    }
    STATS[8].fetch_add(u64::from(taken.timed_out), Relaxed);
    taken.items
}

/// Claims uploads from passes opened up to `before` (`VICTORY_THIN_UPLOAD_ORDER_V2=1`).
pub(crate) fn take_before(before: u64) -> Vec<PreludeUpload> {
    record_taken(HOISTED.take_before(before, wait_limit()))
}

/// At a submission, before its first list's uploads: the uploads recorded
/// by the passes that may have taken out a slot its lists read.
pub(crate) fn take() -> Vec<PreludeUpload> {
    if v2() {
        let mark = SUBMIT_MARK.swap(u64::MAX, SeqCst);
        let before = if mark == u64::MAX { opened() } else { mark };
        return take_before(before);
    }
    record_taken(HOISTED.take(wait_limit()))
}

/// Of the uploads [`take`] gave, `claimed` were claimed and `idle` had
/// nothing to upload.
pub(crate) fn claimed(claimed: usize, idle: usize) {
    STATS[1].fetch_add(claimed as u64, Relaxed);
    STATS[2].fetch_add(idle as u64, Relaxed);
}

/// An upload claimed through here, come to by its own list: `again` if
/// that claimed it once more.
pub(crate) fn own_list(again: bool) {
    STATS[if again { 4 } else { 3 }].fetch_add(1, Relaxed);
}

/// The five-second line (when on).
pub(crate) fn line() {
    if !on() {
        return;
    }
    let [pushed, moved, idle, skipped, again, waits, wait_us, longest, timeouts] = STATS.each_ref().map(|s| s.swap(0, Relaxed));
    tracing::info!(
        "thin upload order: {pushed} uploads from texture passes queued, {moved} claimed ahead by a submission ({idle} had \
         nothing to upload), {skipped} then skipped by their own list ({again} uploaded again); waited for passes {waits} \
         times, {wait_us} us in all, longest {longest} us, {timeouts} timeouts"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn take_drains_without_waiting() {
        let hoist = Hoist::<u32>::new();
        hoist.push(1);
        hoist.push(2);
        let taken = hoist.take(Duration::from_secs(5));
        assert_eq!(taken.items, vec![1, 2]);
        assert!(!taken.timed_out);
        assert!(taken.waited < Duration::from_secs(1));
        assert!(hoist.take(Duration::ZERO).items.is_empty());
    }

    #[test]
    fn take_waits_for_open_pass() {
        let hoist = Arc::new(Hoist::<u32>::new());
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let pass = {
            let hoist = hoist.clone();
            std::thread::spawn(move || {
                let open = hoist.open();
                opened_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(50));
                hoist.push(7);
                drop(open);
            })
        };
        opened_rx.recv().unwrap();
        let taken = hoist.take(Duration::from_secs(10));
        assert!(!taken.timed_out);
        assert_eq!(taken.items, vec![7]);
        assert!(taken.waited >= Duration::from_millis(30));
        pass.join().unwrap();
    }

    #[test]
    fn take_times_out() {
        let hoist = Arc::new(Hoist::<u32>::new());
        let release = Arc::new(AtomicBool::new(false));
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let pass = {
            let (hoist, release) = (hoist.clone(), release.clone());
            std::thread::spawn(move || {
                let open = hoist.open();
                opened_tx.send(()).unwrap();
                while !release.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                hoist.push(9);
                drop(open);
            })
        };
        opened_rx.recv().unwrap();
        let taken = hoist.take(Duration::from_millis(20));
        assert!(taken.timed_out);
        assert!(taken.items.is_empty());
        assert!(taken.waited >= Duration::from_millis(20));
        release.store(true, SeqCst);
        pass.join().unwrap();
        let taken = hoist.take(Duration::from_secs(5));
        assert_eq!(taken.items, vec![9]);
    }

    #[test]
    fn take_inside_a_pass_does_not_wait_for_itself() {
        let hoist = Hoist::<u32>::new();
        let _open = hoist.open();
        let taken = hoist.take(Duration::from_secs(5));
        assert!(!taken.timed_out);
        assert!(taken.waited < Duration::from_secs(1));
    }

    #[test]
    fn a_detached_pass_is_waited_for_and_ends_elsewhere() {
        let hoist: &'static Hoist<u32> = Box::leak(Box::new(Hoist::new()));
        let open = hoist.open_detached();
        assert_eq!(HELD.get(), 0);
        assert!(hoist.take(Duration::from_millis(10)).timed_out);
        drop(open);
        let open = hoist.open_detached();
        let pass = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            hoist.push(3);
            drop(open);
        });
        let taken = hoist.take(Duration::from_secs(10));
        assert!(!taken.timed_out);
        assert_eq!(taken.items, vec![3]);
        pass.join().unwrap();
        assert_eq!(HELD.get(), 0);
    }

    #[test]
    fn epochs_alternate() {
        let hoist = Arc::new(Hoist::<u32>::new());
        let _ = hoist.take(Duration::ZERO);
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let (end_tx, end_rx) = std::sync::mpsc::channel::<()>();
        let pass = {
            let hoist = hoist.clone();
            std::thread::spawn(move || {
                let open = hoist.open();
                opened_tx.send(()).unwrap();
                end_rx.recv().unwrap();
                drop(open);
            })
        };
        opened_rx.recv().unwrap();
        assert!(hoist.take(Duration::from_millis(10)).timed_out);
        end_tx.send(()).unwrap();
        pass.join().unwrap();
        assert!(!hoist.take(Duration::from_millis(10)).timed_out);
        assert!(!hoist.take(Duration::from_millis(10)).timed_out);
    }

    #[test]
    fn wait_limit_scales_between_floor_and_cap() {
        assert_eq!(wait_limit_for(0), Duration::from_millis(50));
        assert_eq!(wait_limit_for(600), Duration::from_millis(50));
        assert_eq!(wait_limit_for(250), Duration::from_millis(80));
        assert_eq!(wait_limit_for(100), Duration::from_millis(200));
        assert_eq!(wait_limit_for(80), Duration::from_millis(200));
    }

    #[test]
    fn take_before_drains_only_prefix_up_to_upload_mark_and_ignores_newer_open_passes() {
        let hoist = Arc::new(Hoist::<u32>::new());
        let (p1_open_tx, p1_open_rx) = std::sync::mpsc::channel();
        let (p2_ready_tx, p2_ready_rx) = std::sync::mpsc::channel();
        let (p2_done_tx, p2_done_rx) = std::sync::mpsc::channel::<()>();

        let worker = {
            let hoist = hoist.clone();
            std::thread::spawn(move || {
                let g1 = hoist.open();
                assert_eq!(g1.number(), 1);
                p1_open_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(30));
                hoist.push(101);
                drop(g1);

                // Pass 2 opens after `mark = 1`, pushes an item while still open,
                // and stays open until released.
                let g2 = hoist.open();
                assert_eq!(g2.number(), 2);
                hoist.push(202);
                p2_ready_tx.send(()).unwrap();
                p2_done_rx.recv().unwrap();
                hoist.push(203);
                drop(g2);
            })
        };

        p1_open_rx.recv().unwrap();
        let mark = hoist.opened();
        assert_eq!(mark, 1);

        // Wait until Pass 1 finished and Pass 2 is open + already pushed 202.
        p2_ready_rx.recv().unwrap();

        // `take_before(mark)` must NOT wait on live Pass 2 and must leave 202 untouched!
        let taken = hoist.take_before(mark, Duration::from_secs(5));
        assert!(!taken.timed_out);
        assert_eq!(taken.waited, Duration::ZERO);
        assert_eq!(taken.items, vec![101]);

        p2_done_tx.send(()).unwrap();
        worker.join().unwrap();

        let later = hoist.take_before(hoist.opened(), Duration::from_secs(5));
        assert!(!later.timed_out);
        assert_eq!(later.items, vec![202, 203]);
    }

    #[test]
    fn take_before_timeout_is_safe_and_late_push_is_claimed_by_later_mark() {
        let hoist = Arc::new(Hoist::<u32>::new());
        let release = Arc::new(AtomicBool::new(false));
        let (opened_tx, opened_rx) = std::sync::mpsc::channel();
        let pass = {
            let (hoist, release) = (hoist.clone(), release.clone());
            std::thread::spawn(move || {
                let guard = hoist.open();
                opened_tx.send(guard.number()).unwrap();
                while !release.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                hoist.push(77);
                drop(guard);
            })
        };
        let mark = opened_rx.recv().unwrap();
        // Queue a newer pass's item as well to verify timeout still leaves `> mark` untouched.
        hoist.push_marked(mark + 1, 88);

        let first = hoist.take_before(mark, Duration::from_millis(20));
        assert!(first.timed_out);
        assert!(first.items.is_empty());
        assert!(first.waited >= Duration::from_millis(15));

        release.store(true, SeqCst);
        pass.join().unwrap();

        let retry_same_mark = hoist.take_before(mark, Duration::from_secs(5));
        assert!(!retry_same_mark.timed_out);
        assert_eq!(retry_same_mark.items, vec![77]);

        let next_mark = hoist.take_before(mark + 1, Duration::from_secs(5));
        assert!(!next_mark.timed_out);
        assert_eq!(next_mark.items, vec![88]);
    }
}
