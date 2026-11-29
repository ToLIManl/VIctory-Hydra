//! Bounded on-disk SSD cache for decoded DirectStorage BCPack texture chunks.
//!
//! When the title's `.rpf` archives sit on an HDD (or even on an SSD), every
//! BCPack texture request normally performs: file read -> zlib inflate ->
//! BCPack decode. Caching the decoded BC1-BC7 blocks inside a size-capped ring
//! pack on the user's cache SSD lets repeated loads skip HDD seeks, zlib, and
//! BCPack CPU decoding completely while keeping miss latency unchanged via a
//! bounded low-priority background writer.

use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, UNIX_EPOCH};

const DAT_NAME: &str = "bcpack-v1.dat";
const IDX_NAME: &str = "bcpack-v1.idx";
const IDX_TMP_NAME: &str = "bcpack-v1.idx.tmp";

const RECORD_MAGIC: u32 = 0x4B43_5042; // "BPCK"
const INDEX_MAGIC: u32 = 0x5844_4942; // "BIDX"
const FORMAT_VERSION: u32 = 1;

const RECORD_HEADER_SIZE: usize = 48;
const INDEX_HEADER_SIZE: usize = 24;
const INDEX_ENTRY_SIZE: usize = 56;
const RECORD_ALIGN: u64 = 64;

/// Default maximum on-disk size: 8 GiB (`VICTORY_BCPACK_CACHE_MB=8192`).
const DEFAULT_CAP_MB: u64 = 8192;
const MIN_CAP_BYTES: u64 = 64 << 20;
const MAX_CAP_BYTES: u64 = 64 << 30;
/// Always leave at least 2 GiB free on the cache drive so we never fill C:.
const MIN_DRIVE_FREE_BYTES: u64 = 2 << 30;
/// Skip caching individual chunks larger than 32 MiB.
const MAX_ENTRY_BYTES: usize = 32 << 20;
/// Bound in-flight background write copies so 16 GiB RAM systems never spike.
const MAX_PENDING_WRITE_BYTES: usize = 32 << 20;
const WRITE_QUEUE_DEPTH: usize = 64;
const IDX_SAVE_EVERY_WRITES: u64 = 128;
const IDX_IDLE_SAVE_SECS: u64 = 5;

