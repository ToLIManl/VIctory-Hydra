//! W6 Cascade Shadows, Local Shadows & Depth Prepass `ExecuteIndirect` Multi-Draw
//! Coalescer + Wide 16-Source Batcher (`VICTORY_W6_SHADOW_MDI=1`, default `0` / OFF,
//! live `VICTORY_AB`).
//!
//! Designed specifically around NVIDIA D3D12 command-signature hardware constraints
//! (`w3_audit_and_fix.md` Issue B):
//! 1. **100% Hardware MDI (`pRootSignature == NULL`) for Solo Calls:** Call #0 is
//!    always placed as an unprefixed 32-byte V1 record (with full `(source, offset, kind)`
//!    deduplication) and held with the `pRootSignature == NULL` V1 command signature.
//!    The `~85%` of frame calls that do not join a neighbor flush directly via V1
//!    with zero prefix writes and zero driver state-unrolling microcode.
//! 2. **Lazy `1 -> 2` Promotion:** Only when Call #1 arrives with the same `HostPipeline`,
//!    zero intervening recorded list commands, matching stack [`W6Guard`], and differing
//!    root constants / root CBVs does [`crate::indirect::batch::Table::promote_w6_pair`]
//!    upgrade `[Call #0, Call #1]` into a contiguous `W6Signature` run. If Call #1's
//!    captured constants/CBVs also match Call #0's (`matches_solo_prefix`), the run
//!    extends on pure hardware V1 (`pRootSignature == NULL`, `step == 32`).
//! 3. **Zero Per-Draw Heap Allocations:** [`W6Guard`] (`Copy`) and [`W6Capture`] use
//!    fixed inline arrays (`<= 8` RTVs/CBVs/root views, `<= 64` user-data dwords),
//!    eliminating the `15,000-22,000` `Vec` heap allocations/frame of legacy V2.
//! 4. **Per-List 16-Source MRU (`W6LocalCopies`):** Eliminates cross-thread thrashing
//!    of the global 4-entry `ARGUMENT_COPIES` MRU across `THIN` worker threads.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::sync::{Arc, Mutex, Weak};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::{IndexView, Root, VertexView};
use crate::host::{AddressHash, HostList};
use crate::indirect::batch::{JOBS_W6, PREFIX_DWORDS_W6, SLOT, SOURCES_W6, SoloTicket, words};
use crate::pipeline::host::{HostPipeline, RootViewBinding};
use crate::shadow::Shadow;

pub(crate) const MAX_W6_TARGETS: usize = 8;
pub(crate) const MAX_W6_ACTIVE_VBS: usize = 8;
pub(crate) const MAX_W6_ROOT_VIEWS: usize = 8;
pub(crate) const MAX_W6_CBVS: usize = 8;
pub(crate) const MAX_W6_UD_DWORDS: usize = 64;
pub(crate) const MAX_W6_PREFIX_DWORDS: usize = MAX_W6_CBVS * 2 + MAX_W6_UD_DWORDS;

/// Per-`draw::State` 16-way MRU of indirect argument `Shadow` buffers, preventing
/// concurrent `THIN` worker threads from evicting Cascade Shadow / Depth Prepass
/// argument buffers (`418`, `4792`, `83413`) mid-pass.
pub(crate) struct W6LocalCopies {
    entries: [(u64, Option<Weak<Shadow>>); SOURCES_W6],
}

impl Default for W6LocalCopies {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| (0, None)),
        }
    }
}

impl W6LocalCopies {
    /// Moves `shadow` to MRU slot 0 in place with zero heap allocations.
    #[inline]
    pub(crate) fn note(&mut self, shadow: &Arc<Shadow>) {
        let id = shadow.id();
        if id == 0 {
            return;
        }
        if self.entries[0].0 == id
            && self.entries[0]
                .1
                .as_ref()
                .is_some_and(|w| w.strong_count() > 0)
        {
            return;
        }
        let pos = self
            .entries
            .iter()
            .position(|(eid, _)| *eid == id)
            .or_else(|| {
                self.entries.iter().position(|(eid, w)| {
                    *eid == 0 || w.as_ref().is_none_or(|wk| wk.strong_count() == 0)
                })
            })
            .unwrap_or(SOURCES_W6 - 1);
        for k in (1..=pos).rev() {
            self.entries.swap(k, k - 1);
        }
        self.entries[0] = (id, Some(Arc::downgrade(shadow)));
    }

