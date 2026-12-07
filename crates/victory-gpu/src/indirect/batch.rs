//! Clamps of many executions in one pass: the arguments of every indirect
//! execution between two points where they may change are bounded together,
//! at the first of them.
//!
//! The executions that come after it are not known yet when the pass is
//! recorded, so it reads what to clamp from a table of jobs in upload
//! memory, which the CPU goes on filling while the list is recorded: the
//! pass is as wide as the table and its threads past the count do nothing.
//! An execution that asks for a record already in the table (the title's
//! tile classes) reads the same clamped one.
//!
//! What the records charge the list's budget is as for records clamped
//! alone, times the executions that read them.

use windows::Win32::Graphics::Direct3D12::*;

use super::{Clamp, pre_clamp_barriers, uav_barrier};
use crate::host::transition;

/// The jobs of one pass.
pub(crate) const JOBS: u32 = 256;
/// The bytes of its table in upload memory: the count, then the jobs.
pub(crate) const TABLE: u64 = 16 + 16 * JOBS as u64;
/// The bytes of a clamped record's place in the scratch buffer.
pub(crate) const SLOT: u32 = 32;
/// Prefix dwords available across all jobs of a V2 pass (`VICTORY_W3_INDIRECT_MERGE_V2=1`).
pub(crate) const PREFIX_DWORDS: u32 = (JOBS * SLOT) / 4;
/// Upload bytes for a V2 job table: header + jobs + variable per-job prefix dwords.
pub(crate) const TABLE_V2: u64 = TABLE + (PREFIX_DWORDS as u64) * 4;
/// The source buffers a pass can read.
pub(crate) const SOURCES: usize = 4;
/// Maximum jobs in a W6 wide shadow/MDI batch (`VICTORY_W6_SHADOW_MDI=1`):
/// covers a full 64 KiB scratch buffer (`8 * 256 * 32 B = 2048` 32B slots) in one pass.
pub(crate) const JOBS_W6: u32 = 2048;
/// Source buffers a W6 wide batch can read without cross-thread MRU thrashing (`t0..t15`).
pub(crate) const SOURCES_W6: usize = 16;
/// Header (16B) + 2048 job descriptors (32,768B) for a W6 table (`32,784` bytes).
pub(crate) const TABLE_W6_JOBS_END: u64 = 16 + 16 * JOBS_W6 as u64;
/// Prefix dwords available for promoted `run_len >= 2` runs in a W6 batch (`32 KiB`).
pub(crate) const PREFIX_DWORDS_W6: u32 = 8192;
/// Total upload bytes for a W6 job table (`65,552` bytes).
pub(crate) const TABLE_W6: u64 = TABLE_W6_JOBS_END + (PREFIX_DWORDS_W6 as u64) * 4;
/// The most executions charged by one job: the most a record costs (2^26)
/// as often still fits 32 bits.
pub(crate) const TIMES: u32 = 31;

