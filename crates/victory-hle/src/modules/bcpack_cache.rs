//! Bounded on-disk SSD cache for decoded DirectStorage BCPack & ZLIB chunks.
//!
//! When the title's `.rpf` archives sit on an HDD (or even on an SSD), every
//! compressed DirectStorage request normally performs: file read -> zlib
//! inflate and/or BCPack decode. Caching the decoded bytes inside a size-capped
//! ring pack on an SSD lets repeated loads skip HDD seeks, zlib, and BCPack CPU
//! decoding completely while keeping miss latency unchanged via a bounded
//! low-priority background writer. HDD cache targets are skipped automatically.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, UNIX_EPOCH};

const DAT_NAME: &str = "bcpack-v2.dat";
const IDX_NAME: &str = "bcpack-v2.idx";
const IDX_TMP_NAME: &str = "bcpack-v2.idx.tmp";
const LEGACY_DAT_NAME: &str = "bcpack-v1.dat";
const LEGACY_IDX_NAME: &str = "bcpack-v1.idx";

const RECORD_MAGIC: u32 = 0x4B43_5042; // "BPCK"
const INDEX_MAGIC: u32 = 0x5844_4942; // "BIDX"
const FORMAT_VERSION: u32 = 2;

const RECORD_HEADER_SIZE: usize = 56;
const INDEX_HEADER_SIZE: usize = 24;
const INDEX_ENTRY_SIZE: usize = 64;
const RECORD_ALIGN: u64 = 64;

/// Default maximum on-disk size: 8 GiB (`VICTORY_BCPACK_CACHE_MB=8192`).
const DEFAULT_CAP_MB: u64 = 8192;
const MIN_CAP_BYTES: u64 = 64 << 20;
const MAX_CAP_BYTES: u64 = 64 << 30;
/// Always leave at least 4 GiB free on the cache drive so we never fill C:.
const MIN_DRIVE_FREE_BYTES: u64 = 4 << 30;
/// Skip caching individual chunks larger than 32 MiB.
const MAX_ENTRY_BYTES: usize = 32 << 20;
/// Bound in-flight background write copies so 16 GiB RAM systems never spike.
const MAX_PENDING_WRITE_BYTES: usize = 48 << 20;
const WRITE_QUEUE_DEPTH: usize = 256;
const WRITER_BUF_KEEP_MAX: usize = 4 << 20;
const IDX_SAVE_EVERY_WRITES: u64 = 256;
const IDX_IDLE_SAVE_SECS: u64 = 5;

/// Exact identifier of a file-backed DirectStorage compressed request.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct CacheKey {
    pub file_id: u64,
    pub offset: u64,
    pub source_size: u32,
    pub dest_size: u32,
    pub transform: u32,
    pub intermediate_size: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pos: u64,
    generation: u64,
    total_len: u64,
    payload_len: u32,
}

#[derive(Default)]
struct Index {
    by_key: HashMap<CacheKey, Entry>,
    /// Start offset -> (exclusive end offset, key) for O(log N + k) range eviction.
    by_pos: BTreeMap<u64, (u64, CacheKey)>,
    write_pos: u64,
    next_gen: u64,
}

impl Index {
    /// Removes every entry whose byte range `[pos, end)` overlaps `[start, end)`.
    fn evict_range(&mut self, start: u64, end: u64) -> usize {
        let mut victim_starts = Vec::new();
        if let Some((&prev_pos, &(prev_end, _))) = self.by_pos.range(..start).next_back()
            && prev_end > start
        {
            victim_starts.push(prev_pos);
        }
        for (&pos, _) in self.by_pos.range(start..end) {
            victim_starts.push(pos);
        }
        let mut evicted = 0;
        for pos in victim_starts {
            if let Some((_, key)) = self.by_pos.remove(&pos) {
                self.by_key.remove(&key);
                evicted += 1;
            }
        }
        evicted
    }

