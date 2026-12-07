//! Textures the GPU writes and the title's CPU reads, and range-tracked
//! readback objects (S7 — ported from `Larp/larp-main` v1.2.0 `copyback.rs`).
//!
//! Gated behind `VICTORY_LS_COPYBACK=1` (default OFF).
//!
//! **Readback buffers** ([`buffers`]): one per texture the card writes and
//! the title's CPU reads, a readback buffer of the layer's that the title's
//! readers read directly, filled by a copy behind each submission that
//! wrote the texture ([`behind`]; an item's block, by its copy in the
//! title's list). The host keeps what it writes into a texture on the
//! host, so the texture's title memory holds what it held before; nothing
//! is landed there. The title reaches a buffer two ways:
//! - by address: the water's targets and the readback items over a texture
//!   the card writes, where the title took the texture's own memory (the
//!   front end replaces those functions);
//! - by a read Map ([`mapped`]): the textures the title Maps with a read
//!   lock (the exposure value targets, the trail map's byte grids, the 1k
//!   block), whose Map is answered with the buffer's address in place of
//!   the texture's memory.
//!
//! A read never waits for a copy. The title reads the Mapped targets a
//! frame after recording their write, with no fence (the exposure targets
//! and the byte grids alternate between two targets, so what it reads on
//! the console is the previous write of the same target), and a wait at
//! the Map would hold the recording thread until the card finished the
//! frame before.
//!
//! In diagnostics builds the title's read points
//! judge the buffer they read: a read Map, the water's samplers and the
//! query step, whether a copy into it had run, or one two frames old or
//! more is still in the air ([`check`], `buffers::judge_read`).
//!
//! **Readback objects** ([`readbacks::Readback`]):
//! the buffers the title creates with the readback mark and a
//! GPU-write bind, in either heap (the readback rings of
//! `gbuf_readback_create`). Each is taken as the GPU's at its creation
//! (`crate::wcheap::registering`): one card buffer, never refreshed, asked
//! about, snapshotted or compared. The ranges a list declares written in
//! it (shader writes, copies into it: `crate::shadow::Shadow::gpu_writes`)
//! are copied behind the submission, in the same list as the textures', and
//! land at the title's address once it has run. The title's read lock
//! (`gbuf_readback_try_lock`, 2 to 3 frames after the mark, no fence) waits
//! for nothing: it finds the newest copy landed. A lock's close compares
//! title memory with what the layer last left there: a CPU write (the vfx
//! triangle collection's seed) goes up whole to the card.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{Host, HostList};
use crate::resource::HostTexture;

pub mod buffers;
pub(crate) mod readbacks;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// Whether host state `state` writes the texture: render target,
/// unordered access, depth write, copy or resolve destination.
pub(crate) fn writes(state: u32) -> bool {
    const WRITE_STATES: u32 = 0x4 | 0x8 | 0x10 | 0x400 | 0x1000;
    state & WRITE_STATES != 0
}

/// A copy into a texture's readback buffer recorded behind a submission,
/// sent in that frame: counted once the submission has run ([`ran`]).
pub(crate) struct Back(Arc<buffers::Kept>, u64);

// ----- Counts -----

/// Texture Maps seen ([`mapped`]): of a read lock of a texture the host
/// writes or wrote; of a read lock of one the title fills that the host
/// never wrote (left alone); of a lock that may write; whose out pointer is
/// not a lock of `tex_lock`'s for this resource (mode not known, left
/// alone).
const MAP_READ: usize = 0;
const MAP_READ_TITLE: usize = 1;
const MAP_WRITE: usize = 2;
const MAP_NO_LOCK: usize = 3;
/// Read Maps of a texture the host writes or wrote: answered with its
/// readback buffer; with title memory, as the buffer was refused, or as the
/// lock's offset of the subresource is not 0 (a premise).
const MAP_BUFFER: usize = 4;
const MAP_REFUSED: usize = 5;
const MAP_OFFSET: usize = 6;
/// The water samplers' calls the check saw (diagnostics), by set; of set
/// B's, those of a slot whose written flag is not set (the title reads
/// zeros by its own rule).
#[cfg(feature = "diagnostics")]
const WATER_READS: usize = 7; // + set
#[cfg(feature = "diagnostics")]
const WATER_UNWRITTEN: usize = 9;
const N: usize = 10;

