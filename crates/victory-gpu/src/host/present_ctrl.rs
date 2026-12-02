#![allow(dead_code)]
//! Host presenter control knobs and live switching state.
//!
//! Kept outside `host.rs` to stay below the repository file-size policy limit
//! (`MAX_FILE_SIZE = 655,360` bytes).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Set by live F1 settings changes (FG 1X <-> 2X+, FG engine FSR <-> DLSS)
/// so `present_planes` cleanly tears down and recreates the swap chain on the
/// presenting thread.
static REBUILD_PRESENTER: AtomicBool = AtomicBool::new(false);

/// Packed live host output resolution override: `(width << 32) | height`,
/// or `0` to follow the title's own back-buffer size.
static LIVE_OUTPUT: AtomicU64 = AtomicU64::new(0);

/// Requests a clean presenter/swap-chain rebuild on the next `present_planes`.
pub(crate) fn request_rebuild() {
    REBUILD_PRESENTER.store(true, Ordering::Release);
}

/// Consumes a pending presenter rebuild request.
pub(crate) fn take_rebuild() -> bool {
    REBUILD_PRESENTER.swap(false, Ordering::AcqRel)
}

/// Minimum interval (ms) between forced full GPU drains for idle-object
/// sweeps when late-free presents are active (`VICTORY_SWEEP_SETTLE_MS`,
/// default 8000 ms; was hardcoded 1500 ms which caused a ~40 ms periodic hitch).
fn sweep_settle_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_SWEEP_SETTLE_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(8_000, |v| v.clamp(1_000, 60_000))
    })
}

/// Whether `Host::submit` should perform a forced full-GPU drain to run
/// `sweep()` while late-free presents are active.
pub(crate) fn sweep_settle_due(last_swept_ms: u64, now_ms: u64) -> bool {
    if crate::residency::pressured() {
        return now_ms > last_swept_ms.saturating_add(1_500);
    }
    now_ms > last_swept_ms.saturating_add(sweep_settle_ms())
}

/// Parses `"WxH"` (e.g. `"1920x1080"`) and updates the live host output
/// resolution override applied on the next `present_planes`.
pub(crate) fn set_live_output(spec: &str) -> bool {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        LIVE_OUTPUT.store(0, Ordering::Release);
        return true;
    }
    let Some((w, h)) = trimmed.split_once(['x', 'X']) else {
        return false;
    };
    let (Ok(w), Ok(h)) = (w.trim().parse::<u32>(), h.trim().parse::<u32>()) else {
        return false;
    };
    if !(640..=7680).contains(&w) || !(360..=4320).contains(&h) {
        return false;
    }
    LIVE_OUTPUT.store((u64::from(w) << 32) | u64::from(h), Ordering::Release);
    tracing::info!(width = w, height = h, "output resolution: updated live from F1 menu (host viewport resize)");
    true
}

/// Current live host output resolution override, if any.
pub(crate) fn live_output() -> Option<(u32, u32)> {
    let packed = LIVE_OUTPUT.load(Ordering::Acquire);
    if packed == 0 {
        return None;
    }
    Some(((packed >> 32) as u32, packed as u32))
}

/// Resolves the swap-chain target `(width, height)` for `present_planes`.
#[inline]
pub(crate) fn resolve_size(two_planes: bool, src_w: u32, src_h: u32) -> (u32, u32) {
    if two_planes {
        live_output().unwrap_or((src_w, src_h))
    } else {
        (src_w, src_h)
    }
}

/// Tears down Streamline swap-chain state before dropping the presenter.
pub(crate) fn tear_down_swap_chain() {
    crate::host::settle_for_present();
    crate::streamline::resizing();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_output_parses_and_clears() {
        assert!(set_live_output("1280x720"));
        assert_eq!(live_output(), Some((1280, 720)));
        assert!(set_live_output("2560X1440"));
        assert_eq!(live_output(), Some((2560, 1440)));
        assert!(!set_live_output("invalid"));
        assert!(!set_live_output("100x100"));
        assert!(set_live_output("auto"));
        assert_eq!(live_output(), None);
    }

    #[test]
    fn rebuild_flag_is_one_shot() {
        assert!(!take_rebuild());
        request_rebuild();
        assert!(take_rebuild());
        assert!(!take_rebuild());
    }
}
