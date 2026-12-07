//! Streamed resources' physical chunks: written once by the loader, final
//! from their placement to their release. The mechanism is
//! `crate::finals` (class [`Class::Streamed`]); this module holds what the
//! pager says.
//!
//! Ported from `Larp/larp-main/crates/larp-gpu/src/streamed.rs` (v1.2.0).
//!
//! **What the title says.** Every streamed resource is placed by its
//! store's place function on the streaming thread, and every place
//! function ends with `xmem_pager_writeback_ranges_if_unaliased_q(map)`
//! (0x1450F75C0, its 31 callers): the walk of the map's physical chunks
//! that writes their cache lines back on the console when the pager's two
//! windows are one. No place function writes a physical chunk, and no code
//! of the title's was found that writes one afterwards. A chunk goes back
//! to the pager through `xmem_stream_free_single_chunk_q(address, size,
//! is_physical)` (0x144F8EB60), or, below 0x801 bytes (a chunk of the tiny
//! slab, whose 4 KiB block goes back through that function only when it
//! empties) and for a map with a page count, through
//! `xmem_resource_map_release_q` (0x144F8EA40), which walks the map's
//! chunks.
//!
//! **Where the GPU reads a chunk.** A buffer placed in a chunk is read at
//! its piece's address (`crate::pieces`), not in the chunk. The map names a
//! chunk by its address in the pager's CPU window (window A); the title's
//! remaining conversions move an address `x` with `A <= x < A + size` to
//! `x - A + B` in the GPU window (window B), reading
//! `xmem_pager_cpu_window_A` (0x149E1DAC0), `xmem_pager_window_size`
//! (0x149E1DAC8) and `xmem_pager_gpu_window_B` (0x149E1DAD0); the arena is
//! published as both windows (`crate::pager`). The registry holds ranges at
//! the addresses the GPU is given ([`Windows::bound`]), for an arena
//! address that reaches the card with no piece; host copies are keyed by
//! the address bound.

#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use crate::finals::{Class, Ended};

/// The pager's windows, as the title's globals hold them at a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Windows {
    /// Window A's base (`xmem_pager_cpu_window_A`).
    pub cpu: usize,
    /// The bytes of each window (`xmem_pager_window_size`).
    pub size: usize,
    /// Window B's base (`xmem_pager_gpu_window_B`).
    pub gpu: usize,
}

impl Windows {
    /// The address the GPU is given for title address `at`: moved from
    /// window A to window B, as `gctx_set_root_srv` does; else itself.
    pub(crate) fn bound(&self, at: usize) -> usize {
        if at >= self.cpu && at - self.cpu < self.size {
            at - self.cpu + self.gpu
        } else {
            at
        }
    }
}

/// The windows last told ([`placed`], [`released`]): our own writes into
/// window A are found in the registry through them.
static WINDOWS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

fn windows() -> Option<Windows> {
    let w = Windows {
        cpu: WINDOWS[0].load(Relaxed),
        size: WINDOWS[1].load(Relaxed),
        gpu: WINDOWS[2].load(Relaxed),
    };
    (w.size != 0).then_some(w)
}

fn note_windows(w: Windows) {
    if WINDOWS[1].load(Relaxed) == w.size
        && WINDOWS[0].load(Relaxed) == w.cpu
        && WINDOWS[2].load(Relaxed) == w.gpu
    {
        return;
    }
    WINDOWS[0].store(w.cpu, Relaxed);
    WINDOWS[2].store(w.gpu, Relaxed);
    WINDOWS[1].store(w.size, Relaxed);
    tracing::debug!(
        cpu = format_args!("{:#x}", w.cpu),
        gpu = format_args!("{:#x}", w.gpu),
        size = format_args!("{:#x}", w.size),
        "streamed chunks: the pager's windows (a chunk's range is kept at its window-B address, which the GPU is given)"
    );
}

/// The window-B address of title address `at` if it lies in window A (a
/// write of ours there meets a chunk's final range at that address).
pub(crate) fn alias(at: usize) -> Option<usize> {
    let w = windows()?;
    let bound = w.bound(at);
    (bound != at).then_some(bound)
}

