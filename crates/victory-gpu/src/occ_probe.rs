//! S5 Occlusion Probe (`VICTORY_OCC_PROBE=1`, default OFF — measurement only,
//! hides NOTHING and never modifies or skips any draw call).
//!
//! Measures two ground-truth signals asynchronously with zero CPU stalls:
//! 1. **Already-zeroed `ExecuteIndirect` census (`indirect.rs` + `host.rs`):**
//!    When `VICTORY_OCC_PROBE=1`, instruments the indirect clamp compute shaders
//!    to atomically count total draw/mesh indirect records (`budget` byte offset
//!    `20`) and records whose GPU-written arguments are already zero
//!    (`want.x == 0 || want.y == 0` for `DRAW`/`INDEXED`, or `x == 0` for `MESH`;
//!    `budget` byte offset `24`), read back asynchronously after GPU completion.
//!    When `VICTORY_OCC_PROBE=0`, stock HLSL/DXBC is untouched byte-for-byte.
//! 2. **Hardware `D3D12_QUERY_TYPE_BINARY_OCCLUSION` on Direct command lists:**
//!    Allocates bounded contiguous chunks from a single shared
//!    `ID3D12QueryHeap(D3D12_QUERY_HEAP_TYPE_OCCLUSION)` + persistently mapped
//!    `READBACK` ring buffer, strictly on `D3D12_COMMAND_LIST_TYPE_DIRECT` lists
//!    (never Compute/Copy). Wraps geometry draws (`depth != 0 && !is_clear`) with
//!    paired `BeginQuery` -> draw -> `EndQuery` via an RAII guard, resolves only
//!    recorded ranges at `HostList::close()`, and harvests results asynchronously
//!    when the GPU flight lands (`Detached::release_scratch`), quarantining freed
//!    chunks until all queued submissions complete.
//!
//! Reports 1 Hz diagnostics with the `[S5:OCC_PROBE]` prefix.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// Number of `PassBucket` variants.
pub(crate) const NUM_BUCKETS: usize = 5;

/// Slots per contiguous chunk allocated to a Direct `HostList`.
pub(crate) const CHUNK_SLOTS: u32 = 128;

/// Total chunks in the global occlusion query ring (`1024 * 128 = 131_072` slots,
/// `1 MiB` readback buffer — 4x headroom for ~8,000 draws/frame * 4 frames in flight).
pub(crate) const NUM_CHUNKS: u32 = 1024;

/// Total query slots in the global `ID3D12QueryHeap` and `READBACK` buffer.
pub(crate) const RING_SLOTS: u32 = NUM_CHUNKS * CHUNK_SLOTS;

/// Per-list cap on binary occlusion queries so a pathological list cannot drain the ring.
pub(crate) const MAX_QUERIES_PER_LIST: u32 = 4096;

/// Byte offset inside `HostList`'s indirect `budget` buffer for total draw/mesh indirects.
pub(crate) const BUDGET_OFF_TOTAL: u64 = 20;
/// Byte offset inside `HostList`'s indirect `budget` buffer for already-zeroed indirects.
pub(crate) const BUDGET_OFF_ZERO: u64 = 24;
/// Byte count copied from `card_budget` to mapped `budget` starting at offset `4` when probing
/// (words `1..7` = `24` bytes vs stock words `1..5` = `16` bytes).
pub(crate) const CARD_BUDGET_COPY_BYTES: u64 = 24;

/// Render pass bucket for per-draw binary occlusion & CPU thin-time attribution.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PassBucket {
    ShadowCascade = 0,
    DepthPrepass = 1,
    GBuffer = 2,
    Transparent = 3,
    Other = 4,
}

impl PassBucket {
    #[inline]
    pub(crate) const fn index(self) -> usize {
        self as usize
    }
}

/// Parses `VICTORY_OCC_PROBE` environment variable text (default OFF).
pub(crate) fn parse_flag(val: Option<&str>) -> bool {
    let Some(s) = val else {
        return false;
    };
    let t = s.trim();
    t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
}

/// Whether `VICTORY_OCC_PROBE=1` is enabled (default OFF `false`, cached in `OnceLock`).
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = parse_flag(std::env::var("VICTORY_OCC_PROBE").ok().as_deref());
        if enabled {
            tracing::info!(
                "VICTORY_OCC_PROBE on: measuring zero-indirect & hardware binary occlusion queries (read-only, no culling)"
            );
        }
        enabled
    })
}

/// Captures `Instant::now()` only when `VICTORY_OCC_PROBE=1`; zero overhead when OFF.
#[inline]
pub(crate) fn now_if_on() -> Option<Instant> {
    if on() { Some(Instant::now()) } else { None }
}

/// Geometry draw eligibility filter: requires a bound depth target (`depth != 0`)
/// and excludes clears / fullscreen single-triangle utility draws.
#[inline]
pub(crate) const fn should_probe_draw(has_depth: bool, is_clear: bool) -> bool {
    has_depth && !is_clear
}

/// Returns true when viewport dimensions match a shadow map / cascade target
/// (square or power-of-two atlas like `1024x1024`, `2048x2048`, `4096x2048`).
#[inline]
pub(crate) const fn is_shadow_viewport(vp_w: u32, vp_h: u32) -> bool {
    vp_w > 0 && vp_h > 0 && (vp_w == vp_h || (vp_w.is_power_of_two() && vp_h.is_power_of_two()))
}

/// Classifies a geometry draw into a `PassBucket` using zero-allocation numeric state.
#[inline]
pub(crate) const fn classify_pass(
    target_count: usize,
    has_depth: bool,
    depth_read_only: bool,
    writes_depth: bool,
    vp_w: u32,
    vp_h: u32,
) -> PassBucket {
    if !has_depth {
        return PassBucket::Other;
    }
    if target_count >= 4 {
        return PassBucket::GBuffer;
    }
    if target_count == 0 {
        if is_shadow_viewport(vp_w, vp_h) {
            PassBucket::ShadowCascade
        } else if writes_depth && !depth_read_only {
            PassBucket::DepthPrepass
        } else {
            PassBucket::Other
        }
    } else if !writes_depth || depth_read_only {
        PassBucket::Transparent
    } else {
        PassBucket::Other
    }
}