    /// Populates `out` (reusing its heap capacity) with live per-list MRU copies
    /// followed by `global` fallback copies, excluding `first_id`.
    pub(crate) fn fill_recent(
        &self,
        first_id: u64,
        global: &[(u64, ID3D12Resource)],
        out: &mut Vec<(u64, ID3D12Resource)>,
    ) {
        out.clear();
        for (id, weak) in &self.entries {
            if out.len() + 1 >= SOURCES_W6 {
                return;
            }
            if *id == 0 || *id == first_id || out.iter().any(|(seen, _)| *seen == *id) {
                continue;
            }
            if let Some(upgraded) = weak.as_ref().and_then(Weak::upgrade) {
                out.push((*id, upgraded.buffer.clone()));
            }
        }
        for (id, buf) in global {
            if out.len() + 1 >= SOURCES_W6 {
                return;
            }
            if *id == 0 || *id == first_id || out.iter().any(|(seen, _)| *seen == *id) {
                continue;
            }
            out.push((*id, buf.clone()));
        }
    }

    #[cfg(test)]
    fn ids(&self) -> Vec<u64> {
        self.entries
            .iter()
            .filter_map(|&(id, _)| (id != 0).then_some(id))
            .collect()
    }

    #[cfg(test)]
    fn note_id_for_test(&mut self, id: u64) {
        if id == 0 || self.entries[0].0 == id {
            return;
        }
        let pos = self
            .entries
            .iter()
            .position(|(eid, _)| *eid == id)
            .or_else(|| self.entries.iter().position(|(eid, _)| *eid == 0))
            .unwrap_or(SOURCES_W6 - 1);
        for k in (1..=pos).rev() {
            self.entries.swap(k, k - 1);
        }
        self.entries[0] = (id, None);
    }
}

/// Zero-allocation stack invariant guard (`Copy`) for an active W6 indirect run.
/// Verifies that every non-constant / non-root-CBV binding (including IA vertex/index
/// views, which never change across same-PSO RAGE 9 indirect runs) is identical.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct W6Guard {
    pub(crate) pso_raw: usize,
    pub(crate) root_raw: usize,
    pub(crate) kind: u32,
    pub(crate) heaps: [usize; 2],
    pub(crate) topology: u32,
    pub(crate) sample_mask: Option<u64>,
    pub(crate) rests: u64,
    pub(crate) depth: usize,
    pub(crate) depth_state: u32,
    pub(crate) slots: u32,
    pub(crate) vertex_len: u8,
    pub(crate) vertex_active: [(u8, VertexView); MAX_W6_ACTIVE_VBS],
    pub(crate) index: IndexView,
    pub(crate) targets_len: u8,
    pub(crate) targets: [usize; MAX_W6_TARGETS],
    pub(crate) root_srvs_len: u8,
    pub(crate) root_srvs: [(u8, Option<u64>); MAX_W6_ROOT_VIEWS],
    pub(crate) root_uavs_len: u8,
    pub(crate) root_uavs: [(u8, Option<u64>); MAX_W6_ROOT_VIEWS],
}

#[inline]
pub(crate) fn is_internal_srv_slot(slot: u8) -> bool {
    matches!(
        slot,
        victory_shader::emit::SLOT_CODE_TABLE
            | victory_shader::emit::SLOT_STRIDES
            | victory_shader::emit::SLOT_TABLE_STRIDES
            | victory_shader::emit::SLOT_SHIFTS
            | victory_shader::emit::SLOT_VIEW_ADDRESSES
            | victory_shader::emit::SLOT_VIEW_REMAP
    )
}

