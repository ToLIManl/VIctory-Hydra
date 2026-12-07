//! Event-driven texture uploads (`VICTORY_TEXEVENTS=1`, alias `VICTORY_P2_TEXEVENTS=1`).
//!
//! Routes `tex_lock` / `tex_unlock` (`0x05121690` / `0x04e8abe0`) and `ID3D12Resource::Map` /
//! `Unmap` write events directly to a per-resource subresource dirty bitmask and monotonic
//! generation counter, allowing `Staging::refresh_timed()` and `Step::Texture` scheduling to
//! bypass `GetWriteWatch`, `VICTORY_TEXTURE_GUARD`, and `texture::digest()` hashing for
//! event-managed `Committed` title-filled textures.
//!
//! Safety invariants:
//! - Default OFF (`VICTORY_TEXEVENTS=0`): zero behavioral change on stock / `-next` / `night`.
//! - `Backing::Placed` and `Backing::Address` (`DirectStorage` / `XMem` streamed textures) are
//!   strictly excluded and remain on `texture_slots_remapped` + `VICTORY_PAGE_WRITES_TEX=1` +
//!   `TextureQueue`.
//! - `Staging::movie_plane()` linear R8/A8 Bink planes are excluded and stay on `plane_upload`.
//! - `on_demand` tiled (`crate::tiles`) and `HOST_WRITTEN` (RTV/DSV/UAV/GPU-copy) targets are
//!   excluded (unless `VICTORY_TEXEVENTS_TAKEOVER=1` transfers a `HOST_WRITTEN` target on first
//!   CPU write lock).
//! - If the `tex_unlock` detour fails to install, `tex_unlock_hook_active()` stays `false` and
//!   all textures automatically fall back to stock polling/hashing.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Once, RwLock, Weak};

use victory_core::larp_bus::{
    self, TEX_LOCK_MODE_READ, TEX_LOCK_MODE_WRITE, TexLockEvent,
};

/// Bitmask sentinel requesting a full detile across all subresources.
pub(crate) const DIRTY_ALL: u64 = u64::MAX;

/// Overflow bit for subresource indices `>= 63`; triggers full-texture detile so high-index
/// subresources in deep mip/array textures are never dropped.
pub(crate) const DIRTY_OVERFLOW_BIT: u64 = 1u64 << 63;

/// Maps a D3D12 subresource index into the 64-bit subresource dirty mask.
#[inline]
pub(crate) const fn bit_for_subresource(sub: u32) -> u64 {
    if sub < 63 {
        1u64 << sub
    } else {
        DIRTY_OVERFLOW_BIT
    }
}

/// Returns whether `mask` requires detiling D3D12 subresource `sub`.
#[inline]
pub(crate) const fn mask_includes_subresource(mask: u64, sub: u32) -> bool {
    if mask == 0 {
        false
    } else if (mask & DIRTY_OVERFLOW_BIT) != 0 || mask == DIRTY_ALL {
        true
    } else if sub < 63 {
        (mask & (1u64 << sub)) != 0
    } else {
        false
    }
}

/// Pure eligibility inputs for deciding whether a texture may opt into event-driven uploads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EligibilityInput {
    pub texevents_enabled: bool,
    pub tex_unlock_hook_active: bool,
    pub is_buffer: bool,
    pub is_committed_backing: bool,
    pub is_placed_flag: bool,
    pub is_title_filled: bool,
    pub is_host_written: bool,
    pub is_on_demand_tiled: bool,
    pub is_movie_plane: bool,
}

/// Strict safety gate: only `Committed`, title-filled (`flags & 7 == 0`), non-placed,
/// non-tiled, non-movie-plane textures opt into event-driven management when both the flag and
/// the `tex_unlock` detour are active.
#[inline]
pub(crate) const fn is_eligible(input: EligibilityInput) -> bool {
    input.texevents_enabled
        && input.tex_unlock_hook_active
        && !input.is_buffer
        && input.is_committed_backing
        && !input.is_placed_flag
        && input.is_title_filled
        && !input.is_host_written
        && !input.is_on_demand_tiled
        && !input.is_movie_plane
}

/// ABI-compatible layout of `D3D12_RANGE` passed to `ID3D12Resource::Unmap`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct D3d12Range {
    pub begin: u64,
    pub end: u64,
}