/// Replaces `anchor` with `replacement` if and only if `anchor` occurs exactly once.
fn replace_unique(src: &str, anchor: &str, replacement: &str) -> Option<String> {
    let mut matches = src.match_indices(anchor);
    let (pos, _) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let mut out = String::with_capacity(src.len() + replacement.len());
    out.push_str(&src[..pos]);
    out.push_str(replacement);
    out.push_str(&src[pos + anchor.len()..]);
    Some(out)
}

/// Instruments an indirect clamp HLSL shader (`indirect::SOURCE` when `batched == false`,
/// or `batch::SOURCE` / `SOURCE_V2` / `SOURCE_W6` when `batched == true`) with
/// read-only atomic census counters at `budget` byte offsets `20` (total draw/mesh
/// indirects) and `24` (already-zeroed draw/mesh indirects).
///
/// NEVER called when `VICTORY_OCC_PROBE=0`, keeping stock HLSL/DXBC 100% untouched.
pub(crate) fn instrument_clamp_source(source: &str, batched: bool) -> Option<String> {
    let mut s = replace_unique(
        source,
        "groupshared uint all_asked;",
        "groupshared uint all_asked;\ngroupshared uint occ_total;\ngroupshared uint occ_zero;",
    )?;
    s = replace_unique(
        &s,
        "all_asked = 0;",
        "all_asked = 0;\n        occ_total = 0;\n        occ_zero = 0;",
    )?;

    if !batched {
        s = replace_unique(
            &s,
            "uint asked = 0;",
            "uint asked = 0;\n    uint occ_is_draw = 0;\n    uint occ_is_zero = 0;",
        )?;
        s = replace_unique(
            &s,
            "uint2 want = src_args.Load2(src_at);",
            "uint2 want = src_args.Load2(src_at);\n        if (!ahead || id.x == 0u) {\n            occ_is_draw = 1u;\n            occ_is_zero = (want.x == 0u || want.y == 0u) ? 1u : 0u;\n        }",
        )?;
        s = replace_unique(
            &s,
            "uint x = src_args.Load(src_at);",
            "uint x = src_args.Load(src_at);\n        if (!ahead || id.x == 0u) {\n            occ_is_draw = 1u;\n            occ_is_zero = (x == 0u) ? 1u : 0u;\n        }",
        )?;
        s = replace_unique(
            &s,
            "if (active && kind > 2) {",
            "if (occ_is_draw != 0u) {\n        uint occ_was;\n        InterlockedAdd(occ_total, occ_is_draw, occ_was);\n        if (occ_is_zero != 0u) {\n            InterlockedAdd(occ_zero, occ_is_zero, occ_was);\n        }\n    }\n    if (active && kind > 2) {",
        )?;
    } else {
        s = replace_unique(
            &s,
            "uint asked = 0;",
            "uint asked = 0;\n    uint occ_rec_total = 0;\n    uint occ_rec_zero = 0;",
        )?;
        s = replace_unique(
            &s,
            "if (record[0] >= 1u << 23) {",
            "{\n                uint occ_times = job.x >> 16;\n                occ_rec_total = occ_times;\n                if (record[0] == 0u || record[1] == 0u) {\n                    occ_rec_zero = occ_times;\n                }\n            }\n            if (record[0] >= 1u << 23) {",
        )?;
        s = replace_unique(
            &s,
            "if (record[0] > 65535u) {",
            "{\n                uint occ_times = job.x >> 16;\n                occ_rec_total = occ_times;\n                if (record[0] == 0u) {\n                    occ_rec_zero = occ_times;\n                }\n            }\n            if (record[0] > 65535u) {",
        )?;
        s = replace_unique(
            &s,
            "if (active && kind > 2) {",
            "if (occ_rec_total > 0u) {\n        uint occ_was;\n        InterlockedAdd(occ_total, occ_rec_total, occ_was);\n        if (occ_rec_zero > 0u) {\n            InterlockedAdd(occ_zero, occ_rec_zero, occ_was);\n        }\n    }\n    if (active && kind > 2) {",
        )?;
    }

    s = replace_unique(
        &s,
        "if (!active) {",
        "if (gi == 0 && n > 0 && occ_total > 0u) {\n        uint occ_was;\n        budget.InterlockedAdd(20, occ_total, occ_was);\n        if (occ_zero > 0u) {\n            budget.InterlockedAdd(24, occ_zero, occ_was);\n        }\n    }\n    if (!active) {",
    )?;
    Some(s)
}

// ============================================================================
// Pure Ring / Per-List Slot State Machine (Unit-Tested Without D3D12 Hardware)
// ============================================================================

/// Free-list + submission-quarantined ring of fixed-size `CHUNK_SLOTS` blocks.
/// Ensures no query/readback chunk is ever reallocated while still referenced
/// by an in-flight GPU submission.
pub(crate) struct ChunkRing {
    free: Vec<u32>,
    quarantine: VecDeque<(u64, u32)>,
    total_chunks: u32,
}

impl ChunkRing {
    pub(crate) fn new(num_chunks: u32) -> Self {
        Self {
            free: (0..num_chunks).rev().collect(),
            quarantine: VecDeque::new(),
            total_chunks: num_chunks,
        }
    }

    /// Reclaims quarantined chunks whose `ready_submission <= completed_submission`.
    pub(crate) fn reclaim(&mut self, completed_submission: u64) {
        while let Some(&(ready, chunk)) = self.quarantine.front() {
            if ready > completed_submission {
                break;
            }
            self.quarantine.pop_front();
            self.free.push(chunk);
        }
    }