/// Whether `p` is eligible for W6 multi-draw / multi-dispatch coalescing
/// (excludes BVH builders, mirror/ambient stand-ins, raw address-space shaders,
/// and diagnostic fault/counter UAVs).
pub(crate) fn pipeline_supports_w6(p: &HostPipeline) -> bool {
    if p.has_bvh() || p.slots.count_ones() as usize > MAX_W6_ACTIVE_VBS {
        return false;
    }
    for stage in &p.stages {
        if stage.shader.mirror.is_some() || stage.shader.ambient.is_some() {
            return false;
        }
        if stage.root_srvs.iter().any(|b| {
            b.slot == victory_shader::emit::SLOT_MEMORY
                || (victory_shader::emit::SLOT_TLAS_BASE..=victory_shader::emit::SLOT_TLAS_MAX)
                    .contains(&b.slot)
        }) {
            return false;
        }
        if stage.root_uavs.iter().any(|b| {
            matches!(
                b.slot,
                victory_shader::emit::SLOT_PAIR_MISSES
                    | victory_shader::emit::SLOT_MEET
                    | victory_shader::emit::SLOT_FAULTS
                    | victory_shader::emit::SLOT_SAMPLED
            )
        }) {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub(super) fn capture_guard(
    list: &HostList,
    p: &HostPipeline,
    kind: u32,
    heaps: [usize; 2],
    topology: u32,
    sample_mask: Option<u64>,
    depth: usize,
    depth_state: u32,
    targets_slice: &[usize],
    vertex_all: &[VertexView; 32],
    index_view: IndexView,
    roots: &[Root],
) -> Option<W6Guard> {
    if !pipeline_supports_w6(p) || targets_slice.len() > MAX_W6_TARGETS {
        return None;
    }
    let compute = kind == 2;
    let mut targets = [0usize; MAX_W6_TARGETS];
    if !compute {
        targets[..targets_slice.len()].copy_from_slice(targets_slice);
    }
    let mut vertex_active = [(0u8, VertexView::default()); MAX_W6_ACTIVE_VBS];
    let mut vertex_len = 0usize;
    if kind == 0 || kind == 1 {
        let mut mask = p.slots;
        while mask != 0 {
            let slot = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            if vertex_len >= MAX_W6_ACTIVE_VBS {
                return None;
            }
            vertex_active[vertex_len] = (slot as u8, vertex_all[slot]);
            vertex_len += 1;
        }
    }
    let mut root_srvs = [(0u8, None); MAX_W6_ROOT_VIEWS];
    let mut srv_len = 0usize;
    let mut root_uavs = [(0u8, None); MAX_W6_ROOT_VIEWS];
    let mut uav_len = 0usize;
    for stage in &p.stages {
        for &RootViewBinding { slot, .. } in &stage.root_srvs {
            if is_internal_srv_slot(slot) {
                continue;
            }
            if srv_len >= MAX_W6_ROOT_VIEWS {
                return None;
            }
            let addr = match roots.get(usize::from(slot)) {
                Some(&Root::View(a)) => Some(a),
                _ => None,
            };
            root_srvs[srv_len] = (slot, addr);
            srv_len += 1;
        }
        for &RootViewBinding { slot, .. } in &stage.root_uavs {
            if uav_len >= MAX_W6_ROOT_VIEWS {
                return None;
            }
            let addr = match roots.get(usize::from(slot)) {
                Some(&Root::View(a)) => Some(a),
                _ => None,
            };
            root_uavs[uav_len] = (slot, addr);
            uav_len += 1;
        }
    }
    Some(W6Guard {
        pso_raw: p.pso.as_raw() as usize,
        root_raw: p.root.as_raw() as usize,
        kind,
        heaps,
        topology: if compute { 0 } else { topology },
        sample_mask: if compute { None } else { sample_mask },
        rests: if compute { 0 } else { list.rests() },
        depth: if compute { 0 } else { depth },
        depth_state: if compute { 0 } else { depth_state },
        slots: if kind == 0 || kind == 1 { p.slots } else { 0 },
        vertex_len: vertex_len as u8,
        vertex_active,
        index: if kind == 1 { index_view } else { IndexView::default() },
        targets_len: if compute { 0 } else { targets_slice.len() as u8 },
        targets,
        root_srvs_len: srv_len as u8,
        root_srvs,
        root_uavs_len: uav_len as u8,
        root_uavs,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn guard_matches(
    guard: &W6Guard,
    list: &HostList,
    p: &HostPipeline,
    kind: u32,
    host_pipeline: usize,
    host_roots: [usize; 2],
    heaps: [usize; 2],
    topology: u32,
    sample_mask: Option<u64>,
    depth: usize,
    depth_state: u32,
    targets_slice: &[usize],
    vertex_all: &[VertexView; 32],
    index_view: IndexView,
    roots: &[Root],
) -> bool {
    let compute = kind == 2;
    if guard.pso_raw != p.pso.as_raw() as usize
        || guard.root_raw != p.root.as_raw() as usize
        || guard.kind != kind
        || guard.heaps != heaps
        || host_pipeline != guard.pso_raw
        || host_roots[usize::from(compute)] != guard.root_raw
    {
        return false;
    }
    if !compute {
        if guard.topology != topology
            || guard.sample_mask != sample_mask
            || guard.rests != list.rests()
            || guard.depth != depth
            || guard.depth_state != depth_state
            || usize::from(guard.targets_len) != targets_slice.len()
            || &guard.targets[..targets_slice.len()] != targets_slice
        {
            return false;
        }
        if kind == 0 || kind == 1 {
            if guard.slots != p.slots {
                return false;
            }
            for &(slot, ref expected_vb) in &guard.vertex_active[..usize::from(guard.vertex_len)] {
                if &vertex_all[usize::from(slot)] != expected_vb {
                    return false;
                }
            }
        }
        if kind == 1 && guard.index != index_view {
            return false;
        }
    }
    let mut srv_i = 0usize;
    let mut uav_i = 0usize;
    for stage in &p.stages {
        for &RootViewBinding { slot, .. } in &stage.root_srvs {
            if is_internal_srv_slot(slot) {
                continue;
            }
            let addr = match roots.get(usize::from(slot)) {
                Some(&Root::View(a)) => Some(a),
                _ => None,
            };
            if srv_i >= usize::from(guard.root_srvs_len) || guard.root_srvs[srv_i] != (slot, addr) {
                return false;
            }
            srv_i += 1;
        }
        for &RootViewBinding { slot, .. } in &stage.root_uavs {
            let addr = match roots.get(usize::from(slot)) {
                Some(&Root::View(a)) => Some(a),
                _ => None,
            };
            if uav_i >= usize::from(guard.root_uavs_len) || guard.root_uavs[uav_i] != (slot, addr) {
                return false;
            }
            uav_i += 1;
        }
    }
    srv_i == usize::from(guard.root_srvs_len) && uav_i == usize::from(guard.root_uavs_len)
}

/// Stack-allocated per-draw root-CBV & user-data capture buffer (`ZERO` `Vec` fields).
pub(crate) struct W6Capture {
    pub(crate) active: bool,
    pub(crate) ok: bool,
    cbvs_len: u8,
    cbvs: [u64; MAX_W6_CBVS],
    ud_len: u8,
    ud: [u32; MAX_W6_UD_DWORDS],
    prefix_len: u8,
    prefix: [u32; MAX_W6_PREFIX_DWORDS],
    solo_prefix_len: u8,
    solo_prefix: [u32; MAX_W6_PREFIX_DWORDS],
    pub(crate) solo_ticket: Option<SoloTicket>,
    pub(crate) promoted: bool,
}

impl Default for W6Capture {
    fn default() -> Self {
        Self {
            active: false,
            ok: false,
            cbvs_len: 0,
            cbvs: [0; MAX_W6_CBVS],
            ud_len: 0,
            ud: [0; MAX_W6_UD_DWORDS],
            prefix_len: 0,
            prefix: [0; MAX_W6_PREFIX_DWORDS],
            solo_prefix_len: 0,
            solo_prefix: [0; MAX_W6_PREFIX_DWORDS],
            solo_ticket: None,
            promoted: false,
        }
    }
}

impl W6Capture {
    #[inline]
    pub(crate) fn begin(&mut self) {
        self.active = true;
        self.ok = true;
        self.cbvs_len = 0;
        self.ud_len = 0;
        self.prefix_len = 0;
    }

    #[inline]
    pub(crate) fn fail(&mut self) {
        if self.active {
            self.ok = false;
        }
    }

    #[inline]
    pub(crate) fn push_cbv(&mut self, gpu: u64) {
        let idx = usize::from(self.cbvs_len);
        if idx < MAX_W6_CBVS {
            self.cbvs[idx] = gpu;
            self.cbvs_len += 1;
        } else {
            self.ok = false;
        }
    }

    #[inline]
    pub(crate) fn push_ud(&mut self, values: &[u32]) {
        let start = usize::from(self.ud_len);
        let Some(end) = start.checked_add(values.len()) else {
            self.ok = false;
            return;
        };
        if end <= MAX_W6_UD_DWORDS {
            self.ud[start..end].copy_from_slice(values);
            self.ud_len = end as u8;
        } else {
            self.ok = false;
        }
    }

    #[inline]
    pub(crate) fn finish(&mut self, expected_dwords: u32) -> bool {
        self.active = false;
        if !self.ok {
            return false;
        }
        let cbv_dwords = usize::from(self.cbvs_len) * 2;
        let ud_dwords = usize::from(self.ud_len);
        let total = cbv_dwords + ud_dwords;
        if total > MAX_W6_PREFIX_DWORDS || total as u32 != expected_dwords {
            return false;
        }
        for (i, &cbv) in self.cbvs[..usize::from(self.cbvs_len)].iter().enumerate() {
            self.prefix[i * 2] = cbv as u32;
            self.prefix[i * 2 + 1] = (cbv >> 32) as u32;
        }
        self.prefix[cbv_dwords..total].copy_from_slice(&self.ud[..ud_dwords]);
        self.prefix_len = total as u8;
        true
    }

    #[inline]
    pub(crate) fn save_solo(&mut self, ticket: SoloTicket) {
        let len = usize::from(self.prefix_len);
        self.solo_prefix[..len].copy_from_slice(&self.prefix[..len]);
        self.solo_prefix_len = self.prefix_len;
        self.solo_ticket = Some(ticket);
        self.promoted = false;
    }

    #[inline]
    pub(crate) fn prefix(&self) -> &[u32] {
        &self.prefix[..usize::from(self.prefix_len)]
    }

    #[inline]
    pub(crate) fn solo_prefix(&self) -> &[u32] {
        &self.solo_prefix[..usize::from(self.solo_prefix_len)]
    }

    #[inline]
    pub(crate) fn matches_solo_prefix(&self) -> bool {
        self.prefix_len == self.solo_prefix_len && self.prefix() == self.solo_prefix()
    }

    #[inline]
    pub(crate) fn clear_run(&mut self) {
        self.active = false;
        self.solo_ticket = None;
        self.promoted = false;
        self.solo_prefix_len = 0;
    }
}

/// Per-`draw::State` W6 coalescer & wide-batch state.
#[derive(Default)]
pub(crate) struct W6State {
    pub(crate) capture: W6Capture,
    pub(crate) guard: Option<W6Guard>,
    pub(crate) local_copies: W6LocalCopies,
    /// Reusable buffer list passed to `open_batch_w6` (~1-2 times per list, 0 per-draw allocs).
    pub(crate) scratch_sources: Vec<(u64, ID3D12Resource)>,
}

impl W6State {
    #[inline]
    pub(crate) fn reset_run(&mut self) {
        self.capture.clear_run();
        self.guard = None;
    }

    #[inline]
    pub(crate) fn reset_recording(&mut self) {
        self.capture = W6Capture::default();
        self.guard = None;
        self.scratch_sources.clear();
        // Keep `local_copies` across recordings on the same `State` so the list's
        // recurring shadow/prepass buffers stay warm in MRU!
    }
}

pub(crate) struct W6Signature {
    pub(crate) sig: ID3D12CommandSignature,
    pub(crate) stride: u32,
    pub(crate) prefix_dwords: u32,
}

/// Builds lean W6 indirect argument descriptors (`CONSTANT_BUFFER_VIEW`, `CONSTANT`,
/// and Action only — omitting `VERTEX_BUFFER_VIEW` / `INDEX_BUFFER_VIEW` since IA never
/// changes across same-PSO RAGE 9 indirect pairs). Returns `None` when `prefix_dwords == 0`
/// so zero-constant pipelines join directly via hardware-fast V1 (`pRootSignature == NULL`).
pub(crate) fn build_w6_argument_descs(
    cbv_params: &[u32],
    user_data_params: &[(u32, u32)],
    kind: u32,
) -> Option<(Vec<D3D12_INDIRECT_ARGUMENT_DESC>, u32, u32)> {
    if !matches!(kind, 0 | 1 | 2 | 10) || cbv_params.len() > MAX_W6_CBVS {
        return None;
    }
    let action_words = words(kind)?;
    let mut args = Vec::with_capacity(cbv_params.len() + user_data_params.len() + 1);
    let mut prefix_dwords = 0u32;
    let mut ud_total = 0u32;
    for &param in cbv_params {
        args.push(D3D12_INDIRECT_ARGUMENT_DESC {
            Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW,
            Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                ConstantBufferView: D3D12_INDIRECT_ARGUMENT_DESC_0_2 {
                    RootParameterIndex: param,
                },
            },
        });
        prefix_dwords = prefix_dwords.checked_add(2)?;
    }
    for &(param, dwords) in user_data_params {
        if dwords > 0 {
            args.push(D3D12_INDIRECT_ARGUMENT_DESC {
                Type: D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT,
                Anonymous: D3D12_INDIRECT_ARGUMENT_DESC_0 {
                    Constant: D3D12_INDIRECT_ARGUMENT_DESC_0_1 {
                        RootParameterIndex: param,
                        DestOffsetIn32BitValues: 0,
                        Num32BitValuesToSet: dwords,
                    },
                },
            });
            ud_total = ud_total.checked_add(dwords)?;
            prefix_dwords = prefix_dwords.checked_add(dwords)?;
        }
    }
    if prefix_dwords == 0
        || ud_total > MAX_W6_UD_DWORDS as u32
        || prefix_dwords > (MAX_W6_PREFIX_DWORDS as u32).min(PREFIX_DWORDS_W6)
    {
        return None;
    }
    args.push(D3D12_INDIRECT_ARGUMENT_DESC {
        Type: D3D12_INDIRECT_ARGUMENT_TYPE(kind as i32),
        ..Default::default()
    });
    let total_bytes = prefix_dwords.checked_add(action_words)?.checked_mul(4)?;
    let stride = total_bytes.checked_next_multiple_of(16)?;
    if stride > (JOBS_W6 * SLOT) / 2 {
        return None;
    }
    Some((args, stride, prefix_dwords))
}

/// Returns the expected prefix dword count `(cbvs * 2 + user_data)` for `p` when
/// `pipeline_supports_w6(p)` holds (`0` when `p` has no root CBVs or root constants).
pub(crate) fn expected_prefix_dwords(p: &HostPipeline) -> Option<u32> {
    if !pipeline_supports_w6(p) {
        return None;
    }
    let mut cbvs = 0usize;
    let mut ud = 0u32;
    for stage in &p.stages {
        cbvs += stage.root_cbvs.len();
        if let Some((_, dwords)) = stage.user_data {
            ud = ud.checked_add(dwords)?;
        }
    }
    if cbvs > MAX_W6_CBVS || ud > MAX_W6_UD_DWORDS as u32 {
        return None;
    }
    Some((cbvs as u32) * 2 + ud)
}

/// O(1) TLS-cached W6 `ID3D12CommandSignature` lookup keyed by `(pso, root, kind)`.
/// Checks the thread-local hash map *before* walking `p.stages`, and caches negative
/// (`None`) entries too so unsupported or zero-constant PSOs pay O(1) on repeat calls.
pub(crate) fn host_signature_w6(p: &HostPipeline, kind: u32) -> Option<&'static W6Signature> {
    type Key = (usize, usize, u32);
    type FastMap = HashMap<Key, Option<&'static W6Signature>, BuildHasherDefault<AddressHash>>;
    static MADE: Mutex<Option<FastMap>> = Mutex::new(None);
    thread_local! {
        static CACHE: RefCell<FastMap> = RefCell::new(FastMap::default());
    }
    let key = (p.pso.as_raw() as usize, p.root.as_raw() as usize, kind);
    if let Ok(Some(cached)) = CACHE.try_with(|cache| cache.borrow().get(&key).copied()) {
        return cached;
    }
    let resolved = {
        let mut guard = MADE.lock().unwrap_or_else(|e| e.into_inner());
        let map = guard.get_or_insert_with(FastMap::default);
        if let Some(&existing) = map.get(&key) {
            existing
        } else {
            let built = if pipeline_supports_w6(p) {
                let mut cbv_params = [0u32; MAX_W6_CBVS];
                let mut cbv_len = 0usize;
                let mut ud_params = [(0u32, 0u32); 4];
                let mut ud_len = 0usize;
                let mut fits = true;
                for stage in &p.stages {
                    for b in &stage.root_cbvs {
                        if cbv_len < MAX_W6_CBVS {
                            cbv_params[cbv_len] = b.param;
                            cbv_len += 1;
                        } else {
                            fits = false;
                        }
                    }
                    if let Some((param, dwords)) = stage.user_data
                        && dwords > 0
                    {
                        if ud_len < ud_params.len() {
                            ud_params[ud_len] = (param, dwords);
                            ud_len += 1;
                        } else {
                            fits = false;
                        }
                    }
                }
                fits.then(|| {
                    build_w6_argument_descs(&cbv_params[..cbv_len], &ud_params[..ud_len], kind)
                })
                .flatten()
                .and_then(|(args, stride, prefix_dwords)| {
                    let desc = D3D12_COMMAND_SIGNATURE_DESC {
                        ByteStride: stride,
                        NumArgumentDescs: args.len() as u32,
                        pArgumentDescs: args.as_ptr(),
                        NodeMask: 0,
                    };
                    let mut signature: Option<ID3D12CommandSignature> = None;
                    // SAFETY: `args` outlives `CreateCommandSignature` and `prefix_dwords > 0`
                    // guarantees at least one root argument referencing `&p.root`.
                    let res = unsafe {
                        crate::host::host()?.device.CreateCommandSignature(
                            &desc,
                            Some(&p.root),
                            &mut signature,
                        )
                    };
                    if let Err(e) = res {
                        tracing::warn!(
                            error = %e,
                            kind,
                            stride,
                            "W6 indirect command signature refused"
                        );
                        return None;
                    }
                    let leaked: &'static W6Signature = Box::leak(Box::new(W6Signature {
                        sig: signature?,
                        stride,
                        prefix_dwords,
                    }));
                    Some(leaked)
                })
            } else {
                None
            };
            map.insert(key, built);
            built
        }
    };
    let _ = CACHE.try_with(|cache| {
        cache.borrow_mut().insert(key, resolved);
    });
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w6_argument_descs_omit_ia_align_to_16_and_reject_empty_prefixes() {
        // Zero root args -> `None` so pure V1 (`pRootSignature == NULL`) handles it.
        assert!(build_w6_argument_descs(&[], &[], 10).is_none());
        assert!(build_w6_argument_descs(&[], &[(0, 0)], 1).is_none());

        // Cascade shadow `DrawIndexed` (`VS_OctaVsplitWindOrtho + PS_OctaOrthoVSplit`):
        // 16 VS dwords + 16 PS dwords + 5 DrawIndexed words = 37 dwords (148B) -> 160B stride,
        // 3 descriptors (`CONSTANT`, `CONSTANT`, `DRAW_INDEXED` — zero VBV/IBV!).
        let (descs, stride, prefix_dwords) =
            build_w6_argument_descs(&[], &[(0, 16), (3, 16)], 1).expect("shadow draw_indexed");
        assert_eq!(descs.len(), 3);
        assert_eq!(prefix_dwords, 32);
        assert_eq!(stride, 160);
        assert_eq!(descs[0].Type, D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT);
        assert_eq!(descs[1].Type, D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT);
        assert_eq!(descs[2].Type, D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED);

        // Depth prepass / Cascade shadow `DispatchMesh` (`kind = 10`):
        // 1 root CBV (2 dwords, 8B-aligned at offset 0!) + 16 MS dwords + 3 DispatchMesh words
        // = 21 dwords (84B) -> 96B stride.
        let (mesh_descs, mesh_stride, mesh_prefix) =
            build_w6_argument_descs(&[1], &[(0, 16)], 10).expect("shadow mesh");
        assert_eq!(mesh_descs.len(), 3);
        assert_eq!(mesh_prefix, 18);
        assert_eq!(mesh_stride, 96);
        assert_eq!(
            mesh_descs[0].Type,
            D3D12_INDIRECT_ARGUMENT_TYPE_CONSTANT_BUFFER_VIEW
        );
    }

    #[test]
    fn w6_capture_packs_stack_prefix_and_detects_identical_solo_prefixes() {
        let mut cap = W6Capture::default();
        cap.begin();
        cap.push_cbv(0x0000_0002_8000_0100);
        cap.push_ud(&[0xaa, 0xbb, 0xcc, 0xdd]);
        assert!(cap.finish(6));
        assert_eq!(cap.prefix(), &[0x8000_0100, 0x2, 0xaa, 0xbb, 0xcc, 0xdd]);

        let ticket = SoloTicket::Unique {
            job: 0,
            key: (0, 0, 10),
            rel: 0,
        };
        cap.save_solo(ticket);
        assert_eq!(cap.solo_ticket, Some(ticket));

        // Next draw with identical CBV + UD matches `solo_prefix` (can stay on V1!).
        cap.begin();
        cap.push_cbv(0x0000_0002_8000_0100);
        cap.push_ud(&[0xaa, 0xbb, 0xcc, 0xdd]);
        assert!(cap.finish(6));
        assert!(cap.matches_solo_prefix());

        // Next draw with updated batch constant offset differs -> triggers `1 -> 2` promotion.
        cap.begin();
        cap.push_cbv(0x0000_0002_8000_0100);
        cap.push_ud(&[0xaa, 0xbb, 0xcc, 0xee]);
        assert!(cap.finish(6));
        assert!(!cap.matches_solo_prefix());

        // Overflowing stack UD buffer fails cleanly without panicking or allocating.
        cap.begin();
        cap.push_ud(&[1u32; MAX_W6_UD_DWORDS + 1]);
        assert!(!cap.finish((MAX_W6_UD_DWORDS + 1) as u32));
    }

    #[test]
    fn w6_local_copies_mru_retains_16_sources_and_promotes_hot_buffers() {
        let mut mru = W6LocalCopies::default();
        for id in 1..=16 {
            mru.note_id_for_test(id);
        }
        assert_eq!(mru.ids().len(), 16);
        assert_eq!(mru.ids()[0], 16);
        assert_eq!(mru.ids()[15], 1);

        // Touching Cascade Shadow buffer `2` promotes it to MRU slot 0 so inserting `99`
        // evicts `1` (LRU) while keeping `2` resident.
        mru.note_id_for_test(2);
        assert_eq!(mru.ids()[0], 2);
        mru.note_id_for_test(99);
        let ids = mru.ids();
        assert_eq!(ids[0], 99);
        assert!(ids.contains(&2));
        assert!(!ids.contains(&1));
    }
}