    fn insert(&mut self, key: CacheKey, entry: Entry) {
        if let Some(old) = self.by_key.insert(key, entry) {
            self.by_pos.remove(&old.pos);
        }
        self.by_pos
            .insert(entry.pos, (entry.pos + entry.total_len, key));
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(INDEX_HEADER_SIZE + self.by_key.len() * INDEX_ENTRY_SIZE);
        buf.extend_from_slice(&INDEX_MAGIC.to_le_bytes());
        buf.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
        buf.extend_from_slice(&self.write_pos.to_le_bytes());
        buf.extend_from_slice(&self.next_gen.to_le_bytes());
        for (&key, &entry) in &self.by_key {
            buf.extend_from_slice(&key.file_id.to_le_bytes());
            buf.extend_from_slice(&key.offset.to_le_bytes());
            buf.extend_from_slice(&key.source_size.to_le_bytes());
            buf.extend_from_slice(&key.dest_size.to_le_bytes());
            buf.extend_from_slice(&key.transform.to_le_bytes());
            buf.extend_from_slice(&key.intermediate_size.to_le_bytes());
            buf.extend_from_slice(&entry.pos.to_le_bytes());
            buf.extend_from_slice(&entry.generation.to_le_bytes());
            buf.extend_from_slice(&entry.total_len.to_le_bytes());
            buf.extend_from_slice(&entry.payload_len.to_le_bytes());
            buf.extend_from_slice(&0u32.to_le_bytes());
        }
        buf
    }

    fn from_bytes(bytes: &[u8], dat_len: u64, cap_bytes: u64) -> Option<Self> {
        if bytes.len() < INDEX_HEADER_SIZE {
            return None;
        }
        let magic = u32::from_le_bytes(bytes[0..4].try_into().ok()?);
        let version = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
        if magic != INDEX_MAGIC || version != FORMAT_VERSION {
            return None;
        }
        let write_pos = u64::from_le_bytes(bytes[8..16].try_into().ok()?);
        let next_gen = u64::from_le_bytes(bytes[16..24].try_into().ok()?);
        let body = &bytes[INDEX_HEADER_SIZE..];
        if !body.len().is_multiple_of(INDEX_ENTRY_SIZE) {
            return None;
        }
        let limit = dat_len.min(cap_bytes);
        let count = body.len() / INDEX_ENTRY_SIZE;
        let mut idx = Self {
            by_key: HashMap::with_capacity(count),
            by_pos: BTreeMap::new(),
            write_pos: if write_pos <= limit { write_pos } else { 0 },
            next_gen,
        };
        for chunk in body.chunks_exact(INDEX_ENTRY_SIZE) {
            let key = CacheKey {
                file_id: u64::from_le_bytes(chunk[0..8].try_into().ok()?),
                offset: u64::from_le_bytes(chunk[8..16].try_into().ok()?),
                source_size: u32::from_le_bytes(chunk[16..20].try_into().ok()?),
                dest_size: u32::from_le_bytes(chunk[20..24].try_into().ok()?),
                transform: u32::from_le_bytes(chunk[24..28].try_into().ok()?),
                intermediate_size: u32::from_le_bytes(chunk[28..32].try_into().ok()?),
            };
            let pos = u64::from_le_bytes(chunk[32..40].try_into().ok()?);
            let generation = u64::from_le_bytes(chunk[40..48].try_into().ok()?);
            let total_len = u64::from_le_bytes(chunk[48..56].try_into().ok()?);
            let payload_len = u32::from_le_bytes(chunk[56..60].try_into().ok()?);
            let expected_len = align_record_len(payload_len as usize);
            if payload_len > key.dest_size
                || total_len != expected_len
                || pos.checked_add(total_len).is_none_or(|e| e > limit)
            {
                continue;
            }
            if generation > idx.next_gen {
                idx.next_gen = generation;
            }
            idx.insert(
                key,
                Entry {
                    pos,
                    generation,
                    total_len,
                    payload_len,
                },
            );
        }
        Some(idx)
    }
}

struct WriteJob {
    key: CacheKey,
    data: Vec<u8>,
}

struct Shared {
    index: RwLock<Index>,
    reader: File,
    cap_bytes: u64,
    pending_bytes: AtomicUsize,
    hits: AtomicU64,
    hit_bytes: AtomicU64,
    written: AtomicU64,
    evictions: AtomicU64,
    dropped_writes: AtomicU64,
}

/// Process-wide (or test-scoped) SSD BCPack/ZLIB stream cache handle.
pub(crate) struct BcpackCache {
    shared: Arc<Shared>,
    tx: SyncSender<WriteJob>,
}