    /// Allocates one chunk index, reclaiming any completed quarantined chunks first.
    pub(crate) fn alloc(&mut self, completed_submission: u64) -> Option<u32> {
        self.reclaim(completed_submission);
        self.free.pop()
    }

    /// Returns chunks back to the ring, quarantined until `ready_submission` finishes
    /// (`ready_submission == 0` returns immediately).
    pub(crate) fn release(&mut self, chunks: impl IntoIterator<Item = u32>, ready_submission: u64) {
        for c in chunks {
            if c >= self.total_chunks {
                continue;
            }
            if ready_submission == 0 {
                self.free.push(c);
            } else {
                self.quarantine.push_back((ready_submission, c));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn free_count(&self) -> usize {
        self.free.len()
    }

    #[cfg(test)]
    pub(crate) fn quarantined_count(&self) -> usize {
        self.quarantine.len()
    }
}

/// One contiguous `CHUNK_SLOTS` chunk owned by a Direct `HostList`.
pub(crate) struct ChunkRecord {
    pub(crate) chunk_id: u32,
    pub(crate) used: u32,
    pub(crate) buckets: [PassBucket; CHUNK_SLOTS as usize],
}

impl ChunkRecord {
    fn new(chunk_id: u32) -> Self {
        Self {
            chunk_id,
            used: 0,
            buckets: [PassBucket::Other; CHUNK_SLOTS as usize],
        }
    }

    #[inline]
    pub(crate) const fn base_slot(&self) -> u32 {
        self.chunk_id * CHUNK_SLOTS
    }
}

/// Per-Direct-list occlusion query slot tracker with overflow cap and nesting guard.
pub(crate) struct ListSlots {
    active: Option<ChunkRecord>,
    recorded: Vec<ChunkRecord>,
    resolved: Vec<ChunkRecord>,
    total_recorded: u32,
    max_per_list: u32,
    in_query: bool,
}

impl ListSlots {
    pub(crate) fn new(max_per_list: u32) -> Self {
        Self {
            active: None,
            recorded: Vec::new(),
            resolved: Vec::new(),
            total_recorded: 0,
            max_per_list,
            in_query: false,
        }
    }

    /// Reserves the next binary occlusion query slot for `bucket`.
    /// Returns `None` if already inside a query (nesting forbidden), if the per-list
    /// cap is reached, or if the ring has no free chunks.
    pub(crate) fn begin_slot(
        &mut self,
        bucket: PassBucket,
        mut alloc_chunk: impl FnMut() -> Option<u32>,
    ) -> Option<u32> {
        if self.in_query || self.total_recorded >= self.max_per_list {
            return None;
        }
        let need_new = self
            .active
            .as_ref()
            .is_none_or(|c| c.used >= CHUNK_SLOTS);
        if need_new {
            if let Some(prev) = self.active.take()
                && prev.used > 0
            {
                self.recorded.push(prev);
            }
            let chunk_id = alloc_chunk()?;
            self.active = Some(ChunkRecord::new(chunk_id));
        }
        let chunk = self.active.as_mut()?;
        let local = chunk.used;
        chunk.buckets[local as usize] = bucket;
        chunk.used = local + 1;
        self.total_recorded += 1;
        self.in_query = true;
        Some(chunk.base_slot() + local)
    }

    /// Marks the active query as closed (`EndQuery` issued).
    #[inline]
    pub(crate) fn end_slot(&mut self) {
        self.in_query = false;
    }

    /// Transitions all recorded chunks into `resolved` at `HostList::close()`,
    /// returning `(start_slot, count)` ranges to pass to `ResolveQueryData`.
    /// Trailing unused slots in the active chunk are NOT resolved.
    pub(crate) fn mark_resolved(&mut self) -> Vec<(u32, u32)> {
        if self.in_query {
            return Vec::new();
        }
        if let Some(active) = self.active.take() {
            if active.used > 0 {
                self.recorded.push(active);
            } else {
                // Keep empty chunk? Never happens unless active allocated and 0 used;
                // push to resolved with used=0 so abandon/harvest returns it to the ring.
                self.resolved.push(active);
            }
        }
        let mut ranges = Vec::with_capacity(self.recorded.len());
        for chunk in self.recorded.drain(..) {
            if chunk.used > 0 {
                ranges.push((chunk.base_slot(), chunk.used));
            }
            self.resolved.push(chunk);
        }
        self.total_recorded = 0;
        ranges
    }

    /// Drains all resolved chunks for post-fence harvest.
    pub(crate) fn take_resolved(&mut self) -> Vec<ChunkRecord> {
        std::mem::take(&mut self.resolved)
    }

    /// Discards all owned chunks without reading readback memory (on reset/abandon/drop),
    /// returning every chunk ID for clean release back to the ring.
    pub(crate) fn abandon(&mut self) -> Vec<u32> {
        self.in_query = false;
        self.total_recorded = 0;
        let mut chunks =
            Vec::with_capacity(self.recorded.len() + self.resolved.len() + usize::from(self.active.is_some()));
        if let Some(c) = self.active.take() {
            chunks.push(c.chunk_id);
        }
        chunks.extend(self.recorded.drain(..).map(|c| c.chunk_id));
        chunks.extend(self.resolved.drain(..).map(|c| c.chunk_id));
        chunks
    }
}

// ============================================================================
// Global Atomic Counters & 1 Hz Report Aggregation
// ============================================================================

static INDIRECT_TOTAL: AtomicU64 = AtomicU64::new(0);
static INDIRECT_ZERO: AtomicU64 = AtomicU64::new(0);
static OCC_TOTAL: [AtomicU64; NUM_BUCKETS] = [const { AtomicU64::new(0) }; NUM_BUCKETS];
static OCC_ZERO: [AtomicU64; NUM_BUCKETS] = [const { AtomicU64::new(0) }; NUM_BUCKETS];
static THIN_NS: [AtomicU64; NUM_BUCKETS] = [const { AtomicU64::new(0) }; NUM_BUCKETS];
static CPU_DRAWS: [AtomicU64; NUM_BUCKETS] = [const { AtomicU64::new(0) }; NUM_BUCKETS];
static PROBE_CPU_NS: AtomicU64 = AtomicU64::new(0);
static RING_OVERFLOW: AtomicU64 = AtomicU64::new(0);

/// Records GPU-readback indirect draw/mesh census counts (`total`, `already_zero`).
#[inline]
pub(crate) fn record_indirect_census(total: u32, zero: u32) {
    if total > 0 {
        INDIRECT_TOTAL.fetch_add(u64::from(total), Relaxed);
    }
    if zero > 0 {
        INDIRECT_ZERO.fetch_add(u64::from(zero), Relaxed);
    }
}

/// Records CPU `THIN` duration and draw count for a geometry draw that was held/joined
/// or skipped due to query ring saturation.
#[inline]
pub(crate) fn note_thin_ns(bucket: PassBucket, start: Option<Instant>) {
    if !on() {
        return;
    }
    let idx = bucket.index();
    CPU_DRAWS[idx].fetch_add(1, Relaxed);
    if let Some(t0) = start {
        THIN_NS[idx].fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// Snapshot of counters for formatting a 1 Hz `[S5:OCC_PROBE]` diagnostic line.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ReportSnapshot {
    pub(crate) frames: f64,
    pub(crate) draws_per_frame: f64,
    pub(crate) indirect_total: u64,
    pub(crate) indirect_zero: u64,
    pub(crate) occ_total: [u64; NUM_BUCKETS],
    pub(crate) occ_zero: [u64; NUM_BUCKETS],
    pub(crate) thin_ns: [u64; NUM_BUCKETS],
    pub(crate) probe_cpu_ns: u64,
    pub(crate) ring_overflow: u64,
}

#[inline]
fn pct(num: u64, den: u64) -> f64 {
    if den == 0 {
        0.0
    } else {
        (num as f64 * 100.0) / den as f64
    }
}

/// Formats the 1 Hz `[S5:OCC_PROBE]` report line (pure function for unit testing).
pub(crate) fn format_report(s: &ReportSnapshot) -> String {
    let frames = if s.frames > 0.0 { s.frames } else { 1.0 };
    let ind_zero_f = s.indirect_zero as f64 / frames;
    let ind_tot_f = s.indirect_total as f64 / frames;
    let ind_pct = pct(s.indirect_zero, s.indirect_total);

    let occ_tot_sum: u64 = s.occ_total.iter().sum();
    let occ_zero_sum: u64 = s.occ_zero.iter().sum();
    let occ_zero_f = occ_zero_sum as f64 / frames;
    let occ_tot_f = occ_tot_sum as f64 / frames;
    let occ_pct = pct(occ_zero_sum, occ_tot_sum);

    let gbuf_pct = pct(
        s.occ_zero[PassBucket::GBuffer.index()],
        s.occ_total[PassBucket::GBuffer.index()],
    );
    let shadow_pct = pct(
        s.occ_zero[PassBucket::ShadowCascade.index()],
        s.occ_total[PassBucket::ShadowCascade.index()],
    );
    let depth_pct = pct(
        s.occ_zero[PassBucket::DepthPrepass.index()],
        s.occ_total[PassBucket::DepthPrepass.index()],
    );
    let trans_pct = pct(
        s.occ_zero[PassBucket::Transparent.index()],
        s.occ_total[PassBucket::Transparent.index()],
    );
    let other_pct = pct(
        s.occ_zero[PassBucket::Other.index()],
        s.occ_total[PassBucket::Other.index()],
    );

    let thin_total_ns: u64 = s.thin_ns.iter().sum();
    let thin_ms = thin_total_ns as f64 / 1e6 / frames;
    let probe_cpu_ms = s.probe_cpu_ns as f64 / 1e6 / frames;

    let mut line = format!(
        "[S5:OCC_PROBE] draws_total/f={:.1} zero_indirect={:.1}/{:.1} ({:.1}%) \
         binary_occ_zero={:.1}/{:.1} ({:.1}%; gbuffer={:.1}%, shadow={:.1}%, depth={:.1}%, trans={:.1}%, other={:.1}%) \
         thin_ms={:.2} probe_cpu_ms={:.3}",
        s.draws_per_frame,
        ind_zero_f,
        ind_tot_f,
        ind_pct,
        occ_zero_f,
        occ_tot_f,
        occ_pct,
        gbuf_pct,
        shadow_pct,
        depth_pct,
        trans_pct,
        other_pct,
        thin_ms,
        probe_cpu_ms,
    );
    if s.ring_overflow > 0 {
        line.push_str(&format!(
            " ring_overflow={:.1}/f",
            s.ring_overflow as f64 / frames
        ));
    }
    line
}

/// Emits the 1 Hz `[S5:OCC_PROBE]` diagnostic summary (no-op when OFF).
pub(crate) fn line(frames: f64, draws_per_frame: f64) {
    if !on() || frames <= 0.0 {
        return;
    }
    // Reclaim any quarantined chunks whose GPU submissions finished.
    let (_, completed) = crate::host::submissions();
    if let Ok(mut hw) = HARDWARE.lock()
        && let Some(Some(h)) = hw.as_mut()
    {
        h.ring.reclaim(completed);
    }

    let snap = ReportSnapshot {
        frames,
        draws_per_frame,
        indirect_total: INDIRECT_TOTAL.swap(0, Relaxed),
        indirect_zero: INDIRECT_ZERO.swap(0, Relaxed),
        occ_total: std::array::from_fn(|i| OCC_TOTAL[i].swap(0, Relaxed)),
        occ_zero: std::array::from_fn(|i| OCC_ZERO[i].swap(0, Relaxed)),
        thin_ns: std::array::from_fn(|i| THIN_NS[i].swap(0, Relaxed)),
        probe_cpu_ns: PROBE_CPU_NS.swap(0, Relaxed),
        ring_overflow: RING_OVERFLOW.swap(0, Relaxed),
    };
    for c in &CPU_DRAWS {
        c.swap(0, Relaxed);
    }
    tracing::info!("{}", format_report(&snap));
}

// ============================================================================
// D3D12 Hardware Resources & Per-Direct-List Probe Lifecycle
// ============================================================================

struct OccHardware {
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    mapped: usize,
    ring: ChunkRing,
}

// SAFETY: D3D12 objects are free-threaded and `mapped` is a persistently mapped
// readback pointer synchronized by GPU fence completion before any CPU read.
unsafe impl Send for OccHardware {}

impl Drop for OccHardware {
    fn drop(&mut self) {
        // SAFETY: `readback` was mapped once in `make_hardware` with subresource 0.
        unsafe {
            self.readback.Unmap(0, None);
        }
    }
}

static HARDWARE: Mutex<Option<Option<OccHardware>>> = Mutex::new(None);

fn make_hardware() -> Option<OccHardware> {
    let host = crate::host::host()?;
    let device = &host.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut readback: Option<ID3D12Resource> = None;
    let readback_heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let readback_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(RING_SLOTS) * 8,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain D3D12 query heap and readback buffer creation, mapped once.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC {
                    Type: D3D12_QUERY_HEAP_TYPE_OCCLUSION,
                    Count: RING_SLOTS,
                    NodeMask: 0,
                },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(
                &readback_heap,
                D3D12_HEAP_FLAG_NONE,
                &readback_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut readback,
            )
            .ok()?;
        let (heap, readback) = (heap?, readback?);
        let mut mapped = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut mapped)).ok()?;
        if mapped.is_null() {
            readback.Unmap(0, None);
            return None;
        }
        Some(OccHardware {
            heap,
            readback,
            mapped: mapped as usize,
            ring: ChunkRing::new(NUM_CHUNKS),
        })
    }
}

/// Allocates a chunk and returns cloned handles to the shared heap/readback buffer
/// (called only once per `CHUNK_SLOTS` draws on a Direct list).
fn alloc_chunk_with_handles() -> Option<(u32, ID3D12QueryHeap, ID3D12Resource, usize)> {
    let (_, completed) = crate::host::submissions();
    let mut guard = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
    let hw = guard.get_or_insert_with(make_hardware).as_mut()?;
    let chunk = hw.ring.alloc(completed)?;
    Some((chunk, hw.heap.clone(), hw.readback.clone(), hw.mapped))
}

fn alloc_chunk_only() -> Option<u32> {
    let (_, completed) = crate::host::submissions();
    let mut guard = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
    let hw = guard.as_mut()?.as_mut()?;
    hw.ring.alloc(completed)
}

fn release_chunks(chunks: Vec<u32>, ready_submission: u64) {
    if chunks.is_empty() {
        return;
    }
    let mut guard = HARDWARE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(hw)) = guard.as_mut() {
        hw.ring.release(chunks, ready_submission);
    }
}

