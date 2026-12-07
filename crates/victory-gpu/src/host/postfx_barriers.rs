//! PostFX barrier coalescing, stack-allocated Enhanced/legacy barrier batching,
//! and live `VICTORY_AB` phase-flip guards for `host/place.rs`.
//!
//! Gated behind `VICTORY_W6_POSTFX_FAST` (`=0` default, live `VICTORY_AB`).

use std::mem::{ManuallyDrop, MaybeUninit};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_BARRIER_ACCESS, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_SYNC, D3D12_BARRIER_SYNC_ALL,
    D3D12_RESOURCE_ALIASING_BARRIER, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_FLAG_NONE, D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_BARRIER_TYPE_UAV,
    D3D12_RESOURCE_UAV_BARRIER, ID3D12Resource,
};
use windows::core::Interface;

/// `D3D12_BARRIER_ACCESS_NO_ACCESS` (`0x8000_0000`) as `i32` bit pattern.
const BARRIER_ACCESS_NO_ACCESS_BITS: i32 = i32::MIN;

/// Live switch for `VICTORY_W6_POSTFX_FAST` (`=0` by default; toggleable via `VICTORY_AB`).
#[inline]
pub(super) fn postfx_fast_on() -> bool {
    crate::asked_for!("VICTORY_W6_POSTFX_FAST")
}

/// Computes the effective `VICTORY_NARROW_BARRIERS` bitmask when
/// `VICTORY_W6_POSTFX_FAST` is active (`place | groups` only, keeping `legacy`
/// and `sync` strictly opt-in via `VICTORY_NARROW_BARRIERS`).
#[inline]
pub(super) const fn effective_narrow_mask(
    env_mask: u8,
    postfx_fast: bool,
    narrow_place_bit: u8,
    narrow_groups_bit: u8,
) -> u8 {
    if postfx_fast {
        env_mask | narrow_place_bit | narrow_groups_bit
    } else {
        env_mask
    }
}

/// Counters for `VICTORY_W6_POSTFX_FAST` diagnostics:
/// `[0]` `place_constant` narrowed barrier calls,
/// `[1]` barrier entries deduplicated/merged in stack batches,
/// `[2]` legacy barriers coalesced into a single `ResourceBarrier` call,
/// `[3]` live `0 -> 1` or `1 -> 0` `VICTORY_AB` phase flips observed.
pub(super) static POSTFX_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

static LAST_PHASE: AtomicBool = AtomicBool::new(false);

/// Tracks live `0 -> 1` and `1 -> 0` transitions of `VICTORY_W6_POSTFX_FAST`.
/// Returns `true` when a phase flip occurred since the previous observation.
#[inline]
pub(super) fn observe_phase(fast_on: bool) -> bool {
    let prev = LAST_PHASE.load(Ordering::Relaxed);
    if prev != fast_on && LAST_PHASE.swap(fast_on, Ordering::AcqRel) != fast_on {
        POSTFX_STATS[3].fetch_add(1, Ordering::Relaxed);
        return true;
    }
    false
}