pub(crate) const SOURCE: &str = r#"
#define RS "SRV(t0), SRV(t1), SRV(t2), SRV(t3), SRV(t4), UAV(u0), UAV(u1)"
ByteAddressBuffer src0 : register(t0);
ByteAddressBuffer src1 : register(t1);
ByteAddressBuffer src2 : register(t2);
ByteAddressBuffer src3 : register(t3);
// The count, 12 bytes of nothing, then per job: source (bits 0-1), kind
// (4-7), words (8-11) and the executions that read it (16-31); the
// record's offset in the source; its place in the scratch buffer; nothing.
ByteAddressBuffer jobs : register(t4);
RWByteAddressBuffer dst_args : register(u0);
RWByteAddressBuffer budget : register(u1);
static const uint BUDGET = 1u << 27;
static const uint GROUPS = 1u << 20;
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint largest_asked;
groupshared uint all_asked;
uint load(uint source, uint at) {
    if (source == 0) return src0.Load(at);
    if (source == 1) return src1.Load(at);
    if (source == 2) return src2.Load(at);
    return src3.Load(at);
}
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint count = jobs.Load(0);
    bool active = id.x < count;
    uint4 job = uint4(0, 0, 0, 0);
    uint record[5] = {0, 0, 0, 0, 0};
    uint cost = 0;
    uint asked = 0;
    uint kind = 0;
    uint words = 0;
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
    }
    // As the clamp of one execution (`super::SOURCE`) bounds them.
    if (active) {
        job = jobs.Load4(16 + id.x * 16);
        kind = (job.x >> 4) & 15;
        words = min((job.x >> 8) & 15, 5);
        for (uint w = 0; w < words; w++) {
            record[w] = load(job.x & 3, job.y + w * 4);
        }
        if (kind <= 1) {
            if (record[0] >= 1u << 23) {
                record[0] = 0;
                record[1] = 0;
            }
            record[1] = min(record[1], (1u << 26) / max(record[0], 1u));
            cost = record[0] * record[1];
        } else if (kind == 2) {
            uint3 g = uint3(record[0], record[1], record[2]);
            g = min(g, uint3(g.x <= WIDEST ? WIDEST : 65535u, 65535u, 65535u));
            if ((g.y != 0 && g.x > GROUPS / g.y) || (g.z != 0 && g.x * g.y > GROUPS / g.z)) {
                g = uint3(0, 0, 0);
            }
            cost = g.x * g.y * g.z * 64u;
            record[0] = g.x;
            record[1] = g.y;
            record[2] = g.z;
        } else {
            // The console supplies only X for mesh dispatches.
            if (record[0] > 65535u) {
                record[0] = 0;
                record[1] = 0;
                record[2] = 0;
            } else {
                record[1] = 1;
                record[2] = 1;
            }
            asked = record[0];
            cost = record[0] * 128u;
        }
        cost *= job.x >> 16;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && kind > 2) {
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    uint first = id.x - gi;
    uint n = count > first ? min(64u, count - first) : 0u;
    if (gi == 0 && n > 0) {
        uint before;
        budget.InterlockedOr(0, 0, before);
        [allow_uav_condition]
        while (before < BUDGET) {
            uint next = before;
            for (uint j = 0; j < n; j++) {
                uint c = costs[j];
                if (c > 0 && next < BUDGET) {
                    next = (BUDGET - next < c) ? (REST ? BUDGET : next) : (next + c);
                }
            }
            if (next == before) break;
            uint prev;
            budget.InterlockedCompareExchange(0, before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        uint at = before;
        uint refused = 0;
        uint biggest = 0;
        for (uint k = 0; k < n; k++) {
            uint c = costs[k];
            uint fit = 1;
            if (c > 0) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                at = (at >= BUDGET || BUDGET - at < c) ? (REST ? BUDGET : at) : (at + c);
                refused += 1 - fit;
                biggest = max(biggest, c);
            }
            fits[k] = fit;
        }
        // Diagnostics: the records that run empty for want of budget, and
        // the largest cost there was (small ones are not told).
        uint told;
        if (refused > 0) {
            budget.InterlockedAdd(12, refused, told);
        }
        if (biggest >= (1u << 22)) {
            budget.InterlockedMax(16, biggest, told);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0 && all_asked > 0) {
        uint was;
        budget.InterlockedMax(4, largest_asked, was);
        budget.InterlockedAdd(8, all_asked, was);
    }
    if (!active) {
        return;
    }
    if (fits[gi] == 0) {
        record[0] = 0;
        record[1] = 0;
        if (kind > 1) {
            record[2] = 0;
        }
    }
    for (uint s = 0; s < words; s++) {
        dst_args.Store(job.z + s * 4, record[s]);
    }
}
"#;

pub(crate) const SOURCE_V2: &str = r#"
#define RS "SRV(t0), SRV(t1), SRV(t2), SRV(t3), SRV(t4), UAV(u0), UAV(u1)"
ByteAddressBuffer src0 : register(t0);
ByteAddressBuffer src1 : register(t1);
ByteAddressBuffer src2 : register(t2);
ByteAddressBuffer src3 : register(t3);
// Header (16B) + 256 jobs (4096B) + per-job prefix dwords starting at byte 4112:
// job.w low 16 bits = prefix dword count, high 16 bits = prefix dword offset.
ByteAddressBuffer jobs : register(t4);
RWByteAddressBuffer dst_args : register(u0);
RWByteAddressBuffer budget : register(u1);
static const uint BUDGET = 1u << 27;
static const uint GROUPS = 1u << 20;
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint largest_asked;
groupshared uint all_asked;
uint load(uint source, uint at) {
    if (source == 0) return src0.Load(at);
    if (source == 1) return src1.Load(at);
    if (source == 2) return src2.Load(at);
    return src3.Load(at);
}
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint gi : SV_GroupIndex) {
    uint count = jobs.Load(0);
    bool active = id.x < count;
    uint4 job = uint4(0, 0, 0, 0);
    uint record[5] = {0, 0, 0, 0, 0};
    uint cost = 0;
    uint asked = 0;
    uint kind = 0;
    uint words = 0;
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
    }
    if (active) {
        job = jobs.Load4(16 + id.x * 16);
        kind = (job.x >> 4) & 15;
        words = min((job.x >> 8) & 15, 5);
        for (uint w = 0; w < words; w++) {
            record[w] = load(job.x & 3, job.y + w * 4);
        }
        if (kind <= 1) {
            if (record[0] >= 1u << 23) {
                record[0] = 0;
                record[1] = 0;
            }
            record[1] = min(record[1], (1u << 26) / max(record[0], 1u));
            cost = record[0] * record[1];
        } else if (kind == 2) {
            uint3 g = uint3(record[0], record[1], record[2]);
            g = min(g, uint3(g.x <= WIDEST ? WIDEST : 65535u, 65535u, 65535u));
            if ((g.y != 0 && g.x > GROUPS / g.y) || (g.z != 0 && g.x * g.y > GROUPS / g.z)) {
                g = uint3(0, 0, 0);
            }
            cost = g.x * g.y * g.z * 64u;
            record[0] = g.x;
            record[1] = g.y;
            record[2] = g.z;
        } else {
            if (record[0] > 65535u) {
                record[0] = 0;
                record[1] = 0;
                record[2] = 0;
            } else {
                record[1] = 1;
                record[2] = 1;
            }
            asked = record[0];
            cost = record[0] * 128u;
        }
        cost *= job.x >> 16;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && kind > 2) {
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    uint first = id.x - gi;
    uint n = count > first ? min(64u, count - first) : 0u;
    if (gi == 0 && n > 0) {
        uint before;
        budget.InterlockedOr(0, 0, before);
        [allow_uav_condition]
        while (before < BUDGET) {
            uint next = before;
            for (uint j = 0; j < n; j++) {
                uint c = costs[j];
                if (c > 0 && next < BUDGET) {
                    next = (BUDGET - next < c) ? (REST ? BUDGET : next) : (next + c);
                }
            }
            if (next == before) break;
            uint prev;
            budget.InterlockedCompareExchange(0, before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        uint at = before;
        uint refused = 0;
        uint biggest = 0;
        for (uint k = 0; k < n; k++) {
            uint c = costs[k];
            uint fit = 1;
            if (c > 0) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                at = (at >= BUDGET || BUDGET - at < c) ? (REST ? BUDGET : at) : (at + c);
                refused += 1 - fit;
                biggest = max(biggest, c);
            }
            fits[k] = fit;
        }
        uint told;
        if (refused > 0) {
            budget.InterlockedAdd(12, refused, told);
        }
        if (biggest >= (1u << 22)) {
            budget.InterlockedMax(16, biggest, told);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0 && all_asked > 0) {
        uint was;
        budget.InterlockedMax(4, largest_asked, was);
        budget.InterlockedAdd(8, all_asked, was);
    }
    if (!active) {
        return;
    }
    if (fits[gi] == 0) {
        record[0] = 0;
        record[1] = 0;
        if (kind > 1) {
            record[2] = 0;
        }
    }
    uint prefix_words = job.w & 0xffffu;
    uint prefix_at = 4112u + (job.w >> 16) * 4u;
    for (uint p = 0; p < prefix_words; p++) {
        dst_args.Store(job.z + p * 4u, jobs.Load(prefix_at + p * 4u));
    }
    uint args_dst = job.z + prefix_words * 4u;
    for (uint s = 0; s < words; s++) {
        dst_args.Store(args_dst + s * 4u, record[s]);
    }
}
"#;

pub(crate) const SOURCE_W6: &str = r#"
#define RS "SRV(t0), SRV(t1), SRV(t2), SRV(t3), SRV(t4), SRV(t5), SRV(t6), SRV(t7), SRV(t8), SRV(t9), SRV(t10), SRV(t11), SRV(t12), SRV(t13), SRV(t14), SRV(t15), SRV(t16), UAV(u0), UAV(u1)"
ByteAddressBuffer src0 : register(t0);
ByteAddressBuffer src1 : register(t1);
ByteAddressBuffer src2 : register(t2);
ByteAddressBuffer src3 : register(t3);
ByteAddressBuffer src4 : register(t4);
ByteAddressBuffer src5 : register(t5);
ByteAddressBuffer src6 : register(t6);
ByteAddressBuffer src7 : register(t7);
ByteAddressBuffer src8 : register(t8);
ByteAddressBuffer src9 : register(t9);
ByteAddressBuffer src10 : register(t10);
ByteAddressBuffer src11 : register(t11);
ByteAddressBuffer src12 : register(t12);
ByteAddressBuffer src13 : register(t13);
ByteAddressBuffer src14 : register(t14);
ByteAddressBuffer src15 : register(t15);
// Header (16B) + 2048 jobs (32768B) + per-job prefix dwords starting at byte 32784:
// job.x bits 0..3 = source (0..15), bits 4..7 = kind, bits 8..11 = words, bits 16..31 = times;
// job.w low 16 bits = prefix dword count (0 for solo V1 records), high 16 bits = prefix dword offset.
ByteAddressBuffer jobs : register(t16);
RWByteAddressBuffer dst_args : register(u0);
RWByteAddressBuffer budget : register(u1);
static const uint BUDGET = 1u << 27;
static const uint GROUPS = 1u << 20;
groupshared uint costs[64];
groupshared uint fits[64];
groupshared uint largest_asked;
groupshared uint all_asked;
uint load16(uint source, uint at) {
    if (source < 8u) {
        if (source < 4u) {
            if (source == 0u) return src0.Load(at);
            if (source == 1u) return src1.Load(at);
            if (source == 2u) return src2.Load(at);
            return src3.Load(at);
        } else {
            if (source == 4u) return src4.Load(at);
            if (source == 5u) return src5.Load(at);
            if (source == 6u) return src6.Load(at);
            return src7.Load(at);
        }
    } else {
        if (source < 12u) {
            if (source == 8u) return src8.Load(at);
            if (source == 9u) return src9.Load(at);
            if (source == 10u) return src10.Load(at);
            return src11.Load(at);
        } else {
            if (source == 12u) return src12.Load(at);
            if (source == 13u) return src13.Load(at);
            if (source == 14u) return src14.Load(at);
            return src15.Load(at);
        }
    }
}
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID, uint3 gid : SV_GroupID, uint gi : SV_GroupIndex) {
    uint count = jobs.Load(0);
    uint first = gid.x * 64u;
    if (first >= count) {
        return;
    }
    bool active = id.x < count;
    uint4 job = uint4(0, 0, 0, 0);
    uint record[5] = {0, 0, 0, 0, 0};
    uint cost = 0;
    uint asked = 0;
    uint kind = 0;
    uint words = 0;
    if (gi == 0) {
        largest_asked = 0;
        all_asked = 0;
    }
    if (active) {
        job = jobs.Load4(16 + id.x * 16);
        uint src_idx = job.x & 15u;
        kind = (job.x >> 4) & 15u;
        words = min((job.x >> 8) & 15u, 5u);
        for (uint w = 0; w < words; w++) {
            record[w] = load16(src_idx, job.y + w * 4u);
        }
        if (kind <= 1) {
            if (record[0] >= 1u << 23) {
                record[0] = 0;
                record[1] = 0;
            }
            record[1] = min(record[1], (1u << 26) / max(record[0], 1u));
            cost = record[0] * record[1];
        } else if (kind == 2) {
            uint3 g = uint3(record[0], record[1], record[2]);
            g = min(g, uint3(g.x <= WIDEST ? WIDEST : 65535u, 65535u, 65535u));
            if ((g.y != 0 && g.x > GROUPS / g.y) || (g.z != 0 && g.x * g.y > GROUPS / g.z)) {
                g = uint3(0, 0, 0);
            }
            cost = g.x * g.y * g.z * 64u;
            record[0] = g.x;
            record[1] = g.y;
            record[2] = g.z;
        } else {
            if (record[0] > 65535u) {
                record[0] = 0;
                record[1] = 0;
                record[2] = 0;
            } else {
                record[1] = 1;
                record[2] = 1;
            }
            asked = record[0];
            cost = record[0] * 128u;
        }
        cost *= job.x >> 16;
    }
    costs[gi] = cost;
    GroupMemoryBarrierWithGroupSync();
    if (active && kind > 2) {
        uint was;
        InterlockedMax(largest_asked, asked, was);
        InterlockedAdd(all_asked, min(asked, 1u << 24), was);
    }
    uint n = min(64u, count - first);
    if (gi == 0 && n > 0) {
        uint before;
        budget.InterlockedOr(0, 0, before);
        [allow_uav_condition]
        while (before < BUDGET) {
            uint next = before;
            for (uint j = 0; j < n; j++) {
                uint c = costs[j];
                if (c > 0 && next < BUDGET) {
                    next = (BUDGET - next < c) ? (REST ? BUDGET : next) : (next + c);
                }
            }
            if (next == before) break;
            uint prev;
            budget.InterlockedCompareExchange(0, before, next, prev);
            if (prev == before) break;
            before = prev;
        }
        uint at = before;
        uint refused = 0;
        uint biggest = 0;
        for (uint k = 0; k < n; k++) {
            uint c = costs[k];
            uint fit = 1;
            if (c > 0) {
                fit = (at < BUDGET && BUDGET - at >= c) ? 1u : 0u;
                at = (at >= BUDGET || BUDGET - at < c) ? (REST ? BUDGET : at) : (at + c);
                refused += 1 - fit;
                biggest = max(biggest, c);
            }
            fits[k] = fit;
        }
        uint told;
        if (refused > 0) {
            budget.InterlockedAdd(12, refused, told);
        }
        if (biggest >= (1u << 22)) {
            budget.InterlockedMax(16, biggest, told);
        }
    }
    GroupMemoryBarrierWithGroupSync();
    if (gi == 0 && n > 0 && all_asked > 0) {
        uint was;
        budget.InterlockedMax(4, largest_asked, was);
        budget.InterlockedAdd(8, all_asked, was);
    }
    if (!active) {
        return;
    }
    if (fits[gi] == 0) {
        record[0] = 0;
        record[1] = 0;
        if (kind > 1) {
            record[2] = 0;
        }
    }
    uint prefix_words = job.w & 0xffffu;
    if (prefix_words > 0u) {
        uint prefix_at = 32784u + (job.w >> 16) * 4u;
        for (uint p = 0; p < prefix_words; p++) {
            dst_args.Store(job.z + p * 4u, jobs.Load(prefix_at + p * 4u));
        }
    }
    uint args_dst = job.z + prefix_words * 4u;
    for (uint s = 0; s < words; s++) {
        dst_args.Store(args_dst + s * 4u, record[s]);
    }
}
"#;

/// The words of a record of `kind` (PC argument numbering).
pub(crate) fn words(kind: u32) -> Option<u32> {
    super::min_stride(kind).map(|bytes| bytes / 4)
}

/// A job's first word.
pub(crate) fn job(source: u32, kind: u32, times: u32) -> u32 {
    source | (kind << 4) | (words(kind).unwrap_or(0) << 8) | (times << 16)
}

/// Handle to a solo V1 record just placed in a W6 [`Table`], enabling zero-waste
/// lazy `1 -> 2` promotion into a prefixed multi-draw run if (and only if) the
/// next call actually joins it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SoloTicket {
    /// Freshly allocated job `job` at byte offset `rel` (`cursor == rel + SLOT`),
    /// registered in `known` under `key`. Upgraded in-place on `1 -> 2` promotion.
    Unique {
        job: u32,
        key: (u32, u32, u32),
        rel: u32,
    },
    /// Deduplicated onto an earlier job `job` (`times >= 2`) for `(source, offset, kind)`.
    /// Unshared (`times -= 1`) into a fresh contiguous pair if `1 -> 2` promotion fires.
    Shared {
        job: u32,
        source: u32,
        offset: u32,
        kind: u32,
    },
}

/// The jobs of a pass as the CPU fills them ([`SOURCE`]), and where it
/// keeps which record is where.
#[derive(Default)]
pub(crate) struct Table {
    /// The table in upload memory ([`TABLE`], [`TABLE_V2`], or [`TABLE_W6`] bytes).
    at: usize,
    /// The place of the first clamped record in the scratch buffer.
    base: u32,
    /// The host copies it can read, by number ([`crate::shadow::Shadow::id`];
    /// 0: none).
    sources: [u64; SOURCES_W6],
    /// Active source slot count (`SOURCES` for V1/V2, `SOURCES_W6` for W6).
    sources_len: u8,
    /// How many executions each job is charged for so far.
    times: Vec<u32>,
    /// Deduplicated unprefixed jobs: `(source, offset, kind) -> (job_index, dst_offset)`.
    known: std::collections::HashMap<(u32, u32, u32), (u32, u32)>,
    /// True when backed by [`TABLE_V2`] bytes and [`SOURCE_V2`].
    v2: bool,
    /// True when backed by [`TABLE_W6`] bytes and [`SOURCE_W6`].
    w6: bool,
    /// Maximum jobs (`JOBS` for V1/V2, `JOBS_W6` for W6).
    max_jobs: u32,
    /// Scratch byte capacity (`JOBS * SLOT` for V1/V2, up to `65,536` for W6).
    cap_bytes: u32,
    /// Prefix dword capacity (`PREFIX_DWORDS` for V2, `PREFIX_DWORDS_W6` for W6).
    max_prefix_dwords: u32,
    /// Bytes allocated so far inside `[0, cap_bytes]` when `v2` or `w6` is true.
    cursor: u32,
    /// Prefix dwords written so far inside `[0, max_prefix_dwords]` when `v2` or `w6` is true.
    prefix_used: u32,
}

impl Table {
    /// A table at `at`, with no job yet.
    ///
    /// # Safety
    /// `at` is [`TABLE`] bytes of mapped upload memory, 4-byte aligned, that
    /// live until the list that reads them is recorded and is not run
    /// before.
    pub(crate) unsafe fn new(at: *mut u8, base: u32, sources: [u64; SOURCES]) -> Table {
        // SAFETY: the caller's.
        unsafe { at.cast::<u32>().write_volatile(0) };
        let mut all_sources = [0u64; SOURCES_W6];
        all_sources[..SOURCES].copy_from_slice(&sources);
        Table {
            at: at as usize,
            base,
            sources: all_sources,
            sources_len: SOURCES as u8,
            max_jobs: JOBS,
            cap_bytes: JOBS * SLOT,
            ..Table::default()
        }
    }

    /// A V2 table at `at` backed by [`TABLE_V2`] bytes of mapped upload memory.
    ///
    /// # Safety
    /// `at` is [`TABLE_V2`] bytes of mapped upload memory, 4-byte aligned, that
    /// live until the list that reads them is recorded and is not run before.
    pub(crate) unsafe fn new_v2(at: *mut u8, base: u32, sources: [u64; SOURCES]) -> Table {
        // SAFETY: the caller's.
        unsafe { at.cast::<u32>().write_volatile(0) };
        let mut all_sources = [0u64; SOURCES_W6];
        all_sources[..SOURCES].copy_from_slice(&sources);
        Table {
            at: at as usize,
            base,
            sources: all_sources,
            sources_len: SOURCES as u8,
            v2: true,
            max_jobs: JOBS,
            cap_bytes: JOBS * SLOT,
            max_prefix_dwords: PREFIX_DWORDS,
            ..Table::default()
        }
    }

    /// A W6 wide table at `at` backed by [`TABLE_W6`] bytes of mapped upload memory
    /// and `cap_bytes` of scratch output space starting at `base`.
    ///
    /// # Safety
    /// `at` is [`TABLE_W6`] bytes of mapped upload memory, 4-byte aligned, that
    /// live until the list that reads them is recorded and is not run before.
    pub(crate) unsafe fn new_w6(
        at: *mut u8,
        base: u32,
        cap_bytes: u32,
        sources: [u64; SOURCES_W6],
    ) -> Table {
        // SAFETY: the caller's.
        unsafe { at.cast::<u32>().write_volatile(0) };
        Table {
            at: at as usize,
            base,
            sources,
            sources_len: SOURCES_W6 as u8,
            w6: true,
            max_jobs: JOBS_W6,
            cap_bytes,
            max_prefix_dwords: PREFIX_DWORDS_W6,
            ..Table::default()
        }
    }

    #[inline]
    pub(crate) fn is_w6(&self) -> bool {
        self.w6
    }

    #[inline]
    fn active_sources(&self) -> &[u64] {
        &self.sources[..usize::from(self.sources_len)]
    }

    #[inline]
    fn source_index(&self, id: u64) -> Option<u32> {
        if id == 0 {
            return None;
        }
        self.active_sources()
            .iter()
            .position(|&s| s == id)
            .map(|i| i as u32)
    }

    /// Whether a V2 record with `prefix_len` dwords and 16-byte-multiple `stride`
    /// can be placed next (and at `expected_at`, if `Some`).
    pub(crate) fn can_place_v2(
        &self,
        id: u64,
        offset: u64,
        kind: u32,
        stride: u32,
        prefix_len: usize,
        expected_at: Option<u64>,
    ) -> bool {
        if !self.v2 || self.source_index(id).is_none() {
            return false;
        }
        let Some(off) = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4)) else {
            return false;
        };
        let Some(w) = words(kind) else {
            return false;
        };
        if off.checked_add(w * 4).is_none() || self.times.len() as u32 >= self.max_jobs {
            return false;
        }
        let Ok(p_len) = u32::try_from(prefix_len) else {
            return false;
        };
        if p_len > 0xffff
            || self
                .prefix_used
                .checked_add(p_len)
                .is_none_or(|end| end > self.max_prefix_dwords)
        {
            return false;
        }
        let Some(min_bytes) = p_len.checked_add(w).and_then(|d| d.checked_mul(4)) else {
            return false;
        };
        if stride < min_bytes || !stride.is_multiple_of(16) {
            return false;
        }
        let rel = self.cursor.next_multiple_of(16);
        if rel.checked_add(stride).is_none_or(|end| end > self.cap_bytes) {
            return false;
        }
        let dst = u64::from(self.base + rel);
        expected_at.is_none_or(|exp| exp == dst)
    }

    /// Places a V2 record (`prefix` dwords followed by the clamped `kind` action
    /// words) into an aligned `stride`-byte slot of the batch scratch slice.
    pub(crate) fn place_v2(
        &mut self,
        id: u64,
        offset: u64,
        kind: u32,
        stride: u32,
        prefix: &[u32],
    ) -> Option<u64> {
        if !self.can_place_v2(id, offset, kind, stride, prefix.len(), None) {
            return None;
        }
        let source = self.source_index(id)?;
        let offset = offset as u32;
        let p_len = prefix.len() as u32;
        let p_off = self.prefix_used;
        let rel = self.cursor.next_multiple_of(16);
        let dst_off = self.base + rel;
        let i = self.times.len() as u32;
        self.times.push(1);
        self.prefix_used += p_len;
        self.cursor = rel + stride;
        let table = self.at as *mut u32;
        // SAFETY: `can_place_v2` verified `i < JOBS` and `p_off + p_len <= PREFIX_DWORDS`
        // inside the `TABLE_V2` upload mapping.
        unsafe {
            let prefix_dst = table.add((TABLE as usize / 4) + p_off as usize);
            for (k, &word) in prefix.iter().enumerate() {
                prefix_dst.add(k).write_volatile(word);
            }
            let to = table.add(4 + 4 * i as usize);
            to.write_volatile(job(source, kind, 1));
            to.add(1).write_volatile(offset);
            to.add(2).write_volatile(dst_off);
            to.add(3).write_volatile(p_len | (p_off << 16));
            table.write_volatile(i + 1);
        }
        Some(u64::from(dst_off))
    }

    /// Whether a W6 solo V1 record can be placed (either deduplicated or in a new 32B slot).
    pub(crate) fn can_place_w6_solo(&self, id: u64, offset: u64, kind: u32) -> bool {
        let Some(source) = self.source_index(id) else {
            return false;
        };
        if !self.w6 {
            return false;
        }
        let Some(off) = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4)) else {
            return false;
        };
        let Some(w) = words(kind) else {
            return false;
        };
        if off.checked_add(w * 4).is_none() {
            return false;
        }
        let key = (source, off, kind);
        if let Some(&(j, _)) = self.known.get(&key)
            && self.times[j as usize] < TIMES
        {
            return true;
        }
        if self.times.len() as u32 >= self.max_jobs {
            return false;
        }
        let rel = self.cursor.next_multiple_of(16);
        rel.checked_add(SLOT).is_some_and(|end| end <= self.cap_bytes)
    }

    /// Places an unprefixed solo V1 record (`32`B slot, deduplicated via `known`) into
    /// a W6 table and returns `(dst_offset, SoloTicket)` for potential `1 -> 2` promotion.
    pub(crate) fn place_w6_solo(
        &mut self,
        id: u64,
        offset: u64,
        kind: u32,
    ) -> Option<(u64, SoloTicket)> {
        if !self.w6 {
            return None;
        }
        let source = self.source_index(id)?;
        let offset = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4))?;
        offset.checked_add(words(kind)? * 4)?;
        let key = (source, offset, kind);
        let table = self.at as *mut u32;
        if let Some(&(i, dst_off)) = self.known.get(&key)
            && self.times[i as usize] < TIMES
        {
            self.times[i as usize] += 1;
            // SAFETY: `i < self.max_jobs` inside the `TABLE_W6` upload mapping.
            unsafe {
                table
                    .add(4 + 4 * i as usize)
                    .write_volatile(job(source, kind, self.times[i as usize]));
            }
            return Some((
                u64::from(dst_off),
                SoloTicket::Shared {
                    job: i,
                    source,
                    offset,
                    kind,
                },
            ));
        }
        let i = self.times.len() as u32;
        if i >= self.max_jobs {
            return None;
        }
        let rel = self.cursor.next_multiple_of(16);
        let end = rel.checked_add(SLOT)?;
        if end > self.cap_bytes {
            return None;
        }
        let dst_off = self.base + rel;
        self.cursor = end;
        self.times.push(1);
        self.known.insert(key, (i, dst_off));
        // SAFETY: `i < self.max_jobs` inside the `TABLE_W6` upload mapping.
        unsafe {
            let to = table.add(4 + 4 * i as usize);
            to.write_volatile(job(source, kind, 1));
            to.add(1).write_volatile(offset);
            to.add(2).write_volatile(dst_off);
            to.add(3).write_volatile(0);
            table.write_volatile(i + 1);
        }
        Some((
            u64::from(dst_off),
            SoloTicket::Unique {
                job: i,
                key,
                rel,
            },
        ))
    }

    /// Places a fresh unprefixed 32B V1 record strictly at `expected_at` (without
    /// deduplicating onto an earlier offset) so a pure V1 `pRootSignature == NULL`
    /// run with identical constants can extend contiguously at `step == SLOT`.
    pub(crate) fn place_w6_contiguous_v1(
        &mut self,
        id: u64,
        offset: u64,
        kind: u32,
        expected_at: u64,
    ) -> Option<u64> {
        if !self.w6 {
            return None;
        }
        let source = self.source_index(id)?;
        let offset = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4))?;
        offset.checked_add(words(kind)? * 4)?;
        let i = self.times.len() as u32;
        if i >= self.max_jobs {
            return None;
        }
        let rel = self.cursor.next_multiple_of(16);
        let dst_off = self.base + rel;
        if u64::from(dst_off) != expected_at {
            return None;
        }
        let end = rel.checked_add(SLOT)?;
        if end > self.cap_bytes {
            return None;
        }
        self.cursor = end;
        self.times.push(1);
        let table = self.at as *mut u32;
        // SAFETY: `i < self.max_jobs` inside the `TABLE_W6` upload mapping.
        unsafe {
            let to = table.add(4 + 4 * i as usize);
            to.write_volatile(job(source, kind, 1));
            to.add(1).write_volatile(offset);
            to.add(2).write_volatile(dst_off);
            to.add(3).write_volatile(0);
            table.write_volatile(i + 1);
        }
        Some(expected_at)
    }

    /// Whether `ticket` (Call #0) and `(id1, offset1, kind)` (Call #1) can be promoted
    /// into a 2-record prefixed run of `stride` bytes (`prefix_len` dwords per record).
    pub(crate) fn can_promote_w6(
        &self,
        ticket: SoloTicket,
        (id1, offset1, kind): (u64, u64, u32),
        stride: u32,
        prefix_len: usize,
    ) -> bool {
        if !self.w6 || self.source_index(id1).is_none() {
            return false;
        }
        let Some(off1) = u32::try_from(offset1).ok().filter(|o| o.is_multiple_of(4)) else {
            return false;
        };
        let Some(w) = words(kind) else {
            return false;
        };
        if off1.checked_add(w * 4).is_none() {
            return false;
        }
        let Ok(p_len) = u32::try_from(prefix_len) else {
            return false;
        };
        if p_len == 0
            || p_len > 0xffff
            || p_len
                .checked_mul(2)
                .and_then(|need| self.prefix_used.checked_add(need))
                .is_none_or(|end| end > self.max_prefix_dwords)
        {
            return false;
        }
        let Some(min_bytes) = p_len.checked_add(w).and_then(|d| d.checked_mul(4)) else {
            return false;
        };
        if stride < min_bytes || !stride.is_multiple_of(16) {
            return false;
        }
        let Some(pair_bytes) = stride.checked_mul(2) else {
            return false;
        };
        let in_place = matches!(
            ticket,
            SoloTicket::Unique { job, rel, .. }
                if job + 1 == self.times.len() as u32 && self.cursor == rel + SLOT
        );
        if in_place {
            let SoloTicket::Unique { rel, .. } = ticket else {
                return false;
            };
            (self.times.len() as u32) < self.max_jobs
                && rel.checked_add(pair_bytes).is_some_and(|end| end <= self.cap_bytes)
        } else {
            let rel = self.cursor.next_multiple_of(16);
            (self.times.len() as u32)
                .checked_add(2)
                .is_some_and(|jobs_end| jobs_end <= self.max_jobs)
                && rel.checked_add(pair_bytes).is_some_and(|end| end <= self.cap_bytes)
        }
    }

    /// Promotes `ticket` (Call #0) and `(id1, offset1, kind)` (Call #1) into a contiguous
    /// 2-record prefixed run `[run_base, run_base + stride]` and returns `run_base`.
    pub(crate) fn promote_w6_pair(
        &mut self,
        ticket: SoloTicket,
        (id1, offset1, kind): (u64, u64, u32),
        stride: u32,
        prefix0: &[u32],
        prefix1: &[u32],
    ) -> Option<u64> {
        if prefix0.len() != prefix1.len()
            || !self.can_promote_w6(ticket, (id1, offset1, kind), stride, prefix0.len())
        {
            return None;
        }
        let src1 = self.source_index(id1)?;
        let off1 = offset1 as u32;
        let p_len = prefix0.len() as u32;
        let p_off0 = self.prefix_used;
        let p_off1 = p_off0 + p_len;
        let table = self.at as *mut u32;
        let prefix_base_words = (TABLE_W6_JOBS_END as usize) / 4;

        if let SoloTicket::Unique {
            job: j0,
            key: key0,
            rel: rel0,
        } = ticket
            && j0 + 1 == self.times.len() as u32
            && self.cursor == rel0 + SLOT
        {
            if self.known.get(&key0).is_some_and(|&(idx, _)| idx == j0) {
                self.known.remove(&key0);
            }
            let j1 = j0 + 1;
            let dst0 = self.base + rel0;
            let dst1 = dst0 + stride;
            self.times.push(1);
            self.prefix_used = p_off1 + p_len;
            self.cursor = rel0 + stride * 2;
            // SAFETY: `can_promote_w6` verified `j1 < self.max_jobs` and prefix bounds
            // inside the `TABLE_W6` upload mapping.
            unsafe {
                let p_dst0 = table.add(prefix_base_words + p_off0 as usize);
                for (k, &word) in prefix0.iter().enumerate() {
                    p_dst0.add(k).write_volatile(word);
                }
                let p_dst1 = table.add(prefix_base_words + p_off1 as usize);
                for (k, &word) in prefix1.iter().enumerate() {
                    p_dst1.add(k).write_volatile(word);
                }
                let to0 = table.add(4 + 4 * j0 as usize);
                to0.add(3).write_volatile(p_len | (p_off0 << 16));

                let to1 = table.add(4 + 4 * j1 as usize);
                to1.write_volatile(job(src1, kind, 1));
                to1.add(1).write_volatile(off1);
                to1.add(2).write_volatile(dst1);
                to1.add(3).write_volatile(p_len | (p_off1 << 16));
                table.write_volatile(j1 + 1);
            }
            return Some(u64::from(dst0));
        }

        let (src0, off0) = match ticket {
            SoloTicket::Shared {
                job: j_prev,
                source,
                offset,
                kind: k0,
            } => {
                if self.times[j_prev as usize] > 1 {
                    self.times[j_prev as usize] -= 1;
                    // SAFETY: `j_prev < self.max_jobs` inside `TABLE_W6`.
                    unsafe {
                        table
                            .add(4 + 4 * j_prev as usize)
                            .write_volatile(job(source, k0, self.times[j_prev as usize]));
                    }
                }
                (source, offset)
            }
            SoloTicket::Unique { key, .. } => (key.0, key.1),
        };
        let rel_run = self.cursor.next_multiple_of(16);
        let dst0 = self.base + rel_run;
        let dst1 = dst0 + stride;
        let j0 = self.times.len() as u32;
        let j1 = j0 + 1;
        self.times.push(1);
        self.times.push(1);
        self.prefix_used = p_off1 + p_len;
        self.cursor = rel_run + stride * 2;
        // SAFETY: `can_promote_w6` verified `j1 < self.max_jobs` and prefix bounds
        // inside the `TABLE_W6` upload mapping.
        unsafe {
            let p_dst0 = table.add(prefix_base_words + p_off0 as usize);
            for (k, &word) in prefix0.iter().enumerate() {
                p_dst0.add(k).write_volatile(word);
            }
            let p_dst1 = table.add(prefix_base_words + p_off1 as usize);
            for (k, &word) in prefix1.iter().enumerate() {
                p_dst1.add(k).write_volatile(word);
            }
            let to0 = table.add(4 + 4 * j0 as usize);
            to0.write_volatile(job(src0, kind, 1));
            to0.add(1).write_volatile(off0);
            to0.add(2).write_volatile(dst0);
            to0.add(3).write_volatile(p_len | (p_off0 << 16));

            let to1 = table.add(4 + 4 * j1 as usize);
            to1.write_volatile(job(src1, kind, 1));
            to1.add(1).write_volatile(off1);
            to1.add(2).write_volatile(dst1);
            to1.add(3).write_volatile(p_len | (p_off1 << 16));
            table.write_volatile(j1 + 1);
        }
        Some(u64::from(dst0))
    }

    /// Whether a subsequent W6 record (`k >= 2`) can be appended at `expected_at`.
    pub(crate) fn can_append_w6(
        &self,
        id: u64,
        offset: u64,
        kind: u32,
        stride: u32,
        prefix_len: usize,
        expected_at: u64,
    ) -> bool {
        if !self.w6 || self.source_index(id).is_none() {
            return false;
        }
        let Some(off) = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4)) else {
            return false;
        };
        let Some(w) = words(kind) else {
            return false;
        };
        if off.checked_add(w * 4).is_none() || self.times.len() as u32 >= self.max_jobs {
            return false;
        }
        let Ok(p_len) = u32::try_from(prefix_len) else {
            return false;
        };
        if p_len == 0
            || p_len > 0xffff
            || self
                .prefix_used
                .checked_add(p_len)
                .is_none_or(|end| end > self.max_prefix_dwords)
        {
            return false;
        }
        let Some(min_bytes) = p_len.checked_add(w).and_then(|d| d.checked_mul(4)) else {
            return false;
        };
        if stride < min_bytes || !stride.is_multiple_of(16) {
            return false;
        }
        let rel = self.cursor.next_multiple_of(16);
        if rel.checked_add(stride).is_none_or(|end| end > self.cap_bytes) {
            return false;
        }
        u64::from(self.base + rel) == expected_at
    }

    /// Appends record `k >= 2` to an active W6 promoted run at `expected_at`.
    pub(crate) fn append_w6_run(
        &mut self,
        id: u64,
        offset: u64,
        kind: u32,
        stride: u32,
        prefix: &[u32],
        expected_at: u64,
    ) -> Option<u64> {
        if !self.can_append_w6(id, offset, kind, stride, prefix.len(), expected_at) {
            return None;
        }
        let source = self.source_index(id)?;
        let offset = offset as u32;
        let p_len = prefix.len() as u32;
        let p_off = self.prefix_used;
        let rel = self.cursor.next_multiple_of(16);
        let dst_off = self.base + rel;
        let i = self.times.len() as u32;
        self.times.push(1);
        self.prefix_used += p_len;
        self.cursor = rel + stride;
        let table = self.at as *mut u32;
        let prefix_base_words = (TABLE_W6_JOBS_END as usize) / 4;
        // SAFETY: `can_append_w6` verified `i < self.max_jobs` and prefix bounds
        // inside the `TABLE_W6` upload mapping.
        unsafe {
            let prefix_dst = table.add(prefix_base_words + p_off as usize);
            for (k, &word) in prefix.iter().enumerate() {
                prefix_dst.add(k).write_volatile(word);
            }
            let to = table.add(4 + 4 * i as usize);
            to.write_volatile(job(source, kind, 1));
            to.add(1).write_volatile(offset);
            to.add(2).write_volatile(dst_off);
            to.add(3).write_volatile(p_len | (p_off << 16));
            table.write_volatile(i + 1);
        }
        Some(u64::from(dst_off))
    }

    /// The place in the scratch buffer of the record of `kind` at `offset`
    /// of the host copy `id`, once the pass has run: a job of it is added if
    /// there is none. `None` if the pass cannot read that copy or has no
    /// room for another job.
    pub(crate) fn place(&mut self, id: u64, offset: u64, kind: u32) -> Option<u64> {
        if self.w6 {
            return self.place_w6_solo(id, offset, kind).map(|(at, _)| at);
        }
        if self.v2 {
            return self.place_v2(id, offset, kind, SLOT, &[]);
        }
        let source = self.source_index(id)?;
        let offset = u32::try_from(offset).ok().filter(|o| o.is_multiple_of(4))?;
        offset.checked_add(words(kind)? * 4)?;
        let key = (source, offset, kind);
        let table = self.at as *mut u32;
        if let Some(&(i, dst_off)) = self.known.get(&key)
            && self.times[i as usize] < TIMES
        {
            self.times[i as usize] += 1;
            // SAFETY: the job's own word of the table ([`Table::new`]).
            unsafe { table.add(4 + 4 * i as usize).write_volatile(job(source, kind, self.times[i as usize])) };
            return Some(u64::from(dst_off));
        }
        let i = self.times.len() as u32;
        if i == self.max_jobs {
            return None;
        }
        let dst_off = self.base + i * SLOT;
        self.times.push(1);
        self.known.insert(key, (i, dst_off));
        // SAFETY: inside the table: fewer than [`JOBS`] jobs before it.
        unsafe {
            let to = table.add(4 + 4 * i as usize);
            to.write_volatile(job(source, kind, 1));
            to.add(1).write_volatile(offset);
            to.add(2).write_volatile(dst_off);
            to.add(3).write_volatile(0);
            table.write_volatile(i + 1);
        }
        Some(u64::from(dst_off))
    }
}