/// Per-Direct-list probe state stored in `HostList` (`None` when `VICTORY_OCC_PROBE=0`).
pub(crate) struct ListProbe {
    heap: ID3D12QueryHeap,
    readback: ID3D12Resource,
    mapped: usize,
    slots: ListSlots,
}

// SAFETY: D3D12 objects are free-threaded; `ListProbe` is behind `HostList`'s `Mutex`.
unsafe impl Send for ListProbe {}

/// RAII guard guaranteeing `EndQuery` runs immediately after the wrapped draw call
/// on the exact same Direct command list.
pub(crate) struct DrawGuard<'a> {
    list: &'a ID3D12GraphicsCommandList,
    slot_mutex: &'a Mutex<Option<ListProbe>>,
    heap: ID3D12QueryHeap,
    query_idx: u32,
    bucket: PassBucket,
    thin_start: Option<Instant>,
    probe_start: Instant,
}

impl Drop for DrawGuard<'_> {
    fn drop(&mut self) {
        let end_t0 = Instant::now();
        // SAFETY: `begin_draw` verified Direct list and opened `query_idx` on `self.heap`.
        unsafe {
            self.list.EndQuery(
                &self.heap,
                D3D12_QUERY_TYPE_BINARY_OCCLUSION,
                self.query_idx,
            );
        }
        if let Ok(mut guard) = self.slot_mutex.lock()
            && let Some(lp) = guard.as_mut()
        {
            lp.slots.end_slot();
        }
        let idx = self.bucket.index();
        CPU_DRAWS[idx].fetch_add(1, Relaxed);
        if let Some(t0) = self.thin_start {
            THIN_NS[idx].fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
        }
        // Attribute only `EndQuery` + lock overhead (not the draw call itself) plus
        // the setup time measured in `begin_draw` (recorded before returning `DrawGuard`).
        let _ = self.probe_start;
        PROBE_CPU_NS.fetch_add(end_t0.elapsed().as_nanos() as u64, Relaxed);
    }
}