#[inline]
pub(super) fn record_place_constant_narrow() {
    POSTFX_STATS[0].fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(super) fn record_legacy_coalesced() {
    POSTFX_STATS[2].fetch_add(1, Ordering::Relaxed);
}

/// Returns `true` if any `POSTFX_STATS` counter is non-zero.
pub(super) fn has_pending_stats() -> bool {
    POSTFX_STATS.iter().any(|c| c.load(Ordering::Relaxed) != 0)
}

/// Atomically drains `[place_constant_narrow, deduped, legacy_coalesced, phase_flips]`.
pub(super) fn take_stats() -> [u64; 4] {
    [
        POSTFX_STATS[0].swap(0, Ordering::Relaxed),
        POSTFX_STATS[1].swap(0, Ordering::Relaxed),
        POSTFX_STATS[2].swap(0, Ordering::Relaxed),
        POSTFX_STATS[3].swap(0, Ordering::Relaxed),
    ]
}

/// Conservatively merges two `D3D12_BARRIER_SYNC` masks.
/// `D3D12_BARRIER_SYNC_ALL` (`1`) dominates any subset of stage flags.
#[inline]
pub(super) fn merge_sync(a: D3D12_BARRIER_SYNC, b: D3D12_BARRIER_SYNC) -> D3D12_BARRIER_SYNC {
    if a == D3D12_BARRIER_SYNC_ALL || b == D3D12_BARRIER_SYNC_ALL {
        D3D12_BARRIER_SYNC_ALL
    } else {
        D3D12_BARRIER_SYNC(a.0 | b.0)
    }
}

/// Conservatively merges two `D3D12_BARRIER_ACCESS` masks.
/// Because `D3D12_BARRIER_ACCESS_COMMON` is `0` (meaning any layout-compatible
/// access), combining `COMMON` with another access MUST keep `COMMON`.
#[inline]
pub(super) fn merge_access(a: D3D12_BARRIER_ACCESS, b: D3D12_BARRIER_ACCESS) -> D3D12_BARRIER_ACCESS {
    if a == D3D12_BARRIER_ACCESS_COMMON || b == D3D12_BARRIER_ACCESS_COMMON {
        return D3D12_BARRIER_ACCESS_COMMON;
    }
    if a.0 == BARRIER_ACCESS_NO_ACCESS_BITS {
        return b;
    }
    if b.0 == BARRIER_ACCESS_NO_ACCESS_BITS {
        return a;
    }
    D3D12_BARRIER_ACCESS(a.0 | b.0)
}

/// Fixed-capacity stack-allocated batch of `D3D12_BUFFER_BARRIER` entries with
/// automatic `ManuallyDrop` cleanup and per-resource deduplication.
pub(super) struct BufferBatch<const N: usize> {
    items: [MaybeUninit<windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_BARRIER>; N],
    raw_ptrs: [usize; N],
    len: usize,
}

impl<const N: usize> BufferBatch<N> {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            items: [const { MaybeUninit::uninit() }; N],
            raw_ptrs: [0; N],
            len: 0,
        }
    }

    /// Pushes a whole-buffer barrier, merging with an existing entry if the
    /// same `ID3D12Resource` pointer is already present in this batch.
    pub(super) fn push(
        &mut self,
        resource: &ID3D12Resource,
        sync_before: D3D12_BARRIER_SYNC,
        sync_after: D3D12_BARRIER_SYNC,
        access_before: D3D12_BARRIER_ACCESS,
        access_after: D3D12_BARRIER_ACCESS,
    ) {
        let raw = resource.as_raw() as usize;
        for i in 0..self.len {
            if self.raw_ptrs[i] == raw {
                // SAFETY: `i < self.len` was initialized in `push`.
                let existing = unsafe { self.items[i].assume_init_mut() };
                existing.SyncBefore = merge_sync(existing.SyncBefore, sync_before);
                existing.SyncAfter = merge_sync(existing.SyncAfter, sync_after);
                existing.AccessBefore = merge_access(existing.AccessBefore, access_before);
                existing.AccessAfter = merge_access(existing.AccessAfter, access_after);
                POSTFX_STATS[1].fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        assert!(self.len < N, "BufferBatch capacity exceeded");
        self.raw_ptrs[self.len] = raw;
        self.items[self.len].write(windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_BARRIER {
            SyncBefore: sync_before,
            SyncAfter: sync_after,
            AccessBefore: access_before,
            AccessAfter: access_after,
            pResource: ManuallyDrop::new(Some(resource.clone())),
            Offset: 0,
            Size: u64::MAX,
        });
        self.len += 1;
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_BARRIER] {
        // SAFETY: `0..self.len` entries were initialized in `push`.
        unsafe { std::slice::from_raw_parts(self.items.as_ptr().cast(), self.len) }
    }
}

impl<const N: usize> Drop for BufferBatch<N> {
    fn drop(&mut self) {
        for item in &mut self.items[..self.len] {
            // SAFETY: each initialized slot holds one `ManuallyDrop::new(Some(resource.clone()))`.
            unsafe {
                let b = item.assume_init_mut();
                ManuallyDrop::drop(&mut b.pResource);
            }
        }
    }
}

/// Fixed-capacity stack-allocated batch of legacy `D3D12_RESOURCE_BARRIER`
/// entries (borrowed COM pointers, matching `host::transition`) with
/// deduplication of redundant `NULL` UAV, per-resource UAV, and aliasing entries.
pub(super) struct LegacyBarrierBatch<const N: usize> {
    items: [MaybeUninit<D3D12_RESOURCE_BARRIER>; N],
    len: usize,
    has_global_uav: bool,
    has_global_alias: bool,
}

impl<const N: usize> LegacyBarrierBatch<N> {
    #[inline]
    pub(super) fn new() -> Self {
        Self {
            items: [const { MaybeUninit::uninit() }; N],
            len: 0,
            has_global_uav: false,
            has_global_alias: false,
        }
    }

    /// Pushes a legacy barrier, eliding duplicate `NULL` UAV, duplicate
    /// per-resource UAV, or duplicate `NULL` aliasing barriers in the batch.
    pub(super) fn push(&mut self, barrier: D3D12_RESOURCE_BARRIER) {
        match barrier.Type {
            D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                // SAFETY: `Type == D3D12_RESOURCE_BARRIER_TYPE_UAV` selects `Anonymous.UAV`.
                let ptr = unsafe { &barrier.Anonymous.UAV }.pResource.as_ref().map_or(0, |r| r.as_raw() as usize);
                if ptr == 0 {
                    if self.has_global_uav {
                        POSTFX_STATS[1].fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    self.has_global_uav = true;
                } else {
                    for i in 0..self.len {
                        // SAFETY: `i < self.len` was initialized in `push`.
                        let existing = unsafe { self.items[i].assume_init_ref() };
                        if existing.Type == D3D12_RESOURCE_BARRIER_TYPE_UAV {
                            // SAFETY: `Type == UAV` selects `Anonymous.UAV`.
                            let e_ptr = unsafe { &existing.Anonymous.UAV }
                                .pResource
                                .as_ref()
                                .map_or(0, |r| r.as_raw() as usize);
                            if e_ptr == ptr {
                                POSTFX_STATS[1].fetch_add(1, Ordering::Relaxed);
                                return;
                            }
                        }
                    }
                }
            }
            D3D12_RESOURCE_BARRIER_TYPE_ALIASING => {
                // SAFETY: `Type == D3D12_RESOURCE_BARRIER_TYPE_ALIASING` selects `Anonymous.Aliasing`.
                let (before, after) = unsafe {
                    let a = &barrier.Anonymous.Aliasing;
                    (
                        a.pResourceBefore.as_ref().map_or(0, |r| r.as_raw() as usize),
                        a.pResourceAfter.as_ref().map_or(0, |r| r.as_raw() as usize),
                    )
                };
                if before == 0 && after == 0 {
                    if self.has_global_alias {
                        POSTFX_STATS[1].fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    self.has_global_alias = true;
                }
            }
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {}
            _ => {}
        }
        assert!(self.len < N, "LegacyBarrierBatch capacity exceeded");
        self.items[self.len].write(barrier);
        self.len += 1;
    }

    #[inline]
    pub(super) fn push_global_aliasing(&mut self) {
        self.push(D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Aliasing: ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                    pResourceBefore: ManuallyDrop::new(None),
                    pResourceAfter: ManuallyDrop::new(None),
                }),
            },
        });
    }

    #[inline]
    pub(super) fn push_global_uav(&mut self) {
        self.push(D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                    pResource: ManuallyDrop::new(None),
                }),
            },
        });
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[D3D12_RESOURCE_BARRIER] {
        // SAFETY: `0..self.len` entries were initialized in `push`.
        unsafe { std::slice::from_raw_parts(self.items.as_ptr().cast(), self.len) }
    }
}