/// Classification outcome for an `ID3D12Resource::Unmap` call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnmapAction {
    /// `VICTORY_TEXEVENTS` is OFF — zero-op.
    IgnoreDisabled,
    /// `tex_unlock` marked `lock_mode == READ (1)` — CPU read only.
    SkipReadLock,
    /// `pWrittenRange != NULL && End <= Begin` — D3D12 contract says nothing was written.
    SkipEmptyRange,
    /// Resource is a buffer (handled by buffer/heap paths).
    SkipBuffer,
    /// Resource is `HOST_WRITTEN` (RTV/DSV/UAV/GPU-copy) and takeover is OFF.
    SkipHostWritten,
    /// Resource was `HOST_WRITTEN` and `VICTORY_TEXEVENTS_TAKEOVER=1` transfers ownership.
    TakeoverAndDirty(u64),
    /// Event-managed title-filled texture: dirty the affected subresource bit(s).
    MarkDirty(u64),
    /// Not event-managed (e.g. `Backing::Placed`, `Backing::Address`, movie plane, hook inactive).
    FallbackUntracked,
}

/// Pure decision function for `ID3D12Resource::Unmap` under `VICTORY_TEXEVENTS`.
#[allow(clippy::too_many_arguments)]
pub(crate) const fn classify_unmap(
    texevents_on: bool,
    unlock_mode: u8,
    written_range: Option<D3d12Range>,
    is_buffer: bool,
    is_host_written: bool,
    takeover_on: bool,
    is_event_managed: bool,
    subresource: u32,
) -> UnmapAction {
    if !texevents_on {
        return UnmapAction::IgnoreDisabled;
    }
    if unlock_mode == TEX_LOCK_MODE_READ {
        return UnmapAction::SkipReadLock;
    }
    if let Some(range) = written_range
        && range.end <= range.begin
    {
        return UnmapAction::SkipEmptyRange;
    }
    if is_buffer {
        return UnmapAction::SkipBuffer;
    }
    if is_host_written {
        if takeover_on {
            return UnmapAction::TakeoverAndDirty(bit_for_subresource(subresource));
        }
        return UnmapAction::SkipHostWritten;
    }
    if !is_event_managed {
        return UnmapAction::FallbackUntracked;
    }
    UnmapAction::MarkDirty(bit_for_subresource(subresource))
}

/// Shared lock-free event state owned by `resource::Hosted` and cloned into `texture::Staging`
/// (and weakly referenced by the VA fallback registry).
///
/// Linearizability protocol between producer (`Unmap`/`tex_unlock`) and consumer (`Staging::refresh`):
/// - Producer writes `dirty_mask.fetch_or(bit, Release)` BEFORE `event_gen.fetch_add(1, AcqRel)`.
/// - Consumer reads `cur = event_gen.load(Acquire)` BEFORE `dirty_mask.swap(0, AcqRel)`, reads
///   title memory & detiles AFTER `swap(0)`, and stores `event_gen_seen = cur` (Release).
/// Every write is guaranteed to be observed either by the in-flight consumer or by the next check.
pub(crate) struct ResourceEventState {
    active: AtomicBool,
    dirty_mask: AtomicU64,
    event_gen: AtomicU64,
    uploaded_gen: AtomicU64,
    uploaded_first: AtomicU32,
}

impl ResourceEventState {
    /// Creates an active state primed for its initial full upload (`dirty_mask = DIRTY_ALL`, `gen = 1`).
    pub(crate) fn new_active() -> Self {
        Self {
            active: AtomicBool::new(true),
            dirty_mask: AtomicU64::new(DIRTY_ALL),
            event_gen: AtomicU64::new(1),
            uploaded_gen: AtomicU64::new(0),
            uploaded_first: AtomicU32::new(u32::MAX),
        }
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Disables event-driven management (e.g., if host copy became tiled/placed or GPU-written).
    #[inline]
    pub(crate) fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
    }

    /// Activates event-driven takeover for a previously `HOST_WRITTEN` texture and marks `sub` dirty.
    #[inline]
    pub(crate) fn activate_takeover(&self, sub: u32) -> u64 {
        self.active.store(true, Ordering::Release);
        self.mark_dirty_mask(bit_for_subresource(sub))
    }

    /// Marks `sub` dirty and bumps the monotonic generation counter.
    #[inline]
    pub(crate) fn mark_dirty_subresource(&self, sub: u32) -> u64 {
        self.mark_dirty_mask(bit_for_subresource(sub))
    }