/// Begins a hardware `D3D12_QUERY_TYPE_BINARY_OCCLUSION` query around a single
/// geometry draw on a Direct command list. Returns `None` with zero work when
/// `VICTORY_OCC_PROBE=0`, on Compute/Copy lists, or if the query ring is full.
pub(crate) fn begin_draw<'a>(
    list: &'a ID3D12GraphicsCommandList,
    slot_mutex: &'a Mutex<Option<ListProbe>>,
    bucket: PassBucket,
    thin_start: Option<Instant>,
) -> Option<DrawGuard<'a>> {
    if !on() {
        return None;
    }
    // Hard D3D12 command-list type guard: occlusion queries are ONLY valid on DIRECT lists.
    // SAFETY: plain COM getter on live command list.
    if unsafe { list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return None;
    }
    let probe_start = Instant::now();
    let mut guard = slot_mutex.lock().unwrap_or_else(|e| e.into_inner());
    let (heap, query_idx) = if let Some(lp) = guard.as_mut() {
        let Some(q) = lp.slots.begin_slot(bucket, alloc_chunk_only) else {
            drop(guard);
            RING_OVERFLOW.fetch_add(1, Relaxed);
            note_thin_ns(bucket, thin_start);
            PROBE_CPU_NS.fetch_add(probe_start.elapsed().as_nanos() as u64, Relaxed);
            return None;
        };
        (lp.heap.clone(), q)
    } else {
        // Drop per-list mutex before taking global hardware mutex to preserve lock order.
        drop(guard);
        let Some((first_chunk, heap, readback, mapped)) = alloc_chunk_with_handles() else {
            RING_OVERFLOW.fetch_add(1, Relaxed);
            note_thin_ns(bucket, thin_start);
            PROBE_CPU_NS.fetch_add(probe_start.elapsed().as_nanos() as u64, Relaxed);
            return None;
        };
        let mut lp = ListProbe {
            heap: heap.clone(),
            readback,
            mapped,
            slots: ListSlots::new(MAX_QUERIES_PER_LIST),
        };
        let mut first_opt = Some(first_chunk);
        let Some(q) = lp.slots.begin_slot(bucket, || first_opt.take()) else {
            release_chunks(vec![first_chunk], 0);
            PROBE_CPU_NS.fetch_add(probe_start.elapsed().as_nanos() as u64, Relaxed);
            return None;
        };
        let mut guard = slot_mutex.lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(lp);
        (heap, q)
    };

    // SAFETY: verified open Direct command list and valid `query_idx < RING_SLOTS`.
    unsafe {
        list.BeginQuery(&heap, D3D12_QUERY_TYPE_BINARY_OCCLUSION, query_idx);
    }
    PROBE_CPU_NS.fetch_add(probe_start.elapsed().as_nanos() as u64, Relaxed);
    Some(DrawGuard {
        list,
        slot_mutex,
        heap,
        query_idx,
        bucket,
        thin_start,
        probe_start,
    })
}