/// Placements and releases told (used for 1 Hz `[LS:STREAMING]` telemetry and diagnostics).
static TOLD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
static GIVEN_UP_BYTES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title placed a resource whose physical chunks are `chunks`
/// (address in window A as its map names it, bytes): each is final from
/// now on, with a new generation, in place of any final range it overlaps.
/// Called by the front end's replacement of
/// `xmem_pager_writeback_ranges_if_unaliased_q`, on the thread whose place
/// constructors ran.
pub fn placed(windows: Windows, chunks: &[(usize, usize)]) {
    note_windows(windows);
    TOLD[0].fetch_add(1, Relaxed);
    let chunks: Vec<(usize, usize)> = chunks
        .iter()
        .copied()
        .filter(|&(title, size)| title != 0 && size != 0)
        .collect();
    // In window A, where the title's memory is (S5 loaded textures' pages).
    let given = crate::mips::placed_pages(&chunks);
    crate::mips::placed_arena_textures(&chunks);
    for &(title, size) in &chunks {
        let start = windows.bound(title);
        let Some(end) = start.checked_add(size) else {
            continue;
        };
        crate::finals::make(Class::Streamed, start, end, title, "a placement");
    }
    give_up(&given);
}

/// The content of `pages` (title memory, committed; sorted, apart) goes back
/// to the system, the range left committed: `DiscardVirtualMemory`, which
/// on Windows takes the pages out of the process's working set at once;
/// where it refuses, `VirtualAlloc` with `MEM_RESET`.
/// (Wired for S5 `mips::placed_pages` when S5 lands.)
pub(crate) fn give_up(pages: &[(usize, usize)]) {
    use windows_sys::Win32::System::Memory::{
        DiscardVirtualMemory, MEM_RESET, PAGE_NOACCESS, VirtualAlloc,
    };
    if pages.is_empty() {
        return;
    }
    let (mut discarded, mut reset, mut refused) = (0u64, 0u64, 0u64);
    for &(a, b) in pages {
        if b <= a {
            continue;
        }
        let len = b - a;
        // SAFETY: committed pages of a placed chunk that hold only loaded textures' bytes.
        let done = unsafe { DiscardVirtualMemory(a as *mut _, len) } == 0;
        if done {
            discarded += len as u64;
            continue;
        }
        // SAFETY: as above; the protection is ignored for a reset.
        let done = !unsafe { VirtualAlloc(a as *const _, len, MEM_RESET, PAGE_NOACCESS) }.is_null();
        if done {
            reset += len as u64;
        } else {
            refused += len as u64;
        }
    }
    GIVEN_UP_BYTES[0].fetch_add(discarded, Relaxed);
    GIVEN_UP_BYTES[1].fetch_add(reset, Relaxed);
    GIVEN_UP_BYTES[2].fetch_add(refused, Relaxed);
    crate::mips::given_up(discarded, reset, refused);
}

/// Cumulative bytes discarded via [`give_up`] (discarded + reset).
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP_BYTES[0].load(Relaxed) + GIVEN_UP_BYTES[1].load(Relaxed)
}

/// The title finished writing the vertices of a vertex-buffer editor copy
/// whose vertex buffer is `len` bytes at `memory` (0 if the owner has no
/// copy): its bytes go up into the buffer's piece (`crate::pieces`). Called
/// by the front end's detours of the three fill functions, after each
/// returns.
pub fn filled(windows: Windows, memory: usize, len: usize) {
    if memory == 0 || len == 0 {
        return;
    }
    note_windows(windows);
    crate::pieces::filled(memory, len);
}

/// Which of the title's releases a [`released`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Release {
    /// `xmem_stream_free_single_chunk_q` of a physical chunk.
    Chunk,
    /// A physical chunk of a map `xmem_resource_map_release_q` releases
    /// other than through that function.
    InMap,
}

/// The title gives the physical chunk at `title` (window A), `size` bytes,
/// back to the pager: what is final there stops being so. Called before
/// the title's function runs, so before the range can be handed out again.
pub fn released(windows: Windows, title: usize, size: usize, how: Release) {
    // Textures the title placed there leave `crate::ls_texevents`.
    crate::ls_texevents::released(windows.bound(title), size.max(1));
    note_windows(windows);
    TOLD[1].fetch_add(1, Relaxed);
    let start = windows.bound(title);
    crate::finals::end(
        start,
        start.saturating_add(size.max(1)),
        match how {
            Release::Chunk => Ended::Released,
            Release::InMap => Ended::ReleasedInMap,
        },
    );
}

/// Non-destructive counts of placements and releases told (for 1 Hz `[LS:STREAMING]` log).
pub(crate) fn counts_total() -> (u64, u64) {
    (TOLD[0].load(Relaxed), TOLD[1].load(Relaxed))
}

