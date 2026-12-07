//! The title's views of its physical pages, as the runtime maps them
//! (`victory-hle` xmem: each allocation of physical pages a section, each
//! mapping a view of consecutive pages of it): which title memory views
//! show now ([`shown`], what makes it readable in place), and which other
//! addresses show the same bytes ([`aliases_of_block`], for the write
//! guards).
//!
//! Ported from `Larp/larp-main/crates/larp-gpu/src/titleviews.rs` (v1.2.0).
//! Kept synchronized with `crate::inplace::{title_memory_view, views_gone}`
//! so both `VICTORY_INPLACE` and larp-source modules share one source of truth.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

struct Views {
    /// By address: bytes, the section's handle, the offset in it.
    views: BTreeMap<usize, (usize, usize, u64)>,
    /// By section bytes, one 64 KiB block at a time (section, offset): the
    /// addresses of the views' blocks that show them. The title maps the
    /// same physical pages at more than one address (Bink's video planes:
    /// once for the GPU, once 0x600000000 lower for its decoder), and the
    /// write guards must guard every address a block shows at
    /// ([`aliases_of_block`]).
    by_bytes: BTreeMap<(usize, u64), BTreeSet<usize>>,
}

static VIEWS: Mutex<Views> = Mutex::new(Views {
    views: BTreeMap::new(),
    by_bytes: BTreeMap::new(),
});

/// The unit of [`Views::by_bytes`]: the write guards' block.
const ALIAS_BLOCK: usize = 64 << 10;

impl Views {
    /// Adds (or, with `add` false, removes) the blocks of the view at `at`
    /// to [`Views::by_bytes`]. Views not aligned to blocks are left out.
    fn index(&mut self, at: usize, (len, section, offset): (usize, usize, u64), add: bool) {
        if at % ALIAS_BLOCK != 0 || offset % ALIAS_BLOCK as u64 != 0 {
            return;
        }
        for i in 0..len / ALIAS_BLOCK {
            let key = (section, offset + (i * ALIAS_BLOCK) as u64);
            let address = at + i * ALIAS_BLOCK;
            if add {
                self.by_bytes.entry(key).or_default().insert(address);
            } else if let Some(set) = self.by_bytes.get_mut(&key) {
                set.remove(&address);
                if set.is_empty() {
                    self.by_bytes.remove(&key);
                }
            }
        }
    }
}

/// The other addresses (block starts) whose views show the same section
/// bytes as the block at `block` (a block start), if a view holds it.
pub(crate) fn aliases_of_block(block: usize) -> Vec<usize> {
    let v = views();
    let Some((&base, &(_, section, offset))) = v
        .views
        .range(..=block)
        .next_back()
        .filter(|(b, w)| **b + w.0 > block)
    else {
        return Vec::new();
    };
    let key = (section, offset + (block - base) as u64);
    v.by_bytes
        .get(&key)
        .map(|set| set.iter().copied().filter(|&a| a != block).collect())
        .unwrap_or_default()
}

fn views() -> std::sync::MutexGuard<'static, Views> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Records `[at, at + len)` as a view of `section` from `offset` on without
/// triggering `crate::watch::views_mapped` (called by `crate::inplace::title_memory_view`
/// which already notifies `watch`).
pub(crate) fn record_view(at: usize, len: usize, section: usize, offset: u64) {
    let mut v = views();
    if let Some(old) = v.views.insert(at, (len, section, offset)) {
        v.index(at, old, false);
    }
    v.index(at, (len, section, offset), true);
}

/// What `[at, at + len)` showed is gone ([`crate::title_memory_remapped`]):
/// the views that touch it are forgotten (the runtime tells again those it
/// maps anew).
pub(crate) fn views_gone(at: usize, len: usize) {
    let mut v = views();
    if v.views.is_empty() {
        return;
    }
    let end = at.saturating_add(len);
    let first = v
        .views
        .range(..=at)
        .next_back()
        .filter(|(base, view)| *base + view.0 > at)
        .map(|(base, _)| *base);
    let gone: Vec<usize> = first
        .into_iter()
        .chain(v.views.range(at.saturating_add(1)..end).map(|(base, _)| *base))
        .collect();
    for base in gone {
        if let Some(view) = v.views.remove(&base) {
            v.index(base, view, false);
        }
    }
}

/// Whether views the runtime mapped show every byte of `[at, at + len)`
/// now (`crate::safecopy::read`: what makes a step's source readable
/// in place). Holds only while the caller excludes changes of the mapping
/// over the range (`crate::watch::title_memory_reading_now`).
pub(crate) fn shown(at: usize, len: usize) -> bool {
    let v = views();
    let end = at.saturating_add(len.max(1));
    let Some((&base, &(bytes, ..))) = v
        .views
        .range(..=at)
        .next_back()
        .filter(|(base, view)| *base + view.0 > at)
    else {
        return false;
    };
    let mut reached = base + bytes;
    while reached < end {
        let Some(&(bytes, ..)) = v.views.get(&reached) else {
            return false;
        };
        reached += bytes;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titleviews_shown_contiguous_aliases_and_views_gone() {
        // High synthetic address band isolated from any other test.
        const BASE_A: usize = 0x7A00_0000_0000;
        const BASE_B: usize = 0x7A06_0000_0000;
        const SEC: usize = 0xBEEF_1234;
        const K64: usize = ALIAS_BLOCK;

        views_gone(BASE_A, 4 * K64);
        views_gone(BASE_B, 4 * K64);

        assert!(!shown(BASE_A, K64));

        // Two adjacent views form one contiguous shown span.
        record_view(BASE_A, K64, SEC, 0);
        record_view(BASE_A + K64, K64, SEC, K64 as u64);
        assert!(shown(BASE_A, 2 * K64));
        assert!(shown(BASE_A + 0x100, K64));
        assert!(!shown(BASE_A, 2 * K64 + 1));

        // Alias mapping of the same section block at BASE_B.
        record_view(BASE_B, K64, SEC, 0);
        assert_eq!(aliases_of_block(BASE_A), vec![BASE_B]);
        assert_eq!(aliases_of_block(BASE_B), vec![BASE_A]);
        assert!(aliases_of_block(BASE_A + K64).is_empty());

        // Removing the first view clears its alias and breaks contiguity.
        views_gone(BASE_A, K64);
        assert!(!shown(BASE_A, K64));
        assert!(!shown(BASE_A, 2 * K64));
        assert!(shown(BASE_A + K64, K64));
        assert!(aliases_of_block(BASE_B).is_empty());

        views_gone(BASE_A + K64, K64);
        views_gone(BASE_B, K64);
        assert!(!shown(BASE_A + K64, K64));
        assert!(!shown(BASE_B, K64));
    }
}