/// Pure hazard-tracking UAV barrier coalescer for verifying duplicate UAV barrier
/// elision, RAW/WAW/WAR dependency preservation, and conservative flushes across
/// `0 -> 1 -> 0` live `VICTORY_AB` phase flips.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BarrierRequest {
    GlobalUav,
    ResourceUav(usize),
}

#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Default)]
pub(super) struct UavCoalescer {
    fast_enabled: bool,
    /// Resources written since the last barrier covering them.
    dirty_writes: Vec<usize>,
    /// Resources read since the last barrier covering them (for WAR tracking).
    dirty_reads: Vec<usize>,
    /// Whether an unknown/aliased write or list start occurred since last global barrier.
    unknown_dirty: bool,
    /// Whether a global UAV barrier has already quieted all prior work.
    global_quiet: bool,
    /// Pending coalesced per-resource UAV barriers awaiting emission.
    pending_uavs: Vec<usize>,
    /// Whether a pending global UAV barrier is queued.
    pending_global: bool,
    /// Count of phase flips (`0 -> 1` or `1 -> 0`) handled conservatively.
    pub(super) phase_flips: u64,
    /// Count of duplicate/no-hazard UAV barriers elided while enabled.
    pub(super) elided: u64,
}

#[cfg_attr(not(test), allow(dead_code))]
impl UavCoalescer {
    pub(super) fn new(fast_enabled: bool) -> Self {
        Self {
            fast_enabled,
            unknown_dirty: true,
            ..Default::default()
        }
    }