static EVER: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];

fn add(i: usize, n: u64) {
    EVER[i].fetch_add(n, Relaxed);
}

// ----- Read Maps -----

/// The mode of the title's lock this Map of texture `resource` serves, if
/// `out` is that lock. `tex_lock` 0x145121690 maps a texture with Map
/// (sub 0, the subresource's range, out = the lock itself: `r9 = rsi =
/// lock` at 0x145121863), so `out` is a `rage_tex_lock` whose +0x30 is the
/// title's texture, whose +0x20 is this resource, and whose +0x3C is the
/// mode the caller set (1 read, 2 write, 3 read-write, 4 discard, 5
/// no-overwrite) [V]. Anything else has no mode here (`None`).
fn lock_mode(resource: crate::object::This, out: *mut *mut u8) -> Option<u8> {
    let mut lock = [0u8; 64];
    if out.is_null() || !crate::host::read_title(out.cast_const().cast(), &mut lock) {
        return None;
    }
    let object = usize::from_le_bytes(lock[0x30..0x38].try_into().ok()?);
    if object == 0 {
        return None;
    }
    let mut d3d = [0u8; 8];
    if !crate::host::read_title(object.wrapping_add(0x20) as *const u8, &mut d3d)
        || usize::from_le_bytes(d3d) != resource as usize
    {
        return None;
    }
    Some(lock[0x3C])
}

/// A Map of texture `resource` with read range `read` and out pointer
/// `out` (`crate::resource` `map`): the address to hand the title in place
/// of the texture's memory, if any.
///
/// A read lock (mode 1) of a texture the host writes or wrote is the
/// title's statement that its CPU reads what the GPU wrote there: the
/// exposure value targets, the trail map's byte grids, the 1k block.
/// It is answered with the
/// texture's readback buffer (`buffers`, [`buffers::Case::ReadMap`]), made
/// at the first such Map and filled behind each submission that writes the
/// texture, once behind the next for a write sent before. `tex_lock` adds
/// the subresource's offset in its layout to the answer, the read range's
/// start (0 for these: one level, one slice); a buffer holds subresource 0
/// at its start, so a Map with another offset keeps title memory (counted,
/// said once). A texture `buffers` refuses keeps title memory too, with no
/// copies (counted, said once with the reason). Any other Map is answered
/// with the texture's memory.
pub(crate) fn mapped(
    resource: crate::object::This,
    read: *const std::ffi::c_void,
    out: *mut *mut u8,
) -> Option<*mut u8> {
    const READ: u8 = 1;
    match lock_mode(resource, out) {
        None => {
            add(MAP_NO_LOCK, 1);
            return None;
        }
        Some(READ) => {}
        Some(_) => {
            add(MAP_WRITE, 1);
            return None;
        }
    }
    if crate::resource::title_fills(resource) && !crate::resource::host_wrote(resource) {
        add(MAP_READ_TITLE, 1);
        return None;
    }
    add(MAP_READ, 1);
    // The read range's start (`D3D12_RANGE::Begin`): the offset the title
    // adds to the answer.
    let mut begin = [0u8; 8];
    let offset = if read.is_null() || !crate::host::read_title(read.cast(), &mut begin) {
        0
    } else {
        usize::from_le_bytes(begin)
    };
    if offset != 0 {
        add(MAP_OFFSET, 1);
        once!(
            resource = format_args!("{:#x}", resource as usize),
            offset,
            "a read Map of a texture the card writes adds an offset to its answer: answered with title memory, \
             which holds no copy of the card's"
        );
        return None;
    }
    match buffers::texture_buffer(resource as usize, buffers::Case::ReadMap) {
        Ok(address) => {
            add(MAP_BUFFER, 1);
            #[cfg(feature = "diagnostics")]
            buffers::judge_read(address);
            Some(address as *mut u8)
        }
        Err(why) => {
            add(MAP_REFUSED, 1);
            once!(
                resource = format_args!("{:#x}", resource as usize),
                why,
                "a read Map of a texture the card writes has no readback buffer: answered with title memory, which \
                 holds no copy of the card's"
            );
            None
        }
    }
}