impl BcpackCache {
    /// Returns the process-wide cache if enabled by `VICTORY_BCPACK_CACHE` and
    /// a cache directory on an SSD is configured (`VICTORY_BCPACK_CACHE_DIR` or
    /// `VICTORY_CACHE_DIR`).
    pub(crate) fn global() -> Option<&'static BcpackCache> {
        static CACHE: OnceLock<Option<BcpackCache>> = OnceLock::new();
        CACHE.get_or_init(Self::from_env).as_ref()
    }

    fn from_env() -> Option<Self> {
        let mode = std::env::var("VICTORY_BCPACK_CACHE").ok();
        let force_hdd = mode
            .as_deref()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("force"));
        if let Some(ref v) = mode
            && matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off" | "no"
            )
        {
            return None;
        }
        let cap_mb = std::env::var("VICTORY_BCPACK_CACHE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_CAP_MB);
        if cap_mb == 0 {
            return None;
        }
        let dir = if let Some(explicit) = std::env::var_os("VICTORY_BCPACK_CACHE_DIR")
            && !explicit.is_empty()
        {
            PathBuf::from(explicit)
        } else if let Some(base) = std::env::var_os("VICTORY_CACHE_DIR")
            && !base.is_empty()
        {
            PathBuf::from(base).join("bcpack-cache")
        } else {
            // Unset in unit tests or headless runs without a configured cache dir.
            return None;
        };
        if !force_hdd && drive_is_hdd(&dir) == Some(true) {
            tracing::info!(
                dir = %dir.display(),
                "dstorage: SSD stream cache skipped because target drive is an HDD (set VICTORY_BCPACK_CACHE=force to override)"
            );
            return None;
        }
        let requested_cap = cap_mb
            .saturating_mul(1 << 20)
            .clamp(MIN_CAP_BYTES, MAX_CAP_BYTES);
        match Self::open(&dir, requested_cap, true) {
            Ok(cache) => Some(cache),
            Err(error) => {
                tracing::warn!(dir = %dir.display(), %error, "dstorage: SSD stream cache unavailable; continuing without it");
                None
            }
        }
    }

    /// Opens or creates a bounded SSD stream cache in `dir`. When
    /// `enforce_free_headroom` is true, caps the ring size so at least
    /// `MIN_DRIVE_FREE_BYTES` remain free.
    pub(crate) fn open(
        dir: &Path,
        requested_cap: u64,
        enforce_free_headroom: bool,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // Clean up superseded v1 (BCPack-only) files so they do not waste SSD space.
        let _ = std::fs::remove_file(dir.join(LEGACY_DAT_NAME));
        let _ = std::fs::remove_file(dir.join(LEGACY_IDX_NAME));

        let dat_path = dir.join(DAT_NAME);
        let idx_path = dir.join(IDX_NAME);

        let writer = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&dat_path)?;
        let reader = OpenOptions::new().read(true).open(&dat_path)?;
        let dat_len = writer.metadata().map(|m| m.len()).unwrap_or(0);

        let cap_bytes = if enforce_free_headroom {
            match drive_free_bytes(dir) {
                Some(free) => {
                    let allowed = dat_len.saturating_add(free.saturating_sub(MIN_DRIVE_FREE_BYTES));
                    let eff = requested_cap.min(allowed);
                    if eff < MIN_CAP_BYTES {
                        return Err(io::Error::other(format!(
                            "insufficient free space on cache drive ({} MiB free; need at least {} MiB headroom)",
                            free >> 20,
                            (MIN_DRIVE_FREE_BYTES + MIN_CAP_BYTES) >> 20
                        )));
                    }
                    eff
                }
                None => requested_cap,
            }
        } else {
            requested_cap.max(4096)
        };

        let mut index = std::fs::read(&idx_path)
            .ok()
            .and_then(|bytes| Index::from_bytes(&bytes, dat_len, cap_bytes))
            .unwrap_or_default();
        // When the cache cap has grown beyond the current `.dat` file length,
        // jump `write_pos` to the aligned end so newly added capacity fills
        // first with zero evictions of existing cached entries.
        let aligned_end = (dat_len + (RECORD_ALIGN - 1)) & !(RECORD_ALIGN - 1);
        if aligned_end < cap_bytes && index.write_pos < aligned_end {
            index.write_pos = aligned_end;
        }
        let loaded_entries = index.by_key.len();

        let shared = Arc::new(Shared {
            index: RwLock::new(index),
            reader,
            cap_bytes,
            pending_bytes: AtomicUsize::new(0),
            hits: AtomicU64::new(0),
            hit_bytes: AtomicU64::new(0),
            written: AtomicU64::new(0),
            evictions: AtomicU64::new(0),
            dropped_writes: AtomicU64::new(0),
        });

        let (tx, rx) = mpsc::sync_channel::<WriteJob>(WRITE_QUEUE_DEPTH);
        let bg_shared = Arc::clone(&shared);
        let bg_dir = dir.to_path_buf();
        std::thread::Builder::new()
            .name("victory-bcpack-cache".into())
            .spawn(move || writer_loop(bg_shared, writer, bg_dir, rx))?;

        tracing::info!(
            dir = %dir.display(),
            cap_mib = cap_bytes >> 20,
            loaded_entries,
            existing_mib = dat_len >> 20,
            "dstorage: SSD stream cache (ZLIB+BCPack v2) ready"
        );

        Ok(Self { shared, tx })
    }

    /// Single O(1) lookup returning the entry metadata if cached.
    #[inline]
    pub(crate) fn lookup(&self, key: &CacheKey) -> Option<Entry> {
        self.shared
            .index
            .read()
            .ok()
            .and_then(|idx| idx.by_key.get(key).copied())
    }

    /// Reads the cached decoded bytes for `entry` directly into `out`.
    /// Returns `Some(payload_len)` only when the inline header matches `key`
    /// AND the entry stayed live in the index across the entire read.
    pub(crate) fn try_read_entry(
        &self,
        key: &CacheKey,
        entry: Entry,
        out: &mut [u8],
    ) -> Option<usize> {
        let payload_len = entry.payload_len as usize;
        if payload_len > out.len() {
            return None;
        }

        let mut hdr = [0u8; RECORD_HEADER_SIZE];
        read_exact_at(&self.shared.reader, &mut hdr, entry.pos).ok()?;
        if !verify_record_header(&hdr, key, entry.generation, entry.payload_len) {
            return None;
        }
        if payload_len > 0 {
            read_exact_at(
                &self.shared.reader,
                &mut out[..payload_len],
                entry.pos + RECORD_HEADER_SIZE as u64,
            )
            .ok()?;
        }

        // Confirm the writer did not evict and begin overwriting this slot
        // while `read_exact_at` was in flight.
        let still_live = self.shared.index.read().ok().is_some_and(|idx| {
            idx.by_key
                .get(key)
                .is_some_and(|e| e.pos == entry.pos && e.generation == entry.generation)
        });
        if !still_live {
            return None;
        }

        let hits = self.shared.hits.fetch_add(1, Ordering::Relaxed) + 1;
        let hit_bytes = self
            .shared
            .hit_bytes
            .fetch_add(payload_len as u64, Ordering::Relaxed)
            + payload_len as u64;
        if hits == 1 || hits.is_multiple_of(500) {
            tracing::info!(
                hits,
                hit_mib = hit_bytes >> 20,
                written = self.shared.written.load(Ordering::Relaxed),
                evictions = self.shared.evictions.load(Ordering::Relaxed),
                dropped = self.shared.dropped_writes.load(Ordering::Relaxed),
                "dstorage: SSD stream cache stats"
            );
        }
        Some(payload_len)
    }

    /// Non-blocking enqueue of decoded bytes for background SSD caching.
    /// Drops silently if the bounded queue or pending-byte budget is full so
    /// gameplay and DirectStorage workers never stall.
    pub(crate) fn enqueue_write(&self, key: CacheKey, data: &[u8]) {
        if data.len() > MAX_ENTRY_BYTES || data.len() > key.dest_size as usize {
            return;
        }
        if align_record_len(data.len()) > self.shared.cap_bytes {
            return;
        }
        if self.lookup(&key).is_some() {
            return;
        }
        let len = data.len();
        let prev = self.shared.pending_bytes.fetch_add(len, Ordering::AcqRel);
        if prev.saturating_add(len) > MAX_PENDING_WRITE_BYTES {
            self.shared.pending_bytes.fetch_sub(len, Ordering::AcqRel);
            self.shared.dropped_writes.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let job = WriteJob {
            key,
            data: data.to_vec(),
        };
        if let Err(TrySendError::Full(job) | TrySendError::Disconnected(job)) =
            self.tx.try_send(job)
        {
            self.shared
                .pending_bytes
                .fetch_sub(job.data.len(), Ordering::AcqRel);
            self.shared.dropped_writes.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[cfg(test)]
    fn stats(&self) -> (u64, u64, u64) {
        (
            self.shared.hits.load(Ordering::Relaxed),
            self.shared.written.load(Ordering::Relaxed),
            self.shared.evictions.load(Ordering::Relaxed),
        )
    }
}

/// Stable file identity from lowercase basename, byte length, and mtime so
/// patched/modified `.rpf` files automatically invalidate old cache entries.
pub(crate) fn file_cache_id(file: &File, path: &str) -> u64 {
    if path.is_empty() {
        return 0;
    }
    let basename = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    let (len, mtime_secs) = file
        .metadata()
        .map(|m| {
            let secs = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            (m.len(), secs)
        })
        .unwrap_or((0, 0));
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    mix(&mut h, basename.as_bytes());
    mix(&mut h, &len.to_le_bytes());
    mix(&mut h, &mtime_secs.to_le_bytes());
    if h == 0 { 1 } else { h }
}

fn align_record_len(payload_len: usize) -> u64 {
    let raw = (RECORD_HEADER_SIZE + payload_len) as u64;
    (raw + (RECORD_ALIGN - 1)) & !(RECORD_ALIGN - 1)
}

fn encode_record_header(
    key: &CacheKey,
    generation: u64,
    payload_len: u32,
) -> [u8; RECORD_HEADER_SIZE] {
    let mut hdr = [0u8; RECORD_HEADER_SIZE];
    hdr[0..4].copy_from_slice(&RECORD_MAGIC.to_le_bytes());
    hdr[4..8].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    hdr[8..16].copy_from_slice(&generation.to_le_bytes());
    hdr[16..24].copy_from_slice(&key.file_id.to_le_bytes());
    hdr[24..32].copy_from_slice(&key.offset.to_le_bytes());
    hdr[32..36].copy_from_slice(&key.source_size.to_le_bytes());
    hdr[36..40].copy_from_slice(&key.dest_size.to_le_bytes());
    hdr[40..44].copy_from_slice(&key.transform.to_le_bytes());
    hdr[44..48].copy_from_slice(&key.intermediate_size.to_le_bytes());
    hdr[48..52].copy_from_slice(&payload_len.to_le_bytes());
    hdr
}

fn verify_record_header(
    hdr: &[u8; RECORD_HEADER_SIZE],
    key: &CacheKey,
    generation: u64,
    payload_len: u32,
) -> bool {
    let magic = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let version = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
    let got_gen = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
    let file_id = u64::from_le_bytes(hdr[16..24].try_into().unwrap());
    let offset = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
    let source_size = u32::from_le_bytes(hdr[32..36].try_into().unwrap());
    let dest_size = u32::from_le_bytes(hdr[36..40].try_into().unwrap());
    let transform = u32::from_le_bytes(hdr[40..44].try_into().unwrap());
    let intermediate_size = u32::from_le_bytes(hdr[44..48].try_into().unwrap());
    let got_len = u32::from_le_bytes(hdr[48..52].try_into().unwrap());
    magic == RECORD_MAGIC
        && version == FORMAT_VERSION
        && got_gen == generation
        && got_len == payload_len
        && file_id == key.file_id
        && offset == key.offset
        && source_size == key.source_size
        && dest_size == key.dest_size
        && transform == key.transform
        && intermediate_size == key.intermediate_size
}

fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_read(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated cache record",
            ));
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = file.seek_write(buf, offset)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "failed to write cache record",
            ));
        }
        buf = &buf[n..];
        offset += n as u64;
    }
    Ok(())
}