/// Exact identifier of a file-backed DirectStorage BCPack request.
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
struct Entry {
    pos: u64,
    generation: u64,
    total_len: u64,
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
            let expected_len = align_record_len(key.dest_size as usize);
            if total_len != expected_len || pos.checked_add(total_len).is_none_or(|e| e > limit) {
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

/// Process-wide (or test-scoped) SSD BCPack texture cache handle.
pub(crate) struct BcpackCache {
    shared: Arc<Shared>,
    tx: SyncSender<WriteJob>,
}

impl BcpackCache {
    /// Returns the process-wide cache if enabled by `VICTORY_BCPACK_CACHE` and
    /// a cache directory is configured (`VICTORY_BCPACK_CACHE_DIR` or
    /// `VICTORY_CACHE_DIR`).
    pub(crate) fn global() -> Option<&'static BcpackCache> {
        static CACHE: OnceLock<Option<BcpackCache>> = OnceLock::new();
        CACHE.get_or_init(Self::from_env).as_ref()
    }

    fn from_env() -> Option<Self> {
        if let Ok(v) = std::env::var("VICTORY_BCPACK_CACHE")
            && matches!(v.trim(), "0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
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
        let requested_cap = cap_mb
            .saturating_mul(1 << 20)
            .clamp(MIN_CAP_BYTES, MAX_CAP_BYTES);
        match Self::open(&dir, requested_cap, true) {
            Ok(cache) => Some(cache),
            Err(error) => {
                tracing::warn!(dir = %dir.display(), %error, "dstorage: SSD BCPack texture cache unavailable; continuing without it");
                None
            }
        }
    }

    /// Opens or creates a bounded BCPack cache in `dir`. When `enforce_free_headroom`
    /// is true, caps the ring size so at least `MIN_DRIVE_FREE_BYTES` remain free.
    pub(crate) fn open(
        dir: &Path,
        requested_cap: u64,
        enforce_free_headroom: bool,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let dat_path = dir.join(DAT_NAME);
        let idx_path = dir.join(IDX_NAME);

        let writer = OpenOptions::new()
            .create(true)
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

        let index = std::fs::read(&idx_path)
            .ok()
            .and_then(|bytes| Index::from_bytes(&bytes, dat_len, cap_bytes))
            .unwrap_or_default();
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
            "dstorage: SSD BCPack texture cache ready"
        );

        Ok(Self { shared, tx })
    }

    /// Fast O(1) presence check (~30 ns) so misses never pay extra I/O setup.
    #[inline]
    pub(crate) fn contains(&self, key: &CacheKey) -> bool {
        self.shared
            .index
            .read()
            .ok()
            .is_some_and(|idx| idx.by_key.contains_key(key))
    }

    /// Reads the cached decoded BCn blocks directly into `out`.
    /// Returns `true` only when the inline header matches `key` AND the entry
    /// stayed live in the index across the entire read (torn-read proof).
    pub(crate) fn try_read(&self, key: &CacheKey, out: &mut [u8]) -> bool {
        if out.len() != key.dest_size as usize {
            return false;
        }
        let entry = {
            let Ok(idx) = self.shared.index.read() else {
                return false;
            };
            let Some(&e) = idx.by_key.get(key) else {
                return false;
            };
            e
        };

        let mut hdr = [0u8; RECORD_HEADER_SIZE];
        if read_exact_at(&self.shared.reader, &mut hdr, entry.pos).is_err() {
            return false;
        }
        if !verify_record_header(&hdr, key, entry.generation) {
            return false;
        }
        if read_exact_at(
            &self.shared.reader,
            out,
            entry.pos + RECORD_HEADER_SIZE as u64,
        )
        .is_err()
        {
            return false;
        }

        // Confirm the writer did not evict and begin overwriting this slot
        // while `read_exact_at` was in flight.
        let still_live = self.shared.index.read().ok().is_some_and(|idx| {
            idx.by_key
                .get(key)
                .is_some_and(|e| e.pos == entry.pos && e.generation == entry.generation)
        });
        if !still_live {
            return false;
        }

        let hits = self.shared.hits.fetch_add(1, Ordering::Relaxed) + 1;
        let hit_bytes = self
            .shared
            .hit_bytes
            .fetch_add(out.len() as u64, Ordering::Relaxed)
            + out.len() as u64;
        if hits == 1 || hits.is_multiple_of(500) {
            tracing::info!(
                hits,
                hit_mib = hit_bytes >> 20,
                written = self.shared.written.load(Ordering::Relaxed),
                evictions = self.shared.evictions.load(Ordering::Relaxed),
                "dstorage: SSD BCPack texture cache stats"
            );
        }
        true
    }

    /// Non-blocking enqueue of decoded BCn bytes for background SSD caching.
    /// Drops silently if the bounded queue or pending-byte budget is full so
    /// gameplay and DirectStorage workers never stall.
    pub(crate) fn enqueue_write(&self, key: CacheKey, data: &[u8]) {
        if data.is_empty() || data.len() > MAX_ENTRY_BYTES {
            return;
        }
        if align_record_len(data.len()) > self.shared.cap_bytes {
            return;
        }
        if self.contains(&key) {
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

fn encode_record_header(key: &CacheKey, generation: u64) -> [u8; RECORD_HEADER_SIZE] {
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
    hdr
}

fn verify_record_header(hdr: &[u8; RECORD_HEADER_SIZE], key: &CacheKey, generation: u64) -> bool {
    let magic = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
    let version = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
    let got_gen = u64::from_le_bytes(hdr[8..16].try_into().unwrap());
    let file_id = u64::from_le_bytes(hdr[16..24].try_into().unwrap());
    let offset = u64::from_le_bytes(hdr[24..32].try_into().unwrap());
    let source_size = u32::from_le_bytes(hdr[32..36].try_into().unwrap());
    let dest_size = u32::from_le_bytes(hdr[36..40].try_into().unwrap());
    let transform = u32::from_le_bytes(hdr[40..44].try_into().unwrap());
    let intermediate_size = u32::from_le_bytes(hdr[44..48].try_into().unwrap());
    magic == RECORD_MAGIC
        && version == FORMAT_VERSION
        && got_gen == generation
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
    loop {
        let recv = if dirty_writes > 0 {
            rx.recv_timeout(Duration::from_secs(IDX_IDLE_SAVE_SECS))
        } else {
            rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        };
        match recv {
            Ok(job) => {
                let len = job.data.len();
                let wrote = write_one(&shared, &writer, job.key, &job.data);
                shared.pending_bytes.fetch_sub(len, Ordering::AcqRel);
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

fn write_one(shared: &Shared, writer: &File, key: CacheKey, data: &[u8]) -> bool {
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
        }
        idx.next_gen = idx.next_gen.wrapping_add(1).max(1);
        let generation = idx.next_gen;
        idx.write_pos = pos + total_len;
        (pos, generation)
    };

    let hdr = encode_record_header(&key, generation);
    if write_all_at(writer, &hdr, pos).is_err() {
        return false;
    }
    if write_all_at(writer, data, pos + RECORD_HEADER_SIZE as u64).is_err() {
        return false;
    }
    let pad = (total_len as usize) - (RECORD_HEADER_SIZE + data.len());
    if pad > 0 {
        let zeros = [0u8; RECORD_ALIGN as usize];
        if write_all_at(
            writer,
            &zeros[..pad],
            pos + (RECORD_HEADER_SIZE + data.len()) as u64,
        )
        .is_err()
        {
            return false;
        }
    }

    if let Ok(mut idx) = shared.index.write() {
        idx.insert(
            key,
            Entry {
                pos,
                generation,
                total_len,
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
    fn round_trip_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let payload_a: Vec<u8> = (0..4096).map(|i| (i * 13 + 7) as u8).collect();
        let payload_b: Vec<u8> = (0..8192).map(|i| (i * 29 + 3) as u8).collect();
        let ka = key(0x1000, payload_a.len() as u32);
        let kb = key(0x9000, payload_b.len() as u32);

        {
            let cache = BcpackCache::open(dir.path(), 1 << 20, false).unwrap();
            assert!(!cache.contains(&ka));
            cache.enqueue_write(ka, &payload_a);
            cache.enqueue_write(kb, &payload_b);
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while (!cache.contains(&ka) || !cache.contains(&kb))
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(cache.contains(&ka));
            assert!(cache.contains(&kb));

            let mut out_a = vec![0u8; payload_a.len()];
            let mut out_b = vec![0u8; payload_b.len()];
            assert!(cache.try_read(&ka, &mut out_a));
            assert!(cache.try_read(&kb, &mut out_b));
            assert_eq!(out_a, payload_a);
            assert_eq!(out_b, payload_b);
            let (hits, written, evictions) = cache.stats();
            assert_eq!(hits, 2);
            assert_eq!(written, 2);
            assert_eq!(evictions, 0);
        }

        // Wait briefly for writer thread shutdown to flush bcpack-v1.idx.
        let idx_path = dir.path().join(IDX_NAME);
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !idx_path.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(idx_path.exists(), "index should be saved on close");

        // Reopen from disk and verify hits without re-writing.
        let cache2 = BcpackCache::open(dir.path(), 1 << 20, false).unwrap();
        assert!(cache2.contains(&ka));
        assert!(cache2.contains(&kb));
        let mut got_a = vec![0u8; payload_a.len()];
        let mut got_b = vec![0u8; payload_b.len()];
        assert!(cache2.try_read(&ka, &mut got_a));
        assert!(cache2.try_read(&kb, &mut got_b));
        assert_eq!(got_a, payload_a);
        assert_eq!(got_b, payload_b);
    }

    #[test]
    fn ring_cap_evicts_oldest_and_never_exceeds_limit() {
        let dir = tempfile::tempdir().unwrap();
        // Each 4096-byte payload + 48B header aligns to 4160 bytes; a 16 KiB cap holds 3 records.
        let cap = 16 * 1024;
        let cache = BcpackCache::open(dir.path(), cap, false).unwrap();
        let payloads: Vec<Vec<u8>> = (0..6u8).map(|i| vec![i.wrapping_add(11); 4096]).collect();
        for (i, payload) in payloads.iter().enumerate() {
            let k = key(i as u64 * 0x1000, 4096);
            cache.enqueue_write(k, payload);
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while !cache.contains(&k) && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(cache.contains(&k));
        }

        let dat_size = std::fs::metadata(dir.path().join(DAT_NAME)).unwrap().len();
        assert!(
            dat_size <= cap,
            "cache file grew past cap: {dat_size} > {cap}"
        );
        let (_, written, evictions) = cache.stats();
        assert_eq!(written, 6);
        assert!(evictions >= 3, "expected ring evictions, got {evictions}");

        // Latest entries must read back intact; evicted oldest entry must miss cleanly.
        assert!(!cache.contains(&key(0, 4096)));
        for i in 3..6usize {
            let mut got = vec![0u8; 4096];
            assert!(cache.try_read(&key(i as u64 * 0x1000, 4096), &mut got));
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
        while !cache.contains(&k) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }

        // Corrupt magic byte in bcpack-v1.dat.
        let dat = OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.path().join(DAT_NAME))
            .unwrap();
        dat.seek_write(&[0x00], 0).unwrap();

        let mut out = vec![0u8; 1024];
        assert!(
            !cache.try_read(&k, &mut out),
            "corrupt record must report miss"
        );
    }
}