/// Resolves all recorded binary occlusion queries on `list` into the ring `READBACK`
/// buffer right before `ID3D12GraphicsCommandList::Close()`. No-op when OFF or on
/// non-Direct lists.
pub(crate) fn resolve_list(
    list: &ID3D12GraphicsCommandList,
    slot_mutex: &Mutex<Option<ListProbe>>,
) {
    if !on() {
        return;
    }
    // SAFETY: plain COM getter on live command list.
    if unsafe { list.GetType() } != D3D12_COMMAND_LIST_TYPE_DIRECT {
        return;
    }
    let t0 = Instant::now();
    let mut guard = slot_mutex.lock().unwrap_or_else(|e| e.into_inner());
    let Some(lp) = guard.as_mut() else {
        return;
    };
    let ranges = lp.slots.mark_resolved();
    for (start, count) in ranges {
        // SAFETY: open Direct list, valid `[start .. start + count)` range recorded
        // with paired `BeginQuery`/`EndQuery`, 8-byte aligned destination in readback buffer.
        unsafe {
            list.ResolveQueryData(
                &lp.heap,
                D3D12_QUERY_TYPE_BINARY_OCCLUSION,
                start,
                count,
                &lp.readback,
                u64::from(start) * 8,
            );
        }
    }
    PROBE_CPU_NS.fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
}

/// Harvests completed binary occlusion query results after the list's GPU flight
/// fence has landed (`Detached::release_scratch`). Zero CPU wait.
pub(crate) fn harvest_list(slot_mutex: &Mutex<Option<ListProbe>>) {
    if !on() {
        return;
    }
    let t0 = Instant::now();
    let (resolved, mapped) = {
        let mut guard = slot_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lp) = guard.as_mut() else {
            return;
        };
        let resolved = lp.slots.take_resolved();
        if resolved.is_empty() {
            return;
        }
        (resolved, lp.mapped)
    };

    let mut local_total = [0u64; NUM_BUCKETS];
    let mut local_zero = [0u64; NUM_BUCKETS];
    let mut freed_chunks = Vec::with_capacity(resolved.len());
    for chunk in resolved {
        let base = chunk.base_slot() as usize;
        for i in 0..chunk.used as usize {
            // SAFETY: `base + i < RING_SLOTS`, GPU fence for this list has completed,
            // and `mapped` points to the persistently mapped `READBACK` buffer.
            let val = unsafe { (mapped as *const u64).add(base + i).read_volatile() };
            let b = chunk.buckets[i].index();
            local_total[b] += 1;
            if val == 0 {
                local_zero[b] += 1;
            }
        }
        freed_chunks.push(chunk.chunk_id);
    }

    for b in 0..NUM_BUCKETS {
        if local_total[b] > 0 {
            OCC_TOTAL[b].fetch_add(local_total[b], Relaxed);
        }
        if local_zero[b] > 0 {
            OCC_ZERO[b].fetch_add(local_zero[b], Relaxed);
        }
    }

    let (started, _) = crate::host::submissions();
    let ready_sub = started.saturating_add(crate::queue::queued());
    release_chunks(freed_chunks, ready_sub);
    PROBE_CPU_NS.fetch_add(t0.elapsed().as_nanos() as u64, Relaxed);
}

/// Abandons any unharvested occlusion query chunks on `Reset()`, `still_left_open()`,
/// or `HostList::drop()`, returning chunks to the ring without reading stale memory.
pub(crate) fn abandon_list(slot_mutex: &Mutex<Option<ListProbe>>) {
    if !on() {
        return;
    }
    let chunks = {
        let mut guard = slot_mutex.lock().unwrap_or_else(|e| e.into_inner());
        let Some(lp) = guard.as_mut() else {
            return;
        };
        lp.slots.abandon()
    };
    if !chunks.is_empty() {
        let (started, _) = crate::host::submissions();
        let ready_sub = started.saturating_add(crate::queue::queued());
        release_chunks(chunks, ready_sub);
    }
}