fn writer_loop(shared: Arc<Shared>, writer: File, dir: PathBuf, rx: mpsc::Receiver<WriteJob>) {
    lower_current_thread_priority();
    let mut dirty_writes: u64 = 0;
    let mut scratch: Vec<u8> = Vec::new();
    loop {
        let recv = if dirty_writes > 0 {
            rx.recv_timeout(Duration::from_secs(IDX_IDLE_SAVE_SECS))
        } else {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        };
        match recv {
            Ok(job) => {
                let len = job.data.len();
                let wrote = write_one(&shared, &writer, &mut scratch, job.key, &job.data);
                shared.pending_bytes.fetch_sub(len, Ordering::AcqRel);
                if scratch.capacity() > WRITER_BUF_KEEP_MAX {
                    scratch.clear();
                    scratch.shrink_to(WRITER_BUF_KEEP_MAX);
                }
                if wrote {
                    dirty_writes += 1;
                    if dirty_writes >= IDX_SAVE_EVERY_WRITES {
                        save_index(&shared, &dir);
                        dirty_writes = 0;
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if dirty_writes > 0 {
                    save_index(&shared, &dir);
                    dirty_writes = 0;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if dirty_writes > 0 {
                    save_index(&shared, &dir);
                }
                break;
            }
        }
    }
}

fn write_one(
    shared: &Shared,
    writer: &File,
    scratch: &mut Vec<u8>,
    key: CacheKey,
    data: &[u8],
) -> bool {
    let total_len = align_record_len(data.len());
    if total_len > shared.cap_bytes {
        return false;
    }
    // Reserve the ring region and evict overlapping index entries BEFORE
    // overwriting bytes on disk so concurrent readers never observe torn data.
    let (pos, generation) = {
        let Ok(mut idx) = shared.index.write() else {
            return false;
        };
        if idx.by_key.contains_key(&key) {
            return false;
        }
        let pos = if idx.write_pos + total_len <= shared.cap_bytes {
            idx.write_pos
        } else {
            0
        };
        let evicted = idx.evict_range(pos, pos + total_len);
        if evicted > 0 {
            shared
                .evictions
                .fetch_add(evicted as u64, Ordering::Relaxed);
            victory_core::larp_bus::spike_attr::add_bcpack_evictions(evicted as u64);
        }
        idx.next_gen = idx.next_gen.wrapping_add(1).max(1);
        let generation = idx.next_gen;
        idx.write_pos = pos + total_len;
        (pos, generation)
    };

    let payload_len = data.len() as u32;
    let hdr = encode_record_header(&key, generation, payload_len);
    let total_usize = total_len as usize;
    scratch.clear();
    scratch.reserve(total_usize);
    scratch.extend_from_slice(&hdr);
    scratch.extend_from_slice(data);
    scratch.resize(total_usize, 0);

    // Single contiguous write syscall for header + payload + alignment pad.
    if write_all_at(writer, scratch, pos).is_err() {
        return false;
    }

    if let Ok(mut idx) = shared.index.write() {
        idx.insert(
            key,
            Entry {
                pos,
                generation,
                total_len,
                payload_len,
            },
        );
        shared.written.fetch_add(1, Ordering::Relaxed);
        true
    } else {
        false
    }
}

fn save_index(shared: &Shared, dir: &Path) {
    let bytes = {
        let Ok(idx) = shared.index.read() else {
            return;
        };
        idx.to_bytes()
    };
    let tmp = dir.join(IDX_TMP_NAME);
    let dst = dir.join(IDX_NAME);
    if std::fs::write(&tmp, &bytes).is_err() {
        return;
    }
    if replace_file_atomic(&tmp, &dst).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn replace_file_atomic(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let wide = |p: &Path| -> Vec<u16> {
        p.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    };
    let s = wide(src);
    let d = wide(dst);
    // SAFETY: NUL-terminated UTF-16 paths.
    let ok = unsafe {
        MoveFileExW(
            s.as_ptr(),
            d.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Queries `StorageDeviceSeekPenaltyProperty` (no admin rights needed) to
/// distinguish a spinning HDD (`Some(true)`) from an SSD (`Some(false)`).
pub(crate) fn drive_is_hdd(dir: &Path) -> Option<bool> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let abs = std::path::absolute(dir).ok()?;
    let s = abs.to_string_lossy();
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let bytes = trimmed.as_bytes();
    if bytes.len() < 2 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let letter = (bytes[0] as char).to_ascii_uppercase();
    let volume = format!(r"\\.\{letter}:");
    let wide: Vec<u16> = std::ffi::OsStr::new(&volume)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: NUL-terminated UTF-16 volume path; zero desired access requires no elevation.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut query = [0u8; 12];
    query[0..4].copy_from_slice(&7u32.to_le_bytes()); // StorageDeviceSeekPenaltyProperty
    let mut out = [0u8; 12];
    let mut returned = 0u32;
    // SAFETY: valid open volume handle and properly sized 12-byte query/output buffers.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            0x002D_1400, // IOCTL_STORAGE_QUERY_PROPERTY
            query.as_ptr().cast(),
            query.len() as u32,
            out.as_mut_ptr().cast(),
            out.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: handle opened above.
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    parse_seek_penalty_descriptor(&out, returned)
}

/// Parses `DEVICE_SEEK_PENALTY_DESCRIPTOR` (`Version: u32`, `Size: u32`,
/// `IncursSeekPenalty: BOOLEAN` at byte offset 8, followed by 3 bytes of
/// uninitialized struct tail padding at `out[9..12]`).
fn parse_seek_penalty_descriptor(out: &[u8], returned: u32) -> Option<bool> {
    if (returned as usize) < 9 || out.len() < 9 {
        return None;
    }
    let size = u32::from_le_bytes([out[4], out[5], out[6], out[7]]);
    if size < 9 {
        return None;
    }
    Some(out[8] != 0)
}

/// Resolves the real host path of an open `File` handle via `GetFinalPathNameByHandleW`
/// (works for virtual game drives like `G:\levels.rpf` backed by `D:\...`) and
/// checks whether its backing drive is a spinning HDD (`Some(true)`) or SSD (`Some(false)`).
pub(crate) fn file_is_hdd(file: &File) -> Option<bool> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

    let mut buf = vec![0u16; 512];
    // SAFETY: valid open file handle and properly sized output buffer.
    let len = unsafe {
        GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
    } as usize;
    if len == 0 {
        return None;
    }
    if len >= buf.len() {
        buf.resize(len + 1, 0);
        // SAFETY: resized buffer fits the full path + NUL.
        let len2 = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, 0)
        } as usize;
        if len2 == 0 || len2 >= buf.len() {
            return None;
        }
        buf.truncate(len2);
    } else {
        buf.truncate(len);
    }
    let path = PathBuf::from(OsString::from_wide(&buf));
    drive_is_hdd(&path)
}

fn drive_free_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail = 0u64;
    // SAFETY: NUL-terminated UTF-16 directory path and valid out pointer.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_avail)
}

fn lower_current_thread_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: lowering our own background writer thread priority.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(offset: u64, dest_size: u32) -> CacheKey {
        CacheKey {
            file_id: 0x1234_5678_9abc_def0,
            offset,
            source_size: dest_size / 2,
            dest_size,
            transform: 15,
            intermediate_size: dest_size / 2,
        }
    }

    #[test]
    fn round_trip_persists_across_reopen_including_short_zlib_payload() {
        let dir = tempfile::tempdir().unwrap();
        let payload_a: Vec<u8> = (0..4096).map(|i| (i * 13 + 7) as u8).collect();
        // Simulate a ZLIB-only stream whose inflated output is shorter than dest_size.
        let payload_short: Vec<u8> = (0..3000).map(|i| (i * 29 + 3) as u8).collect();
        let ka = key(0x1000, payload_a.len() as u32);
        let kb = key(0x9000, 8192);

        {
            let cache = BcpackCache::open(dir.path(), 1 << 20, false).unwrap();
            assert!(cache.lookup(&ka).is_none());
            cache.enqueue_write(ka, &payload_a);
            cache.enqueue_write(kb, &payload_short);
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while (cache.lookup(&ka).is_none() || cache.lookup(&kb).is_none())
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            let ea = cache.lookup(&ka).unwrap();
            let eb = cache.lookup(&kb).unwrap();

            let mut out_a = vec![0u8; payload_a.len()];
            let mut out_b = vec![0xEEu8; 8192];
            assert_eq!(cache.try_read_entry(&ka, ea, &mut out_a), Some(4096));
            assert_eq!(cache.try_read_entry(&kb, eb, &mut out_b), Some(3000));
            assert_eq!(out_a, payload_a);
            assert_eq!(&out_b[..3000], &payload_short[..]);
            let (hits, written, evictions) = cache.stats();
            assert_eq!(hits, 2);
            assert_eq!(written, 2);
            assert_eq!(evictions, 0);
        }

        let idx_path = dir.path().join(IDX_NAME);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !idx_path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(idx_path.exists(), "index should be saved on close");

        let cache2 = BcpackCache::open(dir.path(), 1 << 20, false).unwrap();
        let ea = cache2.lookup(&ka).unwrap();
        let eb = cache2.lookup(&kb).unwrap();
        let mut got_a = vec![0u8; payload_a.len()];
        let mut got_b = vec![0u8; 8192];
        assert_eq!(cache2.try_read_entry(&ka, ea, &mut got_a), Some(4096));
        assert_eq!(cache2.try_read_entry(&kb, eb, &mut got_b), Some(3000));
        assert_eq!(got_a, payload_a);
        assert_eq!(&got_b[..3000], &payload_short[..]);
    }

    #[test]
    fn ring_cap_evicts_oldest_and_never_exceeds_limit() {
        let dir = tempfile::tempdir().unwrap();
        // Each 4096-byte payload + 56B header aligns to 4160 bytes; a 16 KiB cap holds 3 records.
        let cap = 16 * 1024;
        let cache = BcpackCache::open(dir.path(), cap, false).unwrap();
        let payloads: Vec<Vec<u8>> = (0..6u8).map(|i| vec![i.wrapping_add(11); 4096]).collect();
        for (i, payload) in payloads.iter().enumerate() {
            let k = key(i as u64 * 0x1000, 4096);
            cache.enqueue_write(k, payload);
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while cache.lookup(&k).is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(cache.lookup(&k).is_some());
        }

        let dat_size = std::fs::metadata(dir.path().join(DAT_NAME)).unwrap().len();
        assert!(
            dat_size <= cap,
            "cache file grew past cap: {dat_size} > {cap}"
        );
        let (_, written, evictions) = cache.stats();
        assert_eq!(written, 6);
        assert!(evictions >= 3, "expected ring evictions, got {evictions}");

        assert!(cache.lookup(&key(0, 4096)).is_none());
        for i in 3..6usize {
            let k = key(i as u64 * 0x1000, 4096);
            let e = cache.lookup(&k).unwrap();
            let mut got = vec![0u8; 4096];
            assert_eq!(cache.try_read_entry(&k, e, &mut got), Some(4096));
            assert_eq!(got, payloads[i]);
        }
    }

    #[test]
    fn corrupt_header_fails_safely_as_miss() {
        let dir = tempfile::tempdir().unwrap();
        let cache = BcpackCache::open(dir.path(), 64 * 1024, false).unwrap();
        let k = key(0x4000, 1024);
        let data = vec![0xABu8; 1024];
        cache.enqueue_write(k, &data);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while cache.lookup(&k).is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let e = cache.lookup(&k).unwrap();

        let dat = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.path().join(DAT_NAME))
            .unwrap();
        dat.seek_write(&[0x00], 0).unwrap();

        let mut out = vec![0u8; 1024];
        assert!(
            cache.try_read_entry(&k, e, &mut out).is_none(),
            "corrupt record must report miss"
        );
    }

    #[test]
    fn seek_penalty_descriptor_reads_boolean_byte_ignoring_tail_padding() {
        // NVMe SSD (`IncursSeekPenalty = 0`) with non-zero driver tail padding in `out[9..12]`.
        let ssd_dirty_pad = [12, 0, 0, 0, 12, 0, 0, 0, 0, 0xCC, 0xFE, 0xFF];
        assert_eq!(parse_seek_penalty_descriptor(&ssd_dirty_pad, 12), Some(false));
        assert_eq!(parse_seek_penalty_descriptor(&ssd_dirty_pad, 9), Some(false));

        // Spinning HDD (`IncursSeekPenalty = 1`) with clean and dirty tail padding.
        let hdd_clean = [12, 0, 0, 0, 12, 0, 0, 0, 1, 0, 0, 0];
        let hdd_dirty_pad = [12, 0, 0, 0, 9, 0, 0, 0, 0xFF, 0xAA, 0xBB, 0xCC];
        assert_eq!(parse_seek_penalty_descriptor(&hdd_clean, 12), Some(true));
        assert_eq!(parse_seek_penalty_descriptor(&hdd_dirty_pad, 9), Some(true));

        // Short `returned` count or invalid `Size` field must return `None`.
        assert_eq!(parse_seek_penalty_descriptor(&hdd_clean, 8), None);
        assert_eq!(parse_seek_penalty_descriptor(&hdd_clean, 0), None);
        assert_eq!(parse_seek_penalty_descriptor(&hdd_clean[..8], 12), None);
        let bad_size = [12, 0, 0, 0, 8, 0, 0, 0, 1, 0, 0, 0];
        assert_eq!(parse_seek_penalty_descriptor(&bad_size, 12), None);
    }
}