/// The frame lines (diagnostics; `crate::finals::report`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    use crate::finals::Reader;
    use crate::finals::counts::*;
    let c = take(Class::Streamed);
    let told: [u64; 2] = std::array::from_fn(|i| TOLD[i].load(Relaxed));
    let per = |i: usize| c[i] as f64 / frames;
    let mb = |i: usize| c[i] as f64 / 1e6 / frames;
    let (now, now_bytes) = now(Class::Streamed);
    tracing::debug!(
        "  streamed chunks: now {} final ranges, {:.1} MB; total {} placements ({:.1} chunks/f, {:.2} MB/f), {} releases; ranges ended by: a placement over them {:.1}, a release {:.1}, a \
         release in a map (tiny chunks, maps going back whole) {:.1}, a copy-back of shader writes {:.2}, another write \
         of ours {:.2}; {:.2} remaps of the runtime's over final ranges (nothing ended); since the start {} ranges \
         ended by copy-backs (final ranges the GPU wrote)",
        now,
        now_bytes as f64 / 1e6,
        told[0],
        per(MADE),
        mb(MADE_BYTES),
        told[1],
        per(ENDED + Ended::Replaced as usize),
        per(ENDED + Ended::Released as usize),
        per(ENDED + Ended::ReleasedInMap as usize),
        per(ENDED + Ended::CopiedBack as usize),
        per(ENDED + Ended::Written as usize),
        per(REMAPS),
        ever(Class::Streamed, EVER_COPIED_BACK),
    );
    tracing::debug!(
        "  streamed chunks per frame, not asked and not copied because final: buffer refreshes {:.0} pieces {:.2} MB \
         ({:.0} refreshes with nothing else to do), root views by size {:.0} pieces {:.2} MB ({:.0} whole); \
         copied once: buffer refreshes {:.0} ({:.2} MB), root views by size {:.0} ({:.2} MB); root views bound with a \
         size: {:.0} inside one final range, {:.1} partly in final ranges, {:.0} in none",
        per(SKIPS),
        mb(SKIP_BYTES),
        per(SKIPPED_WHOLE),
        per(SKIPS + 1),
        mb(SKIP_BYTES + 1),
        per(SKIPPED_WHOLE + 1),
        per(UPLOADS),
        mb(UPLOAD_BYTES),
        per(UPLOADS + 1),
        mb(UPLOAD_BYTES + 1),
        per(VIEWS_INSIDE),
        per(VIEWS_PARTLY),
        per(VIEWS_OUTSIDE),
    );
    let readers = ["other readers", "buffer refreshes", "root views by size"];
    tracing::debug!(
        "  streamed chunks per frame, read from title memory inside final ranges: {}; once per generation {:.2} MB; \
         by the check {:.2} MB",
        readers
            .iter()
            .enumerate()
            .map(|(i, w)| format!("{w} {:.2} MB", mb(READ_INSIDE + i)))
            .collect::<Vec<_>>()
            .join(", "),
        mb(READ_INSIDE + Reader::Once as usize),
        mb(READ_INSIDE + Reader::Check as usize),
    );
    if crate::finals::check::on(Class::Streamed) {
        tracing::debug!(
            "  streamed chunks checked (VICTORY_LS_STREAMED_FINAL_CHECK) per frame: {:.0} ranges checksummed again \
             ({:.1} MB read for checksums in all); since the start {} ranges whose title bytes changed while final \
             (expected 0), {} whose bytes could not be read at their first copy (not checked)",
            per(CHECKS),
            mb(CHECK_BYTES),
            ever(Class::Streamed, EVER_CHANGED),
            ever(Class::Streamed, EVER_UNREADABLE),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streamed_windows_bound_and_placed_released_lifecycle() {
        let w = Windows {
            cpu: 0x7B00_0000_0000,
            size: 0x1000_0000,
            gpu: 0x7B20_0000_0000,
        };
        assert_eq!(w.bound(0x7B00_0001_0000), 0x7B20_0001_0000);
        assert_eq!(w.bound(0x7B10_0000_0000), 0x7B10_0000_0000);
        assert_eq!(w.bound(0x1000), 0x1000);

        // Unified arena (cpu == gpu): bound is identity.
        let same = Windows {
            cpu: 0x7B40_0000_0000,
            size: 0x1000_0000,
            gpu: 0x7B40_0000_0000,
        };
        assert_eq!(same.bound(0x7B40_0001_0000), 0x7B40_0001_0000);

        // Placing marks Class::Streamed at window-B address; releasing ends it.
        let chunk_cpu = w.cpu + 0x20000;
        let chunk_gpu = w.bound(chunk_cpu);
        placed(w, &[(chunk_cpu, 0x10000)]);
        assert_eq!(alias(chunk_cpu), Some(chunk_gpu));
        assert!(crate::finals::in_class(Class::Streamed, chunk_gpu));
        released(w, chunk_cpu, 0x10000, Release::Chunk);
        assert!(!crate::finals::in_class(Class::Streamed, chunk_gpu));
    }
}
