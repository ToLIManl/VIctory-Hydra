//! Host objects made, counted by who asked: one line beside the frame line,
//! in every build.
//!
//! On Microsoft's runtime a committed buffer, a heap, a command allocator
//! or a command list made on its own is an allocation of the graphics
//! kernel's: mapped into the card's address space when made and taken out
//! when freed, each with paging work on the card, and NVIDIA's driver then
//! has every queue of the device wait on one fence at a later submission
//! (kernel traces of two runs: 230 allocations a second, 580
//! paging operations, each queue told to wait eight times a frame). Under
//! vkd3d-proton they are pieces of larger Vulkan allocations and cost
//! nothing there. So what a frame makes is said by its maker, to be kept
//! and used again instead.

use std::collections::HashMap;
use std::panic::Location;
use std::sync::Mutex;

type Site = (&'static str, &'static Location<'static>);

static MADE: Mutex<Option<HashMap<Site, (u64, u64)>>> = Mutex::new(None);

/// Counts from S1 placed buffer heaps (`heaps.rs`):
/// `[placed, given, lost, heaps, released]`.
fn heaps_counts() -> [u64; 5] {
    crate::heaps::counts()
}

/// One host object of kind `what`, `bytes` long, was made for the caller of
/// the function this is called in (which is `#[track_caller]`).
#[track_caller]
pub(crate) fn at(what: &'static str, bytes: u64) {
    record(what, Location::caller(), bytes);
}

fn record(what: &'static str, loc: &'static Location<'static>, bytes: u64) {
    crate::panel_stats::add_made_allocs(1);
    let site = (what, loc);
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let entry = made.get_or_insert_with(HashMap::new).entry(site).or_default();
    entry.0 += 1;
    entry.1 += bytes;
}

/// Takes and clears all accumulated allocation sites since the last call,
/// returning them sorted descending by object count.
fn take_sorted() -> Vec<(Site, (u64, u64))> {
    let made = MADE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let mut sites: Vec<(Site, (u64, u64))> = made.into_iter().collect();
    sites.sort_by_key(|&(_, (n, _))| std::cmp::Reverse(n));
    sites
}

fn format_line(sites: &[(Site, (u64, u64))], frames: f64, heaps: [u64; 5]) -> String {
    let frames = frames.max(1.0);
    let all: u64 = sites.iter().map(|s| s.1.0).sum();
    let bytes: u64 = sites.iter().map(|s| s.1.1).sum();
    let short = |l: &Location| {
        let file = l.file().rsplit(['/', '\\']).next().unwrap_or("?").to_owned();
        format!("{file}:{}", l.line())
    };
    let said: Vec<String> = sites
        .iter()
        .take(16)
        .map(|((what, at), (n, b))| {
            format!(
                "{what} at {} {:.2} ({:.0} KiB each)",
                short(at),
                *n as f64 / frames,
                *b as f64 / (*n).max(1) as f64 / 1024.0
            )
        })
        .collect();
    let [placed, given, lost, heaps_count, released] = heaps;
    format!(
        "host objects made a frame: {:.1} ({:.2} MB) at {} places: {}; buffers placed in heaps of ours since the start: \
         {placed} ({given} given back, {lost} whose piece is lost), in {heaps_count} heaps ({released} released since the start)",
        all as f64 / frames,
        bytes as f64 / frames / 1e6,
        sites.len(),
        said.join(", ")
    )
}

/// Says what was made since the last line, per frame, most made first.
/// Logs at `info!` when `VICTORY_LS_MADE=1`, else `debug!` (zero behavior change).
pub(crate) fn log(frames: f64) {
    let sites = take_sorted();
    let line = format_line(&sites, frames, heaps_counts());
    if victory_core::larp_bus::ls_made_on() {
        tracing::info!("{line}");
    } else {
        tracing::debug!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn fake_alloc(what: &'static str, bytes: u64) {
        at(what, bytes);
    }

    #[test]
    fn made_aggregates_sorts_formats_and_resets() {
        // Clear any leftover counts from other parallel unit tests first,
        // then serialize our test's assertions via a dedicated local map check
        // plus a round-trip through the global `MADE` table.
        static TEST_LOCK: Mutex<()> = Mutex::new(());
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_sorted();

        for _ in 0..5 {
            fake_alloc("upload buffer", 64 * 1024);
        }
        for _ in 0..2 {
            fake_alloc("card buffer", 1024 * 1024);
        }
        fake_alloc("host list", 0);

        let sites = take_sorted();
        assert_eq!(sites.len(), 3);
        assert_eq!(sites[0].0.0, "upload buffer");
        assert_eq!(sites[0].1, (5, 5 * 64 * 1024));
        assert_eq!(sites[1].0.0, "card buffer");
        assert_eq!(sites[1].1, (2, 2 * 1024 * 1024));
        assert_eq!(sites[2].0.0, "host list");
        assert_eq!(sites[2].1, (1, 0));

        let line = format_line(&sites, 10.0, [0; 5]);
        assert!(line.contains("host objects made a frame: 0.8"));
        assert!(line.contains("at 3 places:"));
        assert!(line.contains("upload buffer at made.rs:"));
        assert!(line.contains("card buffer at made.rs:"));
        assert!(line.contains("host list at made.rs:"));

        // Second take must be empty (reset verified).
        let after = take_sorted();
        assert!(after.is_empty());
    }
}