// ----- The copies -----

/// The list behind submission `number` of `runs` that copies each texture
/// read through a readback buffer that their lists wrote (and each asked
/// for since the last submission) into its buffer (`buffers`), and the
/// readback objects' ranges they wrote (`readbacks`), leaving each texture
/// in the layouts/states it has. Called once the runs' layouts/states are
/// applied (`HostList::layouts_submitted` / `HostList::prelude`), so each
/// host texture's layouts or legacy states are those the runs leave it in.
/// The textures it takes to the copy layout and back go into `moved` (by
/// host copy), for the order between the host queues.
pub(crate) fn behind(
    host: &Host,
    runs: &[&HostList],
    number: u64,
    moved: &mut Vec<usize>,
) -> Option<ID3D12CommandList> {
    const COPY_SOURCE: u32 = 0x800;
    let last = runs.last()?;
    // The textures read through a buffer that the runs' lists wrote.
    let kept = buffers::written(runs);
    // The readback objects the runs' lists wrote, and the check's compares.
    let buffer_copies = readbacks::copies(host, runs, number);
    if kept.is_empty() && buffer_copies.is_empty() {
        return None;
    }
    let frame = crate::frame::current();
    // Every host texture copied, once.
    let mut sources: Vec<&Arc<HostTexture>> = Vec::new();
    for (_, copy) in &kept {
        if !sources.iter().any(|s| Arc::ptr_eq(s, copy)) {
            sources.push(copy);
        }
    }
    // Behind the runs' lists each is in the layouts/states they leave it in:
    // taken to where a copy reads it, where those do not hold that, and back.
    // Supports S9 Enhanced Barriers (`barriers::on()`) with clean legacy
    // `ResourceBarrier` fallback when Enhanced Barriers are OFF (or for
    // layer-owned legacy textures with `copy.rest().is_some()`).
    let enhanced = crate::barriers::on();
    let mut to_enh = Vec::new();
    let mut from_enh = Vec::new();
    let mut to_legacy = Vec::new();
    let mut from_legacy = Vec::new();
    for copy in &sources {
        if enhanced && copy.rest().is_none() {
            let (there, back) = crate::barriers::bracket(copy, crate::barriers::ACCESS_COPY_SOURCE);
            if !there.is_empty() {
                moved.push(Arc::as_ptr(copy) as usize);
            }
            to_enh.extend(there);
            from_enh.extend(back);
        } else {
            let real = copy.state.load(Relaxed);
            if real != COPY_SOURCE {
                moved.push(Arc::as_ptr(copy) as usize);
                to_legacy.push(crate::host::transition(
                    &copy.texture,
                    crate::host::host_state_raw(real),
                    crate::host::host_state_raw(COPY_SOURCE),
                ));
                from_legacy.push(crate::host::transition(
                    &copy.texture,
                    crate::host::host_state_raw(COPY_SOURCE),
                    crate::host::host_state_raw(real),
                ));
            }
        }
    }
    let list = last.record_behind(|list| {
        // The textures are live (the runs and the work hold them).
        if !to_enh.is_empty() {
            crate::barriers::record_textures(list, &to_enh);
        }
        if !to_legacy.is_empty() {
            // SAFETY: open command list and live host textures.
            unsafe { crate::barstat::rb(list, &to_legacy) };
        }
        buffers::record(list, &kept);
        if !from_enh.is_empty() {
            crate::barriers::record_textures(list, &from_enh);
        }
        if !from_legacy.is_empty() {
            // SAFETY: open command list and live host textures.
            unsafe { crate::barstat::rb(list, &from_legacy) };
        }
        readbacks::record(list, &buffer_copies);
    });
    let Some(list) = list else {
        buffers::not_recorded(&kept);
        readbacks::not_recorded(&buffer_copies);
        return None;
    };
    readbacks::recorded(last, buffer_copies, frame);
    buffers::sent(&kept, frame);
    if !kept.is_empty() {
        last.defer_texture_backs(kept.into_iter().map(|(k, _)| Back(k, frame)).collect());
    }
    Some(list)
}