/// Title ranges shaders were declared to write since a pass was recorded
/// (`VICTORY_INDIRECT_BATCH=3`): a record in none of them is as the pass
/// read it. Past [`WriteLog::MOST`] ranges every record counts as written.
#[derive(Default)]
pub(crate) struct WriteLog {
    /// Start and end of each range.
    ranges: Vec<(u64, u64)>,
    full: bool,
}

impl WriteLog {
    const MOST: usize = 4096;

    /// Shaders may write `len` bytes from `address` on.
    pub(crate) fn note(&mut self, address: u64, len: u64) {
        let end = address.saturating_add(len);
        if self.full || end == address {
            return;
        }
        // The same views are declared by dispatch after dispatch.
        if let Some(last) = self.ranges.last_mut()
            && address <= last.1
            && last.0 <= end
        {
            *last = (last.0.min(address), last.1.max(end));
            return;
        }
        if self.ranges.iter().any(|&(a, b)| a <= address && end <= b) {
            return;
        }
        if self.ranges.len() == Self::MOST {
            self.ranges = Vec::new();
            self.full = true;
            return;
        }
        self.ranges.push((address, end));
    }

    /// Whether shaders may have written any of `len` bytes from `address` on.
    pub(crate) fn touches(&self, address: u64, len: u64) -> bool {
        let end = address.saturating_add(len);
        self.full || self.ranges.iter().any(|&(a, b)| address < b && a < end)
    }
}