    /// Marks `mask` dirty and bumps the monotonic generation counter.
    #[inline]
    pub(crate) fn mark_dirty_mask(&self, mask: u64) -> u64 {
        let bits = if mask == 0 { DIRTY_ALL } else { mask };
        self.dirty_mask.fetch_or(bits, Ordering::Release);
        self.event_gen.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    #[inline]
    pub(crate) fn generation(&self) -> u64 {
        self.event_gen.load(Ordering::Acquire)
    }

    #[inline]
    pub(crate) fn take_dirty_mask(&self) -> u64 {
        self.dirty_mask.swap(0, Ordering::AcqRel)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn peek_dirty_mask(&self) -> u64 {
        self.dirty_mask.load(Ordering::Acquire)
    }

    /// Records that the host copy now holds `generation` from mip `first` onward (`Staging::note_held`).
    #[inline]
    pub(crate) fn note_uploaded(&self, generation: u64, first: u32) {
        self.uploaded_first.store(first, Ordering::Relaxed);
        self.uploaded_gen.store(generation, Ordering::Release);
    }

    /// O(1) check for `texture::unchanged()` — returns `true` iff the host copy already holds the
    /// latest event generation from `<= first` with zero memory reads and zero hashing.
    #[inline]
    pub(crate) fn is_held_clean(&self, first: u32) -> bool {
        if !self.is_active() {
            return false;
        }
        let uploaded = self.uploaded_gen.load(Ordering::Acquire);
        uploaded != 0
            && uploaded == self.event_gen.load(Ordering::Acquire)
            && self.uploaded_first.load(Ordering::Relaxed) <= first
    }
}

// ---------------------------------------------------------------------------
// VA Registry for non-`Map` `tex_unlock` fallback (`LockInfo+0x10 == NULL`)
// ---------------------------------------------------------------------------

struct RegistryEntry {
    va_end: usize,
    resource: usize,
    state: Weak<ResourceEventState>,
}

#[derive(Default)]
struct Registry {
    by_va: BTreeMap<usize, RegistryEntry>,
    va_by_resource: HashMap<usize, usize>,
}

impl Registry {
    fn register(&mut self, resource: usize, va_start: usize, size: usize, state: &Arc<ResourceEventState>) {
        if resource == 0 || va_start == 0 || size == 0 {
            return;
        }
        if let Some(prev_va) = self.va_by_resource.insert(resource, va_start)
            && prev_va != va_start
            && self.by_va.get(&prev_va).is_some_and(|e| e.resource == resource)
        {
            self.by_va.remove(&prev_va);
        }
        let va_end = va_start.saturating_add(size);
        self.by_va.insert(
            va_start,
            RegistryEntry {
                va_end,
                resource,
                state: Arc::downgrade(state),
            },
        );
    }

    fn unregister(&mut self, resource: usize) -> bool {
        let Some(va) = self.va_by_resource.remove(&resource) else {
            return false;
        };
        if self.by_va.get(&va).is_some_and(|e| e.resource == resource) {
            self.by_va.remove(&va);
        }
        true
    }

    fn dirty_by_va(&self, va: usize, subresource: u32) -> bool {
        if va == 0 {
            return false;
        }
        let Some((_, entry)) = self.by_va.range(..=va).next_back() else {
            return false;
        };
        if va >= entry.va_end {
            return false;
        }
        let Some(state) = entry.state.upgrade() else {
            return false;
        };
        if !state.is_active() {
            return false;
        }
        state.mark_dirty_subresource(subresource);
        true
    }

    fn len(&self) -> usize {
        self.va_by_resource.len()
    }
}

static REGISTRY: RwLock<Option<Registry>> = RwLock::new(None);

/// Registers an event-managed texture's CPU VA span for non-`Map` `tex_unlock` resolution.
pub(crate) fn register_resource(
    resource: usize,
    va_start: usize,
    size: usize,
    state: &Arc<ResourceEventState>,
) {
    ensure_init();
    let mut guard = REGISTRY.write().unwrap_or_else(|e| e.into_inner());
    let reg = guard.get_or_insert_with(Registry::default);
    reg.register(resource, va_start, size, state);
    STAT_MANAGED_LIVE.store(reg.len() as u64, Ordering::Relaxed);
    STAT_ELIGIBLE_CREATED.fetch_add(1, Ordering::Relaxed);
}

/// Removes a released or deactivated texture from the VA registry.
pub(crate) fn unregister_resource(resource: usize) {
    let mut guard = REGISTRY.write().unwrap_or_else(|e| e.into_inner());
    if let Some(reg) = guard.as_mut()
        && reg.unregister(resource)
    {
        STAT_MANAGED_LIVE.store(reg.len() as u64, Ordering::Relaxed);
    }
}

fn dirty_by_va(va: usize, subresource: u32) -> bool {
    let guard = REGISTRY.read().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().is_some_and(|reg| reg.dirty_by_va(va, subresource))
}

// ---------------------------------------------------------------------------
// Cross-Crate Callback Registration (`victory-loader` -> `victory-gpu`)
// ---------------------------------------------------------------------------

static INIT_ONCE: Once = Once::new();

/// Ensures `larp_bus` texture-event callbacks are registered once when `VICTORY_TEXEVENTS=1`.
#[inline]
pub(crate) fn ensure_init() {
    if !larp_bus::texevents_on() {
        return;
    }
    INIT_ONCE.call_once(|| {
        larp_bus::register_tex_event_callbacks(on_tex_lock_done, on_tex_unlock_pre);
    });
}

fn on_tex_lock_done(_ev: &TexLockEvent) {
    STAT_LOCK_EVENTS.fetch_add(1, Ordering::Relaxed);
}

fn on_tex_unlock_pre(ev: &TexLockEvent) {
    if ev.lock_mode != TEX_LOCK_MODE_WRITE || !ev.is_texture_lock {
        return;
    }
    let va = if ev.locked_ptr != 0 { ev.locked_ptr } else { ev.gbuf_va };
    if dirty_by_va(va, ev.subresource) {
        STAT_NO_MAP_DIRTY.fetch_add(1, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Metrics & 1 Hz Diagnostics
// ---------------------------------------------------------------------------

static STAT_MANAGED_LIVE: AtomicU64 = AtomicU64::new(0);
static STAT_ELIGIBLE_CREATED: AtomicU64 = AtomicU64::new(0);
static STAT_POLL_FALLBACK: AtomicU64 = AtomicU64::new(0);
static STAT_LOCK_EVENTS: AtomicU64 = AtomicU64::new(0);
static STAT_NO_MAP_DIRTY: AtomicU64 = AtomicU64::new(0);
static STAT_MAP_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_CALLS: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_SKIP_READ: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_SKIP_EMPTY: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_SKIP_HOST: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_HOST_LOGGED: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_TAKEOVER: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_DIRTY: AtomicU64 = AtomicU64::new(0);
static STAT_UNMAP_UNTRACKED: AtomicU64 = AtomicU64::new(0);
static STAT_WATCH_HASH_BYPASSED: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_DETILES: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_DETILE_SUBS: AtomicU64 = AtomicU64::new(0);
static STAT_DIRECT_DETILE_BYTES: AtomicU64 = AtomicU64::new(0);
static LOG_TICK: AtomicU64 = AtomicU64::new(0);

#[inline]
pub(crate) fn note_poll_fallback() {
    STAT_POLL_FALLBACK.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_map_call() {
    STAT_MAP_CALLS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_unmap_call() {
    STAT_UNMAP_CALLS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_unmap_skip_read() {
    STAT_UNMAP_SKIP_READ.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_unmap_skip_empty() {
    STAT_UNMAP_SKIP_EMPTY.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_unmap_skip_host_written(resource: usize, sub: u32) {
    STAT_UNMAP_SKIP_HOST.fetch_add(1, Ordering::Relaxed);
    let n = STAT_UNMAP_HOST_LOGGED.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 16 {
        tracing::info!(
            n,
            resource = format_args!("{resource:#x}"),
            sub,
            "texture events: a lock wrote a texture the host writes; not uploaded (left out by design)"
        );
    }
}

#[inline]
pub(crate) fn note_unmap_takeover(resource: usize, sub: u32) {
    let n = STAT_UNMAP_TAKEOVER.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 {
        tracing::info!(
            resource = format_args!("{resource:#x}"),
            sub,
            "texture events: the first lock that writes a texture the host writes or wrote: its lock writes go into its host copy from now on"
        );
    }
}

#[inline]
pub(crate) fn note_unmap_dirty() {
    STAT_UNMAP_DIRTY.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_unmap_untracked() {
    STAT_UNMAP_UNTRACKED.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_watch_hash_bypassed() {
    STAT_WATCH_HASH_BYPASSED.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_direct_detile(subresources: u64, bytes: u64) {
    STAT_DIRECT_DETILES.fetch_add(1, Ordering::Relaxed);
    STAT_DIRECT_DETILE_SUBS.fetch_add(subresources, Ordering::Relaxed);
    STAT_DIRECT_DETILE_BYTES.fetch_add(bytes, Ordering::Relaxed);
}

/// Concise 1 Hz diagnostic summary line emitted when `VICTORY_TEXEVENTS=1`.
pub(crate) fn log_1s() -> Option<String> {
    if !larp_bus::texevents_on() {
        return None;
    }
    let managed = STAT_MANAGED_LIVE.load(Ordering::Relaxed);
    let eligible_total = STAT_ELIGIBLE_CREATED.load(Ordering::Relaxed);
    let fallback = STAT_POLL_FALLBACK.load(Ordering::Relaxed);
    let (locks, unlocks, with_map, no_map) = larp_bus::tex_hook_counts();
    let map = STAT_MAP_CALLS.swap(0, Ordering::Relaxed);
    let unmap = STAT_UNMAP_CALLS.swap(0, Ordering::Relaxed);
    let dirty = STAT_UNMAP_DIRTY.swap(0, Ordering::Relaxed);
    let no_map_dirty = STAT_NO_MAP_DIRTY.swap(0, Ordering::Relaxed);
    let skip_rd = STAT_UNMAP_SKIP_READ.swap(0, Ordering::Relaxed);
    let skip_emp = STAT_UNMAP_SKIP_EMPTY.swap(0, Ordering::Relaxed);
    let skip_hw = STAT_UNMAP_SKIP_HOST.swap(0, Ordering::Relaxed);
    let take = STAT_UNMAP_TAKEOVER.load(Ordering::Relaxed);
    let untracked = STAT_UNMAP_UNTRACKED.swap(0, Ordering::Relaxed);
    let detiles = STAT_DIRECT_DETILES.swap(0, Ordering::Relaxed);
    let subs = STAT_DIRECT_DETILE_SUBS.swap(0, Ordering::Relaxed);
    let kb = STAT_DIRECT_DETILE_BYTES.swap(0, Ordering::Relaxed) >> 10;
    let bypass = STAT_WATCH_HASH_BYPASSED.swap(0, Ordering::Relaxed);
    crate::panel_stats::set_texevents(managed, dirty + no_map_dirty);

    let line = format!(
        "managed={managed}/{eligible_total} fallback={fallback} locks={locks} unlocks={unlocks}({with_map}m/{no_map}nm) map={map} unmap={unmap} dirty={dirty}+{no_map_dirty}nm untracked={untracked} skip(rd={skip_rd},emp={skip_emp},hw={skip_hw}) take={take} detile={detiles}({subs}sub,{kb}KB) bypass={bypass}"
    );
    let tick = LOG_TICK.fetch_add(1, Ordering::Relaxed) + 1;
    if tick == 1 || tick.is_multiple_of(5) {
        tracing::info!("texevents 1s: {line}");
    }
    Some(line)
}

/// S5 bridge called by `crate::descriptor::view_slot_freeing` right before
/// `slotfree::defer` takes a freed view slot.
#[inline]
pub(crate) fn slot_freed(handle: u64) {
    crate::ls_texevents::slot_freed(handle);
}

/// S5 bridge called by `crate::slotfree::send` just before returning a deferred
/// view slot to the title's pool.
#[inline]
pub(crate) fn slot_returning(handle: u64) {
    crate::ls_texevents::slot_returning(handle);
}

#[cfg(test)]
mod tests {
    use super::*;
    use victory_core::larp_bus::{
        TEX_LOCK_MODE_RAW, TEX_LOCK_MODE_READ, TEX_LOCK_MODE_WRITE, enter_tex_unlock_mode,
        current_tex_unlock_mode,
    };

    fn base_eligible() -> EligibilityInput {
        EligibilityInput {
            texevents_enabled: true,
            tex_unlock_hook_active: true,
            is_buffer: false,
            is_committed_backing: true,
            is_placed_flag: false,
            is_title_filled: true,
            is_host_written: false,
            is_on_demand_tiled: false,
            is_movie_plane: false,
        }
    }

    #[test]
    fn eligibility_excludes_placed_address_movie_plane_and_host_written() {
        assert!(is_eligible(base_eligible()));

        // Default OFF or hook install failure -> strictly ineligible.
        assert!(!is_eligible(EligibilityInput { texevents_enabled: false, ..base_eligible() }));
        assert!(!is_eligible(EligibilityInput { tex_unlock_hook_active: false, ..base_eligible() }));

        // Buffers, Backing::Placed/Address, placed flag, movie_plane, on_demand tiles, RT/DSV/UAV.
        assert!(!is_eligible(EligibilityInput { is_buffer: true, ..base_eligible() }));
        assert!(!is_eligible(EligibilityInput { is_committed_backing: false, ..base_eligible() }));
        assert!(!is_eligible(EligibilityInput { is_placed_flag: true, ..base_eligible() }));
        assert!(!is_eligible(EligibilityInput { is_title_filled: false, ..base_eligible() }));
        assert!(!is_eligible(EligibilityInput { is_host_written: true, ..base_eligible() }));
        assert!(!is_eligible(EligibilityInput { is_on_demand_tiled: true, ..base_eligible() }));
        assert!(!is_eligible(EligibilityInput { is_movie_plane: true, ..base_eligible() }));
    }

    #[test]
    fn subresource_dirty_bitmask_set_drain_and_overflow() {
        assert_eq!(bit_for_subresource(0), 1u64);
        assert_eq!(bit_for_subresource(5), 1u64 << 5);
        assert_eq!(bit_for_subresource(62), 1u64 << 62);
        assert_eq!(bit_for_subresource(63), DIRTY_OVERFLOW_BIT);
        assert_eq!(bit_for_subresource(128), DIRTY_OVERFLOW_BIT);

        let st = ResourceEventState::new_active();
        assert_eq!(st.generation(), 1);
        assert_eq!(st.take_dirty_mask(), DIRTY_ALL);
        assert_eq!(st.peek_dirty_mask(), 0);
        assert!(!mask_includes_subresource(0, 0));

        // Mark subresources 2 and 9; only those two match.
        assert_eq!(st.mark_dirty_subresource(2), 2);
        assert_eq!(st.mark_dirty_subresource(9), 3);
        let drained = st.take_dirty_mask();
        assert_eq!(st.peek_dirty_mask(), 0);
        assert!(mask_includes_subresource(drained, 2));
        assert!(mask_includes_subresource(drained, 9));
        assert!(!mask_includes_subresource(drained, 0));
        assert!(!mask_includes_subresource(drained, 10));

        // Overflow >= 63 sets bit 63, causing every subresource to match (full detile).
        assert_eq!(st.mark_dirty_subresource(75), 4);
        let overflow = st.take_dirty_mask();
        assert_eq!(overflow, DIRTY_OVERFLOW_BIT);
        assert!(mask_includes_subresource(overflow, 0));
        assert!(mask_includes_subresource(overflow, 62));
        assert!(mask_includes_subresource(overflow, 75));
        assert!(mask_includes_subresource(overflow, 200));
    }

    #[test]
    fn unmap_classification_handles_default_off_lock_modes_ranges_and_takeover() {
        // Default OFF is a strict zero-op regardless of other arguments.
        assert_eq!(
            classify_unmap(false, TEX_LOCK_MODE_WRITE, None, false, false, false, true, 0),
            UnmapAction::IgnoreDisabled
        );

        // Lock/unlock pairing via TLS mode guard.
        {
            let _g = enter_tex_unlock_mode(TEX_LOCK_MODE_READ);
            assert_eq!(
                classify_unmap(true, current_tex_unlock_mode(), None, false, false, false, true, 1),
                UnmapAction::SkipReadLock
            );
        }
        assert_eq!(current_tex_unlock_mode(), TEX_LOCK_MODE_RAW);

        {
            let _g = enter_tex_unlock_mode(TEX_LOCK_MODE_WRITE);
            assert_eq!(
                classify_unmap(true, current_tex_unlock_mode(), None, false, false, false, true, 3),
                UnmapAction::MarkDirty(1u64 << 3)
            );
            // Empty D3D12_RANGE (End <= Begin) means CPU wrote nothing.
            assert_eq!(
                classify_unmap(
                    true,
                    current_tex_unlock_mode(),
                    Some(D3d12Range { begin: 0, end: 0 }),
                    false,
                    false,
                    false,
                    true,
                    3
                ),
                UnmapAction::SkipEmptyRange
            );
            assert_eq!(
                classify_unmap(
                    true,
                    current_tex_unlock_mode(),
                    Some(D3d12Range { begin: 64, end: 32 }),
                    false,
                    false,
                    false,
                    true,
                    3
                ),
                UnmapAction::SkipEmptyRange
            );
            // Non-empty D3D12_RANGE marks dirty.
            assert_eq!(
                classify_unmap(
                    true,
                    current_tex_unlock_mode(),
                    Some(D3d12Range { begin: 0, end: 4096 }),
                    false,
                    false,
                    false,
                    true,
                    4
                ),
                UnmapAction::MarkDirty(1u64 << 4)
            );
        }

        // Raw Map/Unmap (TLS == 0) with NULL range is treated as write per D3D12 contract.
        assert_eq!(
            classify_unmap(true, TEX_LOCK_MODE_RAW, None, false, false, false, true, 0),
            UnmapAction::MarkDirty(1u64)
        );

        // Buffers are skipped.
        assert_eq!(
            classify_unmap(true, TEX_LOCK_MODE_WRITE, None, true, false, false, true, 0),
            UnmapAction::SkipBuffer
        );

        // HOST_WRITTEN: skipped by default, taken over when VICTORY_TEXEVENTS_TAKEOVER=1.
        assert_eq!(
            classify_unmap(true, TEX_LOCK_MODE_WRITE, None, false, true, false, false, 2),
            UnmapAction::SkipHostWritten
        );
        assert_eq!(
            classify_unmap(true, TEX_LOCK_MODE_WRITE, None, false, true, true, false, 2),
            UnmapAction::TakeoverAndDirty(1u64 << 2)
        );

        // Untracked (e.g. Placed / movie_plane) falls back cleanly.
        assert_eq!(
            classify_unmap(true, TEX_LOCK_MODE_WRITE, None, false, false, false, false, 0),
            UnmapAction::FallbackUntracked
        );
    }

    #[test]
    fn held_clean_bypass_and_takeover_lifecycle() {
        let st = ResourceEventState::new_active();
        assert!(!st.is_held_clean(0));

        // Initial upload of gen 1 from mip 0 marks clean for any first >= 0.
        let _ = st.take_dirty_mask();
        st.note_uploaded(1, 0);
        assert!(st.is_held_clean(0));
        assert!(st.is_held_clean(3));

        // New Unmap dirty event bumps gen -> no longer clean until re-uploaded.
        let g2 = st.mark_dirty_subresource(1);
        assert_eq!(g2, 2);
        assert!(!st.is_held_clean(0));

        st.note_uploaded(g2, 1);
        assert!(!st.is_held_clean(0)); // host copy only holds from mip 1
        assert!(st.is_held_clean(1));

        // Host write deactivates; takeover re-activates and dirties requested subresource.
        st.deactivate();
        assert!(!st.is_active());
        assert!(!st.is_held_clean(1));
        let g3 = st.activate_takeover(5);
        assert!(st.is_active());
        assert_eq!(g3, 3);
        assert!(mask_includes_subresource(st.take_dirty_mask(), 5));
    }

    #[test]
    fn registry_va_lookup_dirty_and_unregister() {
        let mut reg = Registry::default();
        let state = Arc::new(ResourceEventState::new_active());
        let _ = state.take_dirty_mask();

        let res = 0x1000_0040usize;
        let va = 0x2000_0000usize;
        reg.register(res, va, 0x4000, &state);
        assert_eq!(reg.len(), 1);

        // Inside range dirties subresource 6.
        assert!(reg.dirty_by_va(va + 0x1200, 6));
        assert_eq!(state.generation(), 2);
        assert!(mask_includes_subresource(state.take_dirty_mask(), 6));

        // Outside range does nothing.
        assert!(!reg.dirty_by_va(va + 0x4000, 1));
        assert!(!reg.dirty_by_va(va - 0x10, 1));
        assert_eq!(state.generation(), 2);

        // Unregister removes entry.
        assert!(reg.unregister(res));
        assert_eq!(reg.len(), 0);
        assert!(!reg.dirty_by_va(va + 0x100, 1));

        // Dropped Arc fails Weak upgrade safely.
        let state2 = Arc::new(ResourceEventState::new_active());
        reg.register(res + 0x100, va + 0x10000, 0x2000, &state2);
        drop(state2);
        assert!(!reg.dirty_by_va(va + 0x10000, 0));
    }
}
