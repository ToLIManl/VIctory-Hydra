//! Environment-variable feature flags for GPU CPU-overhead optimizations
//! (ported from upstream `larp` v1.2.0 `perf_flags.rs`, 5 non-AMD opts).
//!
//! Master switch: `VICTORY_LS_PERF_FLAGS=1` (default OFF).
//! When `VICTORY_LS_PERF_FLAGS=1`, all 5 optimizations default to ON; set
//! `<FLAG>=0` or `<FLAG>=off` (either `VICTORY_LS_<OPT>` or `LARP_<OPT>`) to
//! disable any individual optimization for A/B testing without rebuilding.
//! When `VICTORY_LS_PERF_FLAGS=0` (unset), all 5 optimizations remain OFF.

use std::ffi::OsStr;
use std::sync::OnceLock;

#[inline]
pub(crate) fn env_bool(
    cell: &OnceLock<bool>,
    var: &str,
    legacy_var: &str,
    label: &str,
) -> bool {
    *cell.get_or_init(|| {
        let master = victory_core::larp_bus::ls_perf_flags_on();
        let raw = std::env::var_os(var).or_else(|| std::env::var_os(legacy_var));
        let on = resolve_flag(master, raw.as_deref());
        if master {
            tracing::info!(on, "perf: {label} ({var})");
        }
        on
    })
}

/// Whether a flag's value leaves its optimization on once the master gate is ON:
/// unset, or anything but `0` / `off`. The value is trimmed first:
/// `set LARP_OPT_COPY_BATCH=0 ` in a `.cmd` keeps the space, and the switch
/// must still turn the path off.
fn flag_on(value: Option<&OsStr>) -> bool {
    value
        .and_then(|v| v.to_str())
        .map(str::trim)
        .is_none_or(|v| v != "0" && !v.eq_ignore_ascii_case("off"))
}

/// Pure resolver combining master gate (`VICTORY_LS_PERF_FLAGS`) with per-opt
/// override (`VICTORY_LS_<OPT>` / `LARP_<OPT>`).
#[inline]
pub(crate) fn resolve_flag(master: bool, value: Option<&OsStr>) -> bool {
    master && flag_on(value)
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "VICTORY_LS_FAST_HEAP_TABLES",
        "LARP_FAST_HEAP_TABLES",
        "fast heap table cache",
    )
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "VICTORY_LS_OPT_COPY_BATCH",
        "LARP_OPT_COPY_BATCH",
        "copy-upload batching & coalescing",
    )
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "VICTORY_LS_OPT_VIEW_MIRROR",
        "LARP_OPT_VIEW_MIRROR",
        "descriptor view mirror fast path",
    )
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "VICTORY_LS_OPT_LIST_REUSE",
        "LARP_OPT_LIST_REUSE",
        "command-list reset/recycle fast path",
    )
}

#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "VICTORY_LS_OPT_RELEASE_HELD",
        "LARP_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

#[cfg(test)]
mod tests {
    use super::{flag_on, resolve_flag};
    use std::ffi::OsStr;

    #[test]
    fn unset_or_other_values_leave_the_optimization_on() {
        assert!(flag_on(None));
        assert!(flag_on(Some(OsStr::new("1"))));
        assert!(flag_on(Some(OsStr::new("on"))));
        assert!(flag_on(Some(OsStr::new(""))));
        assert!(resolve_flag(true, None));
        assert!(resolve_flag(true, Some(OsStr::new("1"))));
    }

    #[test]
    fn zero_or_off_turn_it_off_even_with_spaces() {
        for v in ["0", "off", "OFF", "Off", "0 ", " 0", "off ", "\t0\r\n"] {
            assert!(
                !flag_on(Some(OsStr::new(v))),
                "{v:?} should turn the flag off"
            );
            assert!(
                !resolve_flag(true, Some(OsStr::new(v))),
                "{v:?} should turn the flag off even when master is on"
            );
        }
    }

    #[test]
    fn perf_flags_default_off_when_master_unset() {
        assert!(!resolve_flag(false, None));
        assert!(!resolve_flag(false, Some(OsStr::new("1"))));
        if std::env::var_os("VICTORY_LS_PERF_FLAGS").is_none() {
            assert!(!super::fast_heap_tables());
            assert!(!super::opt_copy_batch());
            assert!(!super::opt_view_mirror());
            assert!(!super::opt_list_reuse());
            assert!(!super::opt_release_held());
        }
    }
}