    /// Handles a live `VICTORY_AB` phase flip (`0 -> 1` or `1 -> 0`),
    /// conservatively flushing any pending barriers and resetting elision state
    /// so no cross-phase dependency can be dropped.
    pub(super) fn sync_phase(&mut self, fast_enabled: bool) -> Vec<BarrierRequest> {
        if self.fast_enabled == fast_enabled {
            return Vec::new();
        }
        self.fast_enabled = fast_enabled;
        self.phase_flips += 1;
        let flushed = self.flush();
        self.global_quiet = false;
        self.unknown_dirty = true;
        flushed
    }

    /// Records a GPU dispatch/copy accessing `reads` and `writes`.
    /// When `unknown` is `true`, marks global state dirty conservatively.
    pub(super) fn record_work(&mut self, reads: &[usize], writes: &[usize], unknown: bool) {
        if unknown {
            self.unknown_dirty = true;
            self.global_quiet = false;
        }
        if !writes.is_empty() {
            self.global_quiet = false;
            for &w in writes {
                if !self.dirty_writes.contains(&w) {
                    self.dirty_writes.push(w);
                }
            }
        }
        if !reads.is_empty() {
            for &r in reads {
                if !self.dirty_reads.contains(&r) {
                    self.dirty_reads.push(r);
                }
            }
        }
    }

    /// Requests a UAV barrier (either `None` for global `NULL` or `Some(res)`
    /// for a specific resource) before subsequent `next_reads` / `next_writes`.
    /// Returns `true` if a barrier is kept/queued, `false` if elided.
    pub(super) fn request_uav(
        &mut self,
        resource: Option<usize>,
        next_reads: &[usize],
        next_writes: &[usize],
        next_unknown: bool,
    ) -> bool {
        if !self.fast_enabled {
            // Default-OFF path: never elide, clear dirty state on global barrier.
            if resource.is_none() {
                self.dirty_writes.clear();
                self.dirty_reads.clear();
                self.unknown_dirty = false;
                self.pending_global = true;
            } else if let Some(res) = resource
                && !self.pending_uavs.contains(&res)
            {
                self.pending_uavs.push(res);
            }
            return true;
        }

        match resource {
            None => {
                // Global NULL UAV barrier: elide if already globally quiet (duplicate back-to-back)
                // or if known accesses have zero RAW/WAW/WAR hazard.
                if self.global_quiet || self.pending_global {
                    self.elided += 1;
                    return false;
                }
                if !self.unknown_dirty && !next_unknown {
                    let has_raw = next_reads.iter().any(|r| self.dirty_writes.contains(r));
                    let has_waw = next_writes.iter().any(|w| self.dirty_writes.contains(w));
                    let has_war = next_writes.iter().any(|w| self.dirty_reads.contains(w));
                    if !has_raw && !has_waw && !has_war {
                        self.elided += 1;
                        return false;
                    }
                }
                self.pending_global = true;
                self.pending_uavs.clear();
                self.dirty_writes.clear();
                self.dirty_reads.clear();
                self.unknown_dirty = false;
                self.global_quiet = true;
                true
            }
            Some(res) => {
                if self.global_quiet || self.pending_global {
                    self.elided += 1;
                    return false;
                }
                let wrote_res = self.dirty_writes.contains(&res);
                let read_res = self.dirty_reads.contains(&res);
                let next_reads_res = next_reads.contains(&res) || next_unknown;
                let next_writes_res = next_writes.contains(&res) || next_unknown;
                let hazard = self.unknown_dirty
                    || (wrote_res && (next_reads_res || next_writes_res))
                    || (read_res && next_writes_res);
                if !hazard {
                    self.elided += 1;
                    return false;
                }
                if self.pending_uavs.contains(&res) {
                    self.elided += 1;
                    return false;
                }
                self.pending_uavs.push(res);
                self.dirty_writes.retain(|&w| w != res);
                self.dirty_reads.retain(|&r| r != res);
                true
            }
        }
    }

    /// Flushes all pending deduplicated barriers in a single batch.
    pub(super) fn flush(&mut self) -> Vec<BarrierRequest> {
        let mut out = Vec::new();
        if self.pending_global {
            out.push(BarrierRequest::GlobalUav);
            self.pending_global = false;
            self.pending_uavs.clear();
            return out;
        }
        for res in self.pending_uavs.drain(..) {
            out.push(BarrierRequest::ResourceUav(res));
        }
        out
    }
}