/// Drops the `ListProbe` on `HostList::drop` without locking (`&mut Option<ListProbe>`).
pub(crate) fn drop_list(probe: &mut Option<ListProbe>) {
    if let Some(mut lp) = probe.take() {
        let chunks = lp.slots.abandon();
        if !chunks.is_empty() {
            let (started, _) = crate::host::submissions();
            let ready_sub = started.saturating_add(crate::queue::queued());
            release_chunks(chunks, ready_sub);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_defaults_off_and_parses_truthy_values() {
        assert!(!parse_flag(None));
        assert!(!parse_flag(Some("")));
        assert!(!parse_flag(Some("0")));
        assert!(!parse_flag(Some("false")));
        assert!(!parse_flag(Some("off")));
        assert!(parse_flag(Some("1")));
        assert!(parse_flag(Some(" 1 ")));
        assert!(parse_flag(Some("true")));
        assert!(parse_flag(Some("TRUE")));
        assert!(parse_flag(Some("on")));
        assert!(parse_flag(Some("On")));
    }

    #[test]
    fn default_off_is_zero_op_and_leaves_hardware_unallocated() {
        // In test runs without `VICTORY_OCC_PROBE=1`, `on()` is false and zero-op.
        if !on() {
            assert!(now_if_on().is_none());
            let slot: Mutex<Option<ListProbe>> = Mutex::new(None);
            harvest_list(&slot);
            abandon_list(&slot);
            assert!(slot.lock().unwrap().is_none());
            assert!(HARDWARE.lock().unwrap().is_none());
        }
    }

    #[test]
    fn pass_bucket_classification_covers_all_rage9_passes() {
        // Eligibility filter: depth != 0 && !is_clear
        assert!(!should_probe_draw(false, false));
        assert!(!should_probe_draw(true, true));
        assert!(!should_probe_draw(false, true));
        assert!(should_probe_draw(true, false));

        // GBuffer: 4+ MRTs with depth
        assert_eq!(
            classify_pass(4, true, false, true, 2560, 1440),
            PassBucket::GBuffer
        );
        assert_eq!(
            classify_pass(6, true, true, false, 1920, 1080),
            PassBucket::GBuffer
        );

        // ShadowCascade: 0 color targets + square or PoT shadow viewport
        assert_eq!(
            classify_pass(0, true, false, true, 2048, 2048),
            PassBucket::ShadowCascade
        );
        assert_eq!(
            classify_pass(0, true, false, true, 4096, 2048),
            PassBucket::ShadowCascade
        );
        assert_eq!(
            classify_pass(0, true, false, true, 1024, 1024),
            PassBucket::ShadowCascade
        );

        // DepthPrepass: 0 color targets + main non-square non-PoT viewport + writes depth
        assert_eq!(
            classify_pass(0, true, false, true, 2560, 1440),
            PassBucket::DepthPrepass
        );
        assert_eq!(
            classify_pass(0, true, false, true, 1920, 1080),
            PassBucket::DepthPrepass
        );

        // Transparent: 1..3 color targets + depth read-only or depth-write disabled
        assert_eq!(
            classify_pass(1, true, true, false, 2560, 1440),
            PassBucket::Transparent
        );
        assert_eq!(
            classify_pass(2, true, false, false, 1920, 1080),
            PassBucket::Transparent
        );

        // Other: forward opaque (1..3 color targets with depth write) or non-depth or stencil-only
        assert_eq!(
            classify_pass(1, true, false, true, 2560, 1440),
            PassBucket::Other
        );
        assert_eq!(
            classify_pass(0, true, true, false, 2560, 1440),
            PassBucket::Other
        );
        assert_eq!(
            classify_pass(4, false, false, false, 2560, 1440),
            PassBucket::Other
        );
    }

    #[test]
    fn list_slots_enforces_cap_non_nesting_and_exact_resolve_ranges() {
        let mut ring = ChunkRing::new(4);
        let mut slots = ListSlots::new(CHUNK_SLOTS + 3);

        // First slot opens chunk 0 at base 0; nested begin is rejected.
        let s0 = slots.begin_slot(PassBucket::GBuffer, || ring.alloc(0));
        assert_eq!(s0, Some(0));
        assert_eq!(slots.begin_slot(PassBucket::GBuffer, || ring.alloc(0)), None);
        slots.end_slot();

        // Fill remaining 127 slots of chunk 0 + 3 slots of chunk 1.
        for i in 1..(CHUNK_SLOTS + 3) {
            let bucket = if i % 2 == 0 {
                PassBucket::ShadowCascade
            } else {
                PassBucket::DepthPrepass
            };
            let q = slots.begin_slot(bucket, || ring.alloc(0));
            assert_eq!(q, Some(i));
            slots.end_slot();
        }
        assert_eq!(ring.free_count(), 2);

        // Per-list cap reached: next draw returns None without draining more ring chunks!
        assert_eq!(slots.begin_slot(PassBucket::Other, || ring.alloc(0)), None);
        assert_eq!(ring.free_count(), 2);

        // Resolve produces exact contiguous ranges [0..128) and [128..131) — no trailing garbage.
        let ranges = slots.mark_resolved();
        assert_eq!(ranges, vec![(0, CHUNK_SLOTS), (CHUNK_SLOTS, 3)]);

        // Harvest takes resolved chunks and returns them cleanly to the ring.
        let resolved = slots.take_resolved();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].used, CHUNK_SLOTS);
        assert_eq!(resolved[1].used, 3);
        ring.release(resolved.into_iter().map(|c| c.chunk_id), 10);
        assert_eq!(ring.free_count(), 2);
        assert_eq!(ring.quarantined_count(), 2);
    }

    #[test]
    fn chunk_ring_quarantine_and_overflow_safety() {
        let mut ring = ChunkRing::new(2);
        let c0 = ring.alloc(0).unwrap();
        let c1 = ring.alloc(0).unwrap();
        assert_ne!(c0, c1);
        // Exhausted ring returns None cleanly.
        assert_eq!(ring.alloc(0), None);

        // Release c0 quarantined until submission 5, c1 until submission 8.
        ring.release([c0], 5);
        ring.release([c1], 8);
        assert_eq!(ring.alloc(4), None);

        // Submission 5 completes -> c0 becomes available, c1 still quarantined.
        assert_eq!(ring.alloc(5), Some(c0));
        assert_eq!(ring.alloc(7), None);

        // Submission 8 completes -> c1 becomes available.
        assert_eq!(ring.alloc(8), Some(c1));
        assert_eq!(ring.quarantined_count(), 0);
    }

    #[test]
    fn list_slots_abandon_reclaims_active_recorded_and_resolved_chunks() {
        let mut ring = ChunkRing::new(4);
        let mut slots = ListSlots::new(MAX_QUERIES_PER_LIST);

        // Record into chunk 0 and resolve it.
        assert!(slots.begin_slot(PassBucket::GBuffer, || ring.alloc(0)).is_some());
        slots.end_slot();
        assert_eq!(slots.mark_resolved(), vec![(0, 1)]);

        // Record another full chunk + 1 slot into a new active chunk without resolving.
        for _ in 0..=CHUNK_SLOTS {
            assert!(slots.begin_slot(PassBucket::Transparent, || ring.alloc(0)).is_some());
            slots.end_slot();
        }
        assert_eq!(ring.free_count(), 1);

        // Abandon returns all 3 owned chunks (resolved + recorded + active).
        let abandoned = slots.abandon();
        assert_eq!(abandoned.len(), 3);
        ring.release(abandoned, 0);
        assert_eq!(ring.free_count(), 4);
        assert!(slots.take_resolved().is_empty());
    }

    #[test]
    fn format_report_aggregates_percentages_and_handles_zero_denominators() {
        let empty = ReportSnapshot {
            frames: 60.0,
            draws_per_frame: 0.0,
            ..Default::default()
        };
        let empty_line = format_report(&empty);
        assert!(empty_line.starts_with("[S5:OCC_PROBE] "));
        assert!(empty_line.contains("draws_total/f=0.0"));
        assert!(empty_line.contains("zero_indirect=0.0/0.0 (0.0%)"));
        assert!(empty_line.contains("binary_occ_zero=0.0/0.0 (0.0%; gbuffer=0.0%, shadow=0.0%, depth=0.0%, trans=0.0%, other=0.0%)"));
        assert!(!empty_line.contains("NaN"));
        assert!(!empty_line.contains("ring_overflow"));

        let mut snap = ReportSnapshot {
            frames: 10.0,
            draws_per_frame: 3200.0,
            indirect_total: 20_000,
            indirect_zero: 5_000,
            probe_cpu_ns: 2_500_000, // 0.250 ms/frame
            ring_overflow: 20,       // 2.0/f
            ..Default::default()
        };
        snap.occ_total[PassBucket::GBuffer.index()] = 10_000;
        snap.occ_zero[PassBucket::GBuffer.index()] = 3_000; // 30.0%
        snap.occ_total[PassBucket::ShadowCascade.index()] = 4_000;
        snap.occ_zero[PassBucket::ShadowCascade.index()] = 1_000; // 25.0%
        snap.occ_total[PassBucket::DepthPrepass.index()] = 2_000;
        snap.occ_zero[PassBucket::DepthPrepass.index()] = 200; // 10.0%
        snap.occ_total[PassBucket::Transparent.index()] = 1_000;
        snap.occ_zero[PassBucket::Transparent.index()] = 500; // 50.0%
        snap.occ_total[PassBucket::Other.index()] = 3_000;
        snap.occ_zero[PassBucket::Other.index()] = 300; // 10.0%
        // Total occ: 5_000 / 20_000 = 25.0%
        snap.thin_ns[PassBucket::GBuffer.index()] = 15_000_000; // 1.50 ms/frame

        let line = format_report(&snap);
        assert!(line.contains("[S5:OCC_PROBE] draws_total/f=3200.0"));
        assert!(line.contains("zero_indirect=500.0/2000.0 (25.0%)"));
        assert!(line.contains("binary_occ_zero=500.0/2000.0 (25.0%; gbuffer=30.0%, shadow=25.0%, depth=10.0%, trans=50.0%, other=10.0%)"));
        assert!(line.contains("thin_ms=1.50"));
        assert!(line.contains("probe_cpu_ms=0.250"));
        assert!(line.contains("ring_overflow=2.0/f"));
    }

    #[test]
    fn clamp_shader_instrumentation_compiles_all_four_variants_to_dxbc() {
        let variants: [(&str, &str, bool); 4] = [
            ("indirect::SOURCE", crate::indirect::SOURCE_FOR_TEST, false),
            ("batch::SOURCE", crate::indirect::batch::SOURCE, true),
            ("batch::SOURCE_V2", crate::indirect::batch::SOURCE_V2, true),
            ("batch::SOURCE_W6", crate::indirect::batch::SOURCE_W6, true),
        ];
        for (name, src, batched) in variants {
            let instrumented = instrument_clamp_source(src, batched)
                .unwrap_or_else(|| panic!("anchor mismatch in {name}"));
            assert!(instrumented.contains("budget.InterlockedAdd(20, occ_total, occ_was)"));
            assert!(instrumented.contains("budget.InterlockedAdd(24, occ_zero, occ_was)"));
            let full = format!("#define WIDEST 65535u\n#define REST 0\n{instrumented}");
            let code = crate::hlsl::compile_compute(name, &full)
                .unwrap_or_else(|e| panic!("failed to compile instrumented {name}: {e}"));
            assert!(
                code.len() >= 4 && (&code[..4] == b"DXBC"),
                "{name} did not compile to DXBC"
            );
        }
    }
}