/// The copies into textures' readback buffers of a submission that has
/// run: counted (`buffers::ran`); nothing else is done with them.
pub(crate) fn ran(backs: Vec<Back>) {
    for Back(k, sent) in backs {
        buffers::ran(&k, sent);
    }
}

// ----- The check -----

#[cfg(feature = "diagnostics")]
pub mod check {
    use super::{WATER_READS, WATER_UNWRITTEN, add, buffers};

    /// The title reads the readback buffer at `address` (`buffers`): the
    /// water query step's read of its target.
    pub fn read_buffer(address: usize) {
        buffers::judge_read(address);
    }

    /// `tex_water_region_map_sample_q(query, ..)` begins: the views' count
    /// is at query+12, their addresses at +24 and +120, 32 bytes apart;
    /// each a region map's readback buffer (`buffers`).
    pub fn read_views(query: usize) {
        if query == 0 {
            return;
        }
        // SAFETY: the title's query object, which the sampler reads.
        unsafe {
            let count = (query as *const u8).add(12).cast::<u32>().read_unaligned().min(3) as usize;
            for k in 0..count {
                for at in [24 + 32 * k, 120 + 32 * k] {
                    buffers::judge_read((query as *const u8).add(at).cast::<usize>().read_unaligned());
                }
            }
        }
    }

    /// Which water set a sampler reads.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum WaterSet {
        /// The shallow-water composite (`tex_water_query_sample_set_a_q`).
        A = 0,
        /// The compressed height fields' ring (`tex_water_set_b_sample_cpu`).
        B = 1,
    }

    /// A water sampler of the title's CPU reads the targets at `cpus` (one
    /// slot's: set B's ring slot it reads, set A's current and previous
    /// slots), each a readback buffer (`buffers`); `written` is set B's slot
    /// flag (record+0x30 == 1; `None` for set A). Each call is counted;
    /// each target judged (`buffers::judge_read`), unless the title reads
    /// zeros by its own rule.
    pub fn read_water(set: WaterSet, cpus: &[usize], written: Option<bool>) {
        add(WATER_READS + set as usize, 1);
        if written == Some(false) {
            add(WATER_UNWRITTEN, 1);
            return;
        }
        for &cpu in cpus {
            buffers::judge_read(cpu);
        }
    }
}

// ----- §10 1 Hz Telemetry -----

/// Pure formatter for the §10 1 Hz `diag_log::raw_line("LS:COPYBACK", ...)` line.
pub(crate) fn format_1s_line(
    frames: f64,
    reads_delta: u64,
    copy_bytes_delta: u64,
    live_buffers: u64,
    live_buffer_bytes: u64,
    live_readbacks: u64,
    land_us_delta: u64,
    maps_delta: u64,
    fallbacks_ever: u64,
    enhanced: bool,
) -> String {
    let f = frames.max(1.0);
    format!(
        "[LS:COPYBACK] reads={:.1}/f mb_f={:.3} buffers={live_buffers} ({:.2}MB) readbacks={live_readbacks} ms={:.3}/f maps={:.1}/f fallbacks={fallbacks_ever} barriers={}",
        reads_delta as f64 / f,
        copy_bytes_delta as f64 / 1e6 / f,
        live_buffer_bytes as f64 / 1e6,
        land_us_delta as f64 / 1e3 / f,
        maps_delta as f64 / f,
        if enhanced { "enhanced" } else { "legacy" },
    )
}

/// Periodic 1 Hz counter line for `diag_log::raw_line("LS:COPYBACK", ...)`.
/// Returns `None` when `VICTORY_LS_COPYBACK=0` (strict zero-cost when OFF).
pub(crate) fn log_1s(frames: f64) -> Option<String> {
    if !victory_core::larp_bus::ls_copyback_on() {
        return None;
    }
    static LAST: Mutex<[u64; 5]> = Mutex::new([0; 5]);
    let buf = buffers::snapshot_1s();
    let rb = readbacks::snapshot_1s();
    let maps = EVER[MAP_BUFFER].load(Relaxed);
    let reads = buf.copies_ever + rb.read_locks_ever;
    let copy_bytes = buf.copy_bytes_ever + rb.copy_bytes_ever;
    let land_us = rb.land_us_ever;
    let cur = [reads, copy_bytes, land_us, maps, 0];
    let d: [u64; 5] = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::array::from_fn(|i| cur[i].saturating_sub(last[i]));
        *last = cur;
        d
    };
    let fallbacks = EVER[MAP_REFUSED].load(Relaxed)
        + EVER[MAP_OFFSET].load(Relaxed)
        + buf.fallbacks_ever
        + rb.fallbacks_ever;
    Some(format_1s_line(
        frames,
        d[0],
        d[1],
        buf.live_buffers,
        buf.live_bytes,
        rb.live_objects,
        d[2],
        d[3],
        fallbacks,
        crate::barriers::on(),
    ))
}