/// Records the pass over the table at `jobs` (a host address) into `dst`,
/// which is in state `before` and left in `INDIRECT_ARGUMENT`: after every
/// earlier shader write (the title's argument passes) if `wait`, before
/// what reads the clamped records.
#[cfg(test)]
pub(super) fn record(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    dst: (&ID3D12Resource, D3D12_RESOURCE_STATES),
    budget: u64,
    sources: [u64; SOURCES],
    jobs: u64,
    wait: bool,
) {
    record_with_uavs(c, l, dst, budget, sources, None, jobs, wait);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record_with_uavs(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, before): (&ID3D12Resource, D3D12_RESOURCE_STATES),
    budget: u64,
    sources: [u64; SOURCES],
    scoped: Option<(&ID3D12Resource, &[&ID3D12Resource])>,
    jobs: u64,
    wait: bool,
) {
    let after = transition(
        dst,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
    );
    // SAFETY: an open list; our root signature and pipeline; live buffers:
    // the sources and the table are read in the common state (promoted).
    unsafe {
        if let Some((budget_buf, source_bufs)) = scoped {
            #[cfg(feature = "diagnostics")]
            let waits = crate::copystat::barrier_test() & 2 == 0;
            #[cfg(not(feature = "diagnostics"))]
            let waits = true;
            let mut uavs: [&ID3D12Resource; SOURCES + 1] = [budget_buf; SOURCES + 1];
            let n = source_bufs.len().min(SOURCES);
            uavs[..n].copy_from_slice(&source_bufs[..n]);
            uavs[n] = budget_buf;
            let (first, first_len) =
                pre_clamp_barriers::<{ SOURCES + 2 }>(&uavs[..=n], dst, before, wait && waits);
            crate::barstat::rb(l, &first[..first_len]);
        } else {
            let moved = transition(dst, before, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            if wait {
                crate::barstat::rb(l, &[uav_barrier(), moved]);
            } else {
                crate::barstat::rb(l, &[moved]);
            }
        }
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        for (i, source) in sources.into_iter().enumerate() {
            l.SetComputeRootShaderResourceView(i as u32, source);
        }
        l.SetComputeRootShaderResourceView(SOURCES as u32, jobs);
        l.SetComputeRootUnorderedAccessView(SOURCES as u32 + 1, dst.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(SOURCES as u32 + 2, budget);
        l.Dispatch(JOBS.div_ceil(64), 1, 1);
        // Nothing else the pass writes is read before the next full wait
        // (the budget, by the next pass): only the records have to be there.
        crate::barstat::rb(l, &[after]);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record_w6_with_uavs(
    c: &Clamp,
    l: &ID3D12GraphicsCommandList,
    (dst, before): (&ID3D12Resource, D3D12_RESOURCE_STATES),
    budget: u64,
    sources: [u64; SOURCES_W6],
    scoped: (&ID3D12Resource, &[&ID3D12Resource]),
    jobs: u64,
    wait: bool,
) {
    let after = transition(
        dst,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
    );
    let (budget_buf, source_bufs) = scoped;
    #[cfg(feature = "diagnostics")]
    let waits = crate::copystat::barrier_test() & 2 == 0;
    #[cfg(not(feature = "diagnostics"))]
    let waits = true;
    let mut uavs: [&ID3D12Resource; SOURCES_W6 + 1] = [budget_buf; SOURCES_W6 + 1];
    let n = source_bufs.len().min(SOURCES_W6);
    uavs[..n].copy_from_slice(&source_bufs[..n]);
    uavs[n] = budget_buf;
    let (first, first_len) =
        pre_clamp_barriers::<{ SOURCES_W6 + 2 }>(&uavs[..=n], dst, before, wait && waits);
    // SAFETY: an open list; our 16-source root signature and pipeline; live buffers.
    unsafe {
        crate::barstat::rb(l, &first[..first_len]);
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        for (i, source) in sources.into_iter().enumerate() {
            l.SetComputeRootShaderResourceView(i as u32, source);
        }
        l.SetComputeRootShaderResourceView(SOURCES_W6 as u32, jobs);
        l.SetComputeRootUnorderedAccessView(SOURCES_W6 as u32 + 1, dst.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(SOURCES_W6 as u32 + 2, budget);
        l.Dispatch(JOBS_W6.div_ceil(64), 1, 1);
        crate::barstat::rb(l, &[after]);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        JOBS, JOBS_W6, PREFIX_DWORDS, PREFIX_DWORDS_W6, SLOT, SOURCES_W6, SoloTicket, TABLE,
        TABLE_V2, TABLE_W6, TABLE_W6_JOBS_END, Table, WriteLog, job,
    };

    #[test]
    fn v2_table_places_aligned_records_and_prefixes_within_bounds() {
        let mut backing = vec![0u32; (TABLE_V2 as usize) / 4];
        // SAFETY: `backing` is `TABLE_V2` bytes, 4-byte aligned, live for the test.
        let mut table = unsafe { Table::new_v2(backing.as_mut_ptr().cast(), 8192, [11, 22, 0, 0]) };
        // Dispatch (kind 2 = 3 words) + 3 prefix dwords = 24B -> 32B stride.
        assert!(table.can_place_v2(11, 0, 2, 32, 3, Some(8192)));
        let at0 = table.place_v2(11, 0, 2, 32, &[0xaa, 0xbb, 0xcc]).unwrap();
        assert_eq!(at0, 8192);
        assert!(table.can_place_v2(22, 64, 2, 32, 3, Some(8192 + 32)));
        assert!(!table.can_place_v2(22, 64, 2, 32, 3, Some(8192 + 64)));
        let at1 = table.place_v2(22, 64, 2, 32, &[1, 2, 3]).unwrap();
        assert_eq!(at1, 8192 + 32);
        assert_eq!(backing[0], 2);
        let p_base = (TABLE as usize) / 4;
        assert_eq!(&backing[p_base..p_base + 6], &[0xaa, 0xbb, 0xcc, 1, 2, 3]);
        // Non-16B stride or stride smaller than prefix + action words is rejected.
        assert!(!table.can_place_v2(11, 0, 2, 24, 3, None));
        assert!(!table.can_place_v2(11, 0, 2, 16, 3, None));
        // Overflowing `JOBS * SLOT` or `PREFIX_DWORDS` returns `None`.
        assert!(table.place_v2(11, 0, 2, JOBS * SLOT, &[0; 1]).is_none());
        assert!(table.place_v2(11, 0, 2, 32, &vec![0u32; PREFIX_DWORDS as usize]).is_none());
    }

    #[test]
    fn w6_table_deduplicates_solo_and_promotes_unique_and_shared_in_place() {
        let mut backing = vec![0u32; (TABLE_W6 as usize) / 4];
        let mut sources = [0u64; SOURCES_W6];
        for (i, slot) in sources.iter_mut().enumerate() {
            *slot = 100 + i as u64;
        }
        // SAFETY: `backing` is `TABLE_W6` bytes, 4-byte aligned, live for the test.
        let mut table =
            unsafe { Table::new_w6(backing.as_mut_ptr().cast(), 0, JOBS_W6 * SLOT, sources) };
        assert!(table.is_w6());

        // 1. Solo placement on source #15 (`id = 115`) deduplicates on repeated `(source, off, kind)`.
        let (solo0, t0) = table.place_w6_solo(115, 64, 10).expect("solo0");
        assert_eq!(solo0, 0);
        assert!(matches!(t0, SoloTicket::Unique { job: 0, rel: 0, .. }));
        let (solo0_dup, t0_dup) = table.place_w6_solo(115, 64, 10).expect("solo0 dup");
        assert_eq!(solo0_dup, 0);
        assert_eq!(
            t0_dup,
            SoloTicket::Shared {
                job: 0,
                source: 15,
                offset: 64,
                kind: 10,
            }
        );
        // Job 0 has `times == 2`, `prefix_words == 0`, and `count == 1`.
        assert_eq!(backing[0], 1);
        assert_eq!(backing[4], job(15, 10, 2));
        assert_eq!(backing[7], 0);

        // 2. Promoting `t0_dup` (`Shared`) decrements job 0's `times` back to 1 (leaving
        //    the first solo draw's unprefixed slot 0 intact!) and allocates a fresh
        //    64B-strided pair at `[32, 96]`!
        let p0 = [1u32, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        let p1 = [11u32, 12, 13, 14, 15, 16, 17, 18, 19, 20];
        let run_base = table
            .promote_w6_pair(t0_dup, (103, 128, 10), 64, &p0, &p1)
            .expect("promote shared");
        assert_eq!(run_base, 32);
        assert_eq!(backing[4], job(15, 10, 1));
        assert_eq!(backing[0], 3);
        let p_words_base = (TABLE_W6_JOBS_END as usize) / 4;
        assert_eq!(&backing[p_words_base..p_words_base + 10], &p0);
        assert_eq!(&backing[p_words_base + 10..p_words_base + 20], &p1);

        // 3. Appending a 3rd record to that promoted run lands at `32 + 2 * 64 = 160`.
        let p2 = [21u32; 10];
        let at2 = table
            .append_w6_run(107, 256, 10, 64, &p2, 160)
            .expect("append run");
        assert_eq!(at2, 160);
        assert_eq!(backing[0], 4);

        // 4. Subsequent solo placement at non-32*i cursor (`224`) upgrades in-place (`Unique`)
        //    with zero wasted bytes and removes itself from `known` so later solo calls get
        //    their own clean unprefixed slot.
        let (solo_next, t_unique) = table.place_w6_solo(102, 512, 1).expect("unique solo");
        assert_eq!(solo_next, 224);
        let run2_base = table
            .promote_w6_pair(t_unique, (102, 544, 1), 64, &p0, &p1)
            .expect("promote unique in place");
        assert_eq!(run2_base, 224);
        assert_eq!(backing[0], 6);

        // A later unjoined solo call with the same `(102, 512, 1)` MUST NOT alias `224`
        // (which now carries a prefix); it allocates a fresh unprefixed slot at `224 + 128 = 352`
        // and deduplicates cleanly from there on.
        let (clean_solo, _) = table.place_w6_solo(102, 512, 1).expect("clean solo after promote");
        assert_eq!(clean_solo, 352);
        let (clean_solo_dup, _) = table.place_w6_solo(102, 512, 1).expect("clean solo dup");
        assert_eq!(clean_solo_dup, 352);

        // Overflowing prefix capacity is rejected cleanly without mutating state.
        assert!(!table.can_append_w6(
            102,
            0,
            1,
            64,
            PREFIX_DWORDS_W6 as usize,
            384
        ));
    }

    #[test]
    fn write_log() {
        let mut log = WriteLog::default();
        assert!(!log.touches(0x1000, 16));
        log.note(0x1000, 0x100);
        log.note(0x1000, 0x100);
        log.note(0x1080, 0x100);
        assert_eq!(log.ranges, [(0x1000, 0x1180)]);
        assert!(log.touches(0x1170, 16));
        assert!(log.touches(0xff8, 16));
        assert!(!log.touches(0x1180, 16));
        assert!(!log.touches(0xff0, 16));
        log.note(0x8000, 0);
        assert!(!log.touches(0x8000, 4));
        log.note(0x9000, 0x10);
        log.note(0x1010, 0x10);
        assert_eq!(log.ranges, [(0x1000, 0x1180), (0x9000, 0x9010)]);
    }

    #[test]
    fn write_log_full() {
        let mut log = WriteLog::default();
        for i in 0..WriteLog::MOST as u64 {
            log.note(i * 0x100, 0x10);
        }
        assert!(!log.touches(0x80, 16));
        log.note(u64::MAX - 0x100, 0x10);
        assert!(log.full);
        assert!(log.touches(0x80, 16));
    }
}