// ----- The report -----

/// The frame lines (diagnostics; `crate::copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<[u64; N]> = Mutex::new([0; N]);
    let ever: [u64; N] = std::array::from_fn(|i| EVER[i].load(Relaxed));
    let d: [u64; N] = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let d = std::array::from_fn(|i| ever[i] - last[i]);
        *last = ever;
        d
    };
    let per = |i: usize| d[i] as f64 / frames;
    tracing::debug!(
        "  texture Maps per frame: of a read lock of a texture the host writes or wrote {:.2}: answered with its \
         readback buffer {:.2}, with title memory as the buffer was refused {:.2}, as the lock's offset is not 0 \
         {:.2}; of a read lock of one the title fills and the host never wrote, left alone {:.2}; of a lock that may \
         write {:.2}; not through a lock of tex_lock's, mode not known {:.2}; since the start answered with the \
         buffer {}, refused {}, an offset {}; the Map waits for no copy (0 ms)",
        per(MAP_READ),
        per(MAP_BUFFER),
        per(MAP_REFUSED),
        per(MAP_OFFSET),
        per(MAP_READ_TITLE),
        per(MAP_WRITE),
        per(MAP_NO_LOCK),
        ever[MAP_BUFFER],
        ever[MAP_REFUSED],
        ever[MAP_OFFSET],
    );
    buffers::report(frames);
    readbacks::report(frames);
    tracing::debug!(
        "  copies back checked, the CPU water query's samplers per frame: set B (the height fields' ring) {:.1}, \
         of them of a slot whose written flag is not set {:.2} (zeros by the title's rule); set A (the composite) \
         {:.1}; since the start {} / {}",
        per(WATER_READS + 1),
        per(WATER_UNWRITTEN),
        per(WATER_READS),
        ever[WATER_READS + 1],
        ever[WATER_READS],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copyback_writes_matches_all_five_write_states() {
        // RenderTarget (0x4), UnorderedAccess (0x8), DepthWrite (0x10),
        // CopyDest (0x400), ResolveDest (0x1000).
        for s in [0x4u32, 0x8, 0x10, 0x400, 0x1000] {
            assert!(writes(s), "state {s:#x} must be a write state");
        }
        assert!(writes(0x4 | 0x80));
        // Read-only states: Common (0), DepthRead (0x20), NonPixelSRV (0x40),
        // PixelSRV (0x80), CopySource (0x800), GenericRead (0xAC3).
        for s in [0x0u32, 0x1, 0x2, 0x20, 0x40, 0x80, 0x100, 0x200, 0x800, 0x2000] {
            assert!(!writes(s), "state {s:#x} must not be a write state");
        }
    }

    #[test]
    fn copyback_log_1s_off_by_default_and_format_ok() {
        if std::env::var_os("VICTORY_LS_COPYBACK").is_none() {
            assert!(log_1s(60.0).is_none());
        }
        let line = format_1s_line(60.0, 120, 3_000_000, 14, 4_500_000, 6, 6000, 60, 0, true);
        assert!(line.starts_with("[LS:COPYBACK] reads=2.0/f mb_f=0.050 buffers=14 (4.50MB) readbacks=6 ms=0.100/f maps=1.0/f fallbacks=0 barriers=enhanced"));
        let legacy = format_1s_line(30.0, 0, 0, 0, 0, 0, 0, 0, 2, false);
        assert!(legacy.ends_with("fallbacks=2 barriers=legacy"));
    }
}
