//! Every pipeline the title creates, kept on disk as the title described
//! it with the containers of its shaders, so that the next start can make
//! the host pipeline of each before the title creates it (`make::ls::listed`).
//!
//! The title creates its whole set while it loads, the same in every run:
//! some 60,000 in its first seconds, before its menu (54,474 vertex and
//! pixel pipelines, its 2,682 compute, 2,829 with a mesh stage), and some
//! 23,500 after the start is pressed, about 23 s before its world's first
//! frame (21,984 of them with a mesh stage: the world's materials); tens
//! more in minutes of play. It never says which of
//! them a place in the world draws with: its own are precompiled, so it
//! creates every permutation and binds what it needs. Compiled anew the
//! second batch takes minutes (3.5 of them on 32 threads) and
//! the title gives it 23 seconds; with this list they are compiled while
//! the menu shows.
//!
//! A record is one creation: its shaders by stage and container hash, then
//! the subobjects of its stream that the graphics state reads
//! (`GraphicsState::read`), as the title passed them, with an input
//! layout's elements and names written out in place of its pointers. A
//! record replayed goes through the same reading as the title's call, so
//! the list outlives a change to how those subobjects are read, and a
//! change to the translator. A subobject type the reading newly takes is
//! not in the records written before: the runs after such a change list
//! those creations again, and the files are then to be deleted for a run
//! to write anew.
//!
//! Four files beside the pipelines' blobs. [`FILE`]: [`TAG`], then each record
//! behind its length. [`SHADERS_FILE`]: the containers the records name.
//! [`QUADS_FILE`]: the keys of the pipelines a draw asked a quad mask
//! variant of, which the title says only at the draw ([`note_quad`]).
//! [`DRAWN_FILE`]: the keys of the graphics pipelines a draw actually used
//! ([`note_drawn`], `VICTORY_LS_KEEP_DRAWN_PIPELINES`). A
//! run appends what the files lack; creations are told apart by the key a
//! title pipeline has across runs (`make::ls::key_of`: the title's bytes can
//! differ in their padding). The creating thread only puts its record
//! aside ([`note`]); the files are read and written by whoever saves
//! ([`save`]: the blobs' writer, and the end). A run's first save scans the files
//! and works out every record's key, on the saving thread. A file's
//! reading ends at the first record that does not read (one a kill cut
//! short), and the next append writes over it.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D12::*;

use super::Shader;
use super::host::GraphicsState;

pub(crate) const FILE: &str = "created-pipelines.bin";
const TAG: &[u8; 8] = b"VICPSOS1";
/// The containers of the listed creations' shaders, each behind its length.
pub(crate) const SHADERS_FILE: &str = "created-shaders.bin";
const SHADERS_TAG: &[u8; 8] = b"VICPSHD1";
const CATALOG_BUFFER_CAPACITY: usize = 64 * 1024;
/// The keys of the pipelines a draw asked a quad mask variant of, a line each.
pub(crate) const QUADS_FILE: &str = "quad-pipelines.txt";
/// The keys of the graphics pipelines a draw actually used, a line each.
pub(crate) const DRAWN_FILE: &str = "drawn-pipelines.txt";

/// The stages a record names, by their number in it.
const STAGES: [&str; 8] = [
    "vertex",
    "pixel",
    "domain",
    "hull",
    "geometry",
    "compute",
    "amplification",
    "mesh",
];

/// The input layout's subobject type: the one whose data is pointers.
const INPUT_LAYOUT: u32 = 12;

/// One creation, taken down while the title's description is read.
pub(crate) struct Record {
    /// Per shader: its stage's number, then its container hash.
    shaders: Vec<u8>,
    count: u8,
    /// The subobjects of a stream, each as its type, its length and its
    /// data; `None` for a description that is no stream.
    state: Option<Vec<u8>>,
}

impl Record {
    pub(crate) fn new(stream: bool) -> Record {
        Record {
            shaders: Vec::new(),
            count: 0,
            state: stream.then(Vec::new),
        }
    }

    pub(crate) fn shader(&mut self, s: &Shader) {
        let (Some(stage), Ok(hash)) = (
            STAGES.iter().position(|&n| n == s.stage),
            u64::from_str_radix(&s.hash, 16),
        ) else {
            return;
        };
        self.shaders.push(stage as u8);
        self.shaders.extend_from_slice(&hash.to_le_bytes());
        self.count += 1;
    }

    /// Takes down a subobject the graphics state read.
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`, `size` bytes long.
    pub(crate) unsafe fn subobject(&mut self, kind: u32, at: *const u8, size: usize) {
        let Some(state) = &mut self.state else { return };
        let mut data = Vec::new();
        if kind == INPUT_LAYOUT {
            // SAFETY: an input layout's description lies at +8; its
            // elements and their names are the title's, alive for the call.
            unsafe {
                let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                if layout.pInputElementDescs.is_null() {
                    return;
                }
                let elements =
                    std::slice::from_raw_parts(layout.pInputElementDescs, layout.NumElements as usize);
                data.extend_from_slice(&layout.NumElements.to_le_bytes());
                for e in elements {
                    let name = CStr::from_ptr(e.SemanticName.0.cast()).to_bytes();
                    data.extend_from_slice(&(name.len() as u32).to_le_bytes());
                    data.extend_from_slice(name);
                    for field in [
                        e.SemanticIndex,
                        e.Format.0 as u32,
                        e.InputSlot,
                        e.AlignedByteOffset,
                        e.InputSlotClass.0 as u32,
                        e.InstanceDataStepRate,
                    ] {
                        data.extend_from_slice(&field.to_le_bytes());
                    }
                }
            }
        } else {
            // SAFETY: the caller's subobject; its data begins at +4.
            data.extend_from_slice(unsafe {
                std::slice::from_raw_parts(at.add(4), size.saturating_sub(4))
            });
        }
        state.extend_from_slice(&kind.to_le_bytes());
        state.extend_from_slice(&(data.len() as u32).to_le_bytes());
        state.extend_from_slice(&data);
    }

    fn body(&self) -> Vec<u8> {
        let mut body = Vec::with_capacity(
            2 + self.shaders.len() + self.state.as_ref().map_or(0, Vec::len),
        );
        body.push(self.count);
        body.extend_from_slice(&self.shaders);
        body.push(u8::from(self.state.is_some()));
        body.extend_from_slice(self.state.as_deref().unwrap_or_default());
        body
    }
}

/// This run's creations: their keys and their shaders' hashes, and what
/// of them is not looked up in the files yet (records by key, containers
/// by hash); and the pipelines a draw asked a quad mask variant of.
#[derive(Default)]
struct Noted {
    keys: HashSet<String>,
    fresh: Vec<(String, Vec<u8>)>,
    shaders: HashSet<String>,
    fresh_shaders: Vec<Arc<Shader>>,
    quads: HashSet<String>,
    fresh_quads: Vec<String>,
    drawn: HashSet<String>,
    fresh_drawn: Vec<String>,
}

impl Noted {
    fn note(&mut self, key: &str, record: &Record, shaders: &[Arc<Shader>]) {
        if self.keys.insert(key.to_owned()) {
            self.fresh.push((key.to_owned(), record.body()));
            for shader in shaders {
                if self.shaders.insert(shader.hash.clone()) {
                    self.fresh_shaders.push(Arc::clone(shader));
                }
            }
        }
    }
}

static NOTED: Mutex<Option<Noted>> = Mutex::new(None);

/// The title created the pipeline with `key`, described by `record`, of
/// `shaders`: put aside for the next save, with the containers of its
/// shaders, if this run has not seen the key. Nothing is kept without a
/// cache folder.
pub(crate) fn note(key: &str, record: &Record, shaders: &[Arc<Shader>]) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    noted.get_or_insert_with(Noted::default).note(key, record, shaders);
}

/// A draw asked for the quad mask variant of the pipeline with `key`.
pub(crate) fn note_quad(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.quads.insert(key.to_owned()) {
        noted.fresh_quads.push(key.to_owned());
    }
}

/// A draw asked for the graphics pipeline with `key` (called at most once per
/// pipeline per run from `make::ls::ready`).
pub(crate) fn note_drawn(key: &str) {
    if super::blobs::dir().is_none() {
        return;
    }
    let mut noted = NOTED.lock().unwrap_or_else(|e| e.into_inner());
    let noted = noted.get_or_insert_with(Noted::default);
    if noted.drawn.insert(key.to_owned()) {
        noted.fresh_drawn.push(key.to_owned());
    }
}

/// Whether anything waits for a save.
pub(crate) fn waiting() -> bool {
    NOTED.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|n| {
        !n.fresh.is_empty()
            || !n.fresh_shaders.is_empty()
            || !n.fresh_quads.is_empty()
            || !n.fresh_drawn.is_empty()
    })
}

/// The files as the saves of this run know them: the keys of the list's
/// records, the hashes of the stored containers, each file's length up to
/// its last whole record, the pipelines with a quad mask variant, and the
/// graphics pipelines draws asked for.
#[cfg_attr(test, derive(PartialEq, Debug))]
struct Disk {
    keys: HashSet<String>,
    whole: u64,
    shaders: HashSet<String>,
    shaders_whole: u64,
    quads: HashSet<String>,
    drawn: HashSet<String>,
}

static DISK: Mutex<Option<Disk>> = Mutex::new(None);
/// Set once the process-global `DISK` index has been initialized, so later
/// `container_bytes` / `ListedShaders::new` / `visit_list` calls do not retain
/// unused seed state in memory.
static DISK_LOADED: AtomicBool = AtomicBool::new(false);

/// A catalog file as it was read, to tell later whether it still holds the
/// exact same bytes without re-parsing its records: missing, or its length
/// and BLAKE3 content hash ([`read_fingerprinted`]). Using a content digest
/// instead of filesystem metadata avoids timestamp-resolution and delayed-
/// write-time holes (such as FAT's 2 s granularity or same-length in-place
/// overwrites with an unchanged mtime).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileFingerprint {
    Missing,
    Present { len: u64, hash: blake3::Hash },
}

impl FileFingerprint {
    /// Whether the file had no torn trailing bytes beyond `whole`.
    fn is_clean_at(self, whole: u64) -> bool {
        match self {
            Self::Missing => whole == 0,
            Self::Present { len, .. } => len == whole,
        }
    }

    /// Whether the file at `path` still matches `self` and ends at `whole`
    /// (no torn trailing bytes). Checks length before streaming the digest so
    /// grown, truncated, missing, or torn files reject without hashing.
    fn matches_at(self, path: &Path, whole: u64) -> bool {
        match self {
            Self::Missing => {
                whole == 0
                    && matches!(File::open(path), Err(error) if error.kind() == io::ErrorKind::NotFound)
            }
            Self::Present { len, hash } => {
                if len != whole {
                    return false;
                }
                let Ok(file) = File::open(path) else {
                    return false;
                };
                if file.metadata().ok().map(|meta| meta.len()) != Some(len) {
                    return false;
                }
                let mut reader = BufReader::with_capacity(CATALOG_BUFFER_CAPACITY, file);
                let mut hasher = blake3::Hasher::new();
                let mut read_len = 0u64;
                loop {
                    let chunk = match reader.fill_buf() {
                        Ok([]) => break,
                        Ok(chunk) => chunk,
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => return false,
                    };
                    let n = chunk.len();
                    read_len = read_len.saturating_add(n as u64);
                    if read_len > len {
                        return false;
                    }
                    hasher.update(chunk);
                    reader.consume(n);
                }
                read_len == len && hasher.finalize() == hash
            }
        }
    }
}

/// The file's bytes and its content fingerprint from one open file: empty and
/// [`FileFingerprint::Missing`] for a missing file, any other error returned.
fn read_fingerprinted(path: &Path) -> io::Result<(Vec<u8>, FileFingerprint)> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((Vec::new(), FileFingerprint::Missing));
        }
        Err(error) => return Err(error),
    };
    let cap = file
        .metadata()
        .ok()
        .and_then(|meta| usize::try_from(meta.len()).ok())
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    file.read_to_end(&mut bytes)?;
    let fingerprint = FileFingerprint::Present {
        len: bytes.len() as u64,
        hash: blake3::hash(&bytes),
    };
    Ok((bytes, fingerprint))
}

struct PendingShadersFile {
    dir: PathBuf,
    fingerprint: FileFingerprint,
    ptr: usize,
    len: usize,
}

struct SeededShaders {
    dir: PathBuf,
    fingerprint: FileFingerprint,
    hashes: HashSet<String>,
    whole: u64,
}

struct SeededList {
    dir: PathBuf,
    fingerprint: FileFingerprint,
    keys: HashSet<String>,
    whole: u64,
}

#[derive(Default)]
struct CatalogSeed {
    pending_shaders: Option<PendingShadersFile>,
    shaders: Option<SeededShaders>,
    list: Option<SeededList>,
}

/// Startup catalog indices captured by `container_bytes` + `ListedShaders::new`
/// and `visit_list`, handed off to the first `save()` so the blob writer thread
/// does not re-read and re-key the catalog files from disk.
static SEED: Mutex<Option<CatalogSeed>> = Mutex::new(None);

#[derive(Default, Debug, PartialEq, Eq)]
struct SeedHits {
    #[allow(dead_code)]
    list: bool,
    #[allow(dead_code)]
    shaders: bool,
}

fn read_list_index(dir: &Path) -> io::Result<(HashSet<String>, u64)> {
    let bytes = match std::fs::read(dir.join(FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error),
    };
    let mut keys = HashSet::new();
    let mut states = GraphicsStates::default();
    let whole = visit_raw_listed(&bytes, |record| {
        keys.insert(record.key_cached(&mut states));
    });
    Ok((keys, whole))
}

impl Disk {
    #[cfg(test)]
    fn read(dir: &Path) -> io::Result<Self> {
        Self::read_with_seed(dir, None).map(|(disk, _)| disk)
    }

    fn read_with_seed(
        dir: &Path,
        seed: Option<&Mutex<Option<CatalogSeed>>>,
    ) -> io::Result<(Self, SeedHits)> {
        let (seeded_list, seeded_shaders) = match seed {
            Some(seed) => {
                let mut guard = seed.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(catalog) = guard.as_mut() {
                    let list = catalog.list.take_if(|s| s.dir.as_path() == dir);
                    let shaders = catalog.shaders.take_if(|s| s.dir.as_path() == dir);
                    if catalog.list.is_none()
                        && catalog.shaders.is_none()
                        && catalog.pending_shaders.is_none()
                    {
                        *guard = None;
                    }
                    (list, shaders)
                } else {
                    (None, None)
                }
            }
            None => (None, None),
        };

        let mut hits = SeedHits::default();
        let (keys, whole) = match seeded_list {
            Some(seeded) if seeded.fingerprint.matches_at(&dir.join(FILE), seeded.whole) => {
                hits.list = true;
                (seeded.keys, seeded.whole)
            }
            _ => read_list_index(dir)?,
        };
        let (shaders, shaders_whole) = match seeded_shaders {
            Some(seeded)
                if seeded
                    .fingerprint
                    .matches_at(&dir.join(SHADERS_FILE), seeded.whole) =>
            {
                hits.shaders = true;
                (seeded.hashes, seeded.whole)
            }
            _ => shader_index(&dir.join(SHADERS_FILE))?,
        };
        Ok((
            Self {
                keys,
                whole,
                shaders,
                shaders_whole,
                quads: read_key_file(dir, QUADS_FILE),
                drawn: read_key_file(dir, DRAWN_FILE),
            },
            hits,
        ))
    }
}

fn open_at(path: &Path, whole: u64) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new().create(true).truncate(false).write(true).open(path)?;
    file.set_len(whole)?;
    file.seek(SeekFrom::Start(whole))?;
    Ok(file)
}

fn buffered_writer<W: Write>(file: W) -> BufWriter<W> {
    BufWriter::with_capacity(CATALOG_BUFFER_CAPACITY, file)
}

/// Writes `bodies`, each behind its length, at `whole` of the file at
/// `path` (behind `tag` in a new file); the file's length then.
fn append<'a>(
    path: &Path,
    whole: u64,
    tag: &[u8; 8],
    bodies: impl Iterator<Item = &'a [u8]>,
) -> io::Result<u64> {
    let mut out = buffered_writer(open_at(path, whole)?);
    let end = write_records(&mut out, whole, tag, bodies).and_then(|end| {
        out.flush()?;
        Ok(end)
    });
    // Discard any unwritten buffer after an error. The next append starts
    // at the last synced boundary and rewrites the batch from there.
    let (file, _) = out.into_parts();
    let end = end?;
    file.sync_data()?;
    Ok(end)
}

fn write_records<'a>(
    out: &mut impl Write,
    mut whole: u64,
    tag: &[u8; 8],
    bodies: impl Iterator<Item = &'a [u8]>,
) -> io::Result<u64> {
    if whole == 0 {
        out.write_all(tag)?;
        whole = tag.len() as u64;
    }
    for body in bodies {
        let len = u32::try_from(body.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "pipeline catalog record exceeds u32 length",
            )
        })?;
        out.write_all(&len.to_le_bytes())?;
        out.write_all(body)?;
        whole += 4 + u64::from(len);
    }
    Ok(whole)
}

fn append_shaders(path: &Path, whole: u64, shaders: &[Arc<Shader>]) -> io::Result<u64> {
    append(
        path,
        whole,
        SHADERS_TAG,
        shaders.iter().map(|shader| shader.container.as_slice()),
    )
}

/// Appends what was put aside and the files lack: the containers first,
/// so that the list names no shader the store has not. How many creations
/// it wrote and how many the list holds then; `None` with no cache folder
/// or nothing put aside. What a failed write leaves unwritten is put aside
/// again.
pub(crate) fn save() -> Option<io::Result<(usize, usize)>> {
    let dir = super::blobs::dir()?;
    // Held over the writes: one save at a time.
    let mut disk = DISK.lock().unwrap_or_else(|e| e.into_inner());
    let result = save_to_with_seed(dir, &mut disk, &NOTED, Some(&SEED), append_shaders);
    if disk.is_some() && !DISK_LOADED.swap(true, Ordering::AcqRel) {
        *SEED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    result
}

#[cfg(test)]
fn save_to(
    dir: &Path,
    disk: &mut Option<Disk>,
    noted: &Mutex<Option<Noted>>,
    append_shaders: impl FnOnce(&Path, u64, &[Arc<Shader>]) -> io::Result<u64>,
) -> Option<io::Result<(usize, usize)>> {
    save_to_with_seed(dir, disk, noted, None, append_shaders)
}

fn save_to_with_seed(
    dir: &Path,
    disk: &mut Option<Disk>,
    noted: &Mutex<Option<Noted>>,
    seed: Option<&Mutex<Option<CatalogSeed>>>,
    append_shaders: impl FnOnce(&Path, u64, &[Arc<Shader>]) -> io::Result<u64>,
) -> Option<io::Result<(usize, usize)>> {
    let (fresh, fresh_shaders, fresh_quads, fresh_drawn) = {
        let mut noted = noted.lock().unwrap_or_else(|e| e.into_inner());
        let noted = noted.as_mut()?;
        (
            std::mem::take(&mut noted.fresh),
            std::mem::take(&mut noted.fresh_shaders),
            std::mem::take(&mut noted.fresh_quads),
            std::mem::take(&mut noted.fresh_drawn),
        )
    };
    if fresh.is_empty()
        && fresh_shaders.is_empty()
        && fresh_quads.is_empty()
        && fresh_drawn.is_empty()
    {
        return None;
    }
    let put_back = |new_shaders, new, new_quads: Vec<String>, new_drawn: Vec<String>| {
        if let Some(noted) = noted.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            noted.fresh_shaders.extend::<Vec<_>>(new_shaders);
            noted.fresh.extend::<Vec<_>>(new);
            noted.fresh_quads.extend(new_quads);
            noted.fresh_drawn.extend(new_drawn);
        }
    };
    let disk = match disk {
        Some(disk) => disk,
        slot => match Disk::read_with_seed(dir, seed) {
            Ok((index, _)) => slot.insert(index),
            Err(error) => {
                put_back(fresh_shaders, fresh, fresh_quads, fresh_drawn);
                return Some(Err(error));
            }
        },
    };
    let new_shaders: Vec<_> = fresh_shaders
        .into_iter()
        .filter(|s| !disk.shaders.contains(&s.hash))
        .collect();
    let new: Vec<_> = fresh
        .into_iter()
        .filter(|(key, _)| !disk.keys.contains(key))
        .collect();
    let new_quads: Vec<_> = fresh_quads
        .into_iter()
        .filter(|key| !disk.quads.contains(key))
        .collect();
    let new_drawn: Vec<_> = fresh_drawn
        .into_iter()
        .filter(|key| !disk.drawn.contains(key))
        .collect();
    if !new_shaders.is_empty() {
        match append_shaders(&dir.join(SHADERS_FILE), disk.shaders_whole, &new_shaders) {
            Ok(whole) => {
                disk.shaders_whole = whole;
                disk.shaders.extend(new_shaders.iter().map(|s| s.hash.clone()));
            }
            Err(e) => {
                put_back(new_shaders, new, new_quads, new_drawn);
                return Some(Err(e));
            }
        }
    }
    if !new.is_empty() {
        match append(
            &dir.join(FILE),
            disk.whole,
            TAG,
            new.iter().map(|(_, body)| body.as_slice()),
        ) {
            Ok(whole) => disk.whole = whole,
            Err(e) => {
                put_back(Vec::new(), new, new_quads, new_drawn);
                return Some(Err(e));
            }
        }
    }
    let count = new.len();
    disk.keys.extend(new.into_iter().map(|(key, _)| key));
    if !new_quads.is_empty() {
        let written = std::fs::create_dir_all(dir)
            .and_then(|()| OpenOptions::new().create(true).append(true).open(dir.join(QUADS_FILE)))
            .and_then(|mut file| {
                file.write_all(
                    new_quads
                        .iter()
                        .map(|key| format!("{key}\n"))
                        .collect::<String>()
                        .as_bytes(),
                )
            });
        match written {
            Ok(()) => disk.quads.extend(new_quads),
            Err(e) => {
                put_back(Vec::new(), Vec::new(), new_quads, new_drawn);
                return Some(Err(e));
            }
        }
    }
    if !new_drawn.is_empty() {
        let written = std::fs::create_dir_all(dir)
            .and_then(|()| OpenOptions::new().create(true).append(true).open(dir.join(DRAWN_FILE)))
            .and_then(|mut file| {
                file.write_all(
                    new_drawn
                        .iter()
                        .map(|key| format!("{key}\n"))
                        .collect::<String>()
                        .as_bytes(),
                )
            });
        match written {
            Ok(()) => disk.drawn.extend(new_drawn),
            Err(e) => {
                put_back(Vec::new(), Vec::new(), Vec::new(), new_drawn);
                return Some(Err(e));
            }
        }
    }
    Some(Ok((count, disk.keys.len())))
}

fn read_complete(input: &mut impl Read, bytes: &mut [u8]) -> io::Result<bool> {
    match input.read_exact(bytes) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

/// Hash the saved containers in place in the read buffer. Only complete
/// records advance the append boundary, even when a length was torn.
fn shader_index(path: &Path) -> io::Result<(HashSet<String>, u64)> {
    let mut shaders = HashSet::new();
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((shaders, 0)),
        Err(error) => return Err(error),
    };
    let mut reader = BufReader::with_capacity(CATALOG_BUFFER_CAPACITY, file);
    let mut tag = [0; SHADERS_TAG.len()];
    if !read_complete(&mut reader, &mut tag)? || &tag != SHADERS_TAG {
        return Ok((shaders, 0));
    }
    let mut whole = SHADERS_TAG.len() as u64;
    let mut length = [0; 4];
    while read_complete(&mut reader, &mut length)? {
        let len = u32::from_le_bytes(length);
        let mut left = len as usize;
        let mut hash = blake3::Hasher::new();
        while left > 0 {
            let bytes = reader.fill_buf()?;
            let count = left.min(bytes.len());
            if count == 0 {
                return Ok((shaders, whole));
            }
            hash.update(&bytes[..count]);
            reader.consume(count);
            left -= count;
        }
        shaders.insert(hash.finalize().to_hex()[..16].to_owned());
        whole += 4 + u64::from(len);
    }
    Ok((shaders, whole))
}

/// Visit only complete records, hashing each container once from its actual bytes.
fn visit_shaders<'a>(bytes: &'a [u8], mut visit: impl FnMut(blake3::Hash, &'a [u8])) -> u64 {
    if !bytes.starts_with(SHADERS_TAG) {
        return 0;
    }
    let mut at = Reader(&bytes[SHADERS_TAG.len()..]);
    let mut whole = SHADERS_TAG.len();
    while let Some(container) = at.u32().and_then(|len| at.bytes(len as usize)) {
        whole += 4 + container.len();
        visit(blake3::hash(container), container);
    }
    whole as u64
}

fn container_bytes_in(dir: &Path, seed: Option<&Mutex<Option<CatalogSeed>>>) -> Vec<u8> {
    match read_fingerprinted(&dir.join(SHADERS_FILE)) {
        Ok((bytes, fingerprint)) => {
            if let Some(seed) = seed {
                let mut guard = seed.lock().unwrap_or_else(|e| e.into_inner());
                if std::ptr::eq(seed, &SEED) && DISK_LOADED.load(Ordering::Acquire) {
                    *guard = None;
                } else {
                    let catalog = guard.get_or_insert_with(CatalogSeed::default);
                    catalog.shaders = None;
                    catalog.pending_shaders = Some(PendingShadersFile {
                        dir: dir.to_path_buf(),
                        fingerprint,
                        ptr: bytes.as_ptr() as usize,
                        len: bytes.len(),
                    });
                }
            }
            bytes
        }
        Err(_) => {
            if let Some(seed) = seed {
                let mut guard = seed.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(catalog) = guard.as_mut() {
                    catalog.pending_shaders = None;
                    catalog.shaders = None;
                }
            }
            Vec::new()
        }
    }
}

pub(crate) fn container_bytes() -> Vec<u8> {
    super::blobs::dir()
        .map(|dir| {
            let seed = (!DISK_LOADED.load(Ordering::Acquire)).then_some(&SEED);
            container_bytes_in(dir, seed)
        })
        .unwrap_or_default()
}

/// First 8 bytes of a BLAKE3 digest as big-endian `u64`, matching the 16
/// lowercase hex digits of `Shader::hash` without heap allocation.
fn short_hash(full: blake3::Hash) -> u64 {
    let bytes = full.as_bytes();
    u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

/// Lowercase 16-digit hex representation of a `u64` hash on the stack.
fn hex_u64(v: u64) -> [u8; 16] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 16];
    for (i, byte) in v.to_be_bytes().into_iter().enumerate() {
        out[i * 2] = HEX[usize::from(byte >> 4)];
        out[i * 2 + 1] = HEX[usize::from(byte & 0x0f)];
    }
    out
}

fn hex_string(v: u64) -> String {
    let buf = hex_u64(v);
    std::str::from_utf8(&buf).expect("ASCII hex").to_owned()
}

/// Parses a 16-character lowercase hex short hash (matching `Shader::hash` /
/// `blake3::Hash::to_hex()[..16]`) into its big-endian `u64` value.
fn parse_hex_u64(short: &str) -> Option<u64> {
    let bytes = short.as_bytes();
    if bytes.len() != 16 {
        return None;
    }
    let mut v = 0u64;
    for &b in bytes {
        let nibble = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            _ => return None,
        };
        v = (v << 4) | u64::from(nibble);
    }
    Some(v)
}

/// The listed thread owns this index. Many recipes name the same shader: a
/// repeat should neither hash its bytes again nor contend with live creations.
pub(crate) struct ListedShaders<'a>(HashMap<u64, (blake3::Hash, &'a [u8], Option<Arc<Shader>>)>);

impl<'a> ListedShaders<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        let seed = (!DISK_LOADED.load(Ordering::Acquire)).then_some(&SEED);
        Self::new_with_seed(bytes, seed)
    }

    fn new_with_seed(bytes: &'a [u8], seed: Option<&Mutex<Option<CatalogSeed>>>) -> Self {
        let mut entries = HashMap::new();
        let whole = visit_shaders(bytes, |full, container| {
            entries.insert(short_hash(full), (full, container, None));
        });
        if let Some(seed) = seed {
            let pending = {
                let mut guard = seed.lock().unwrap_or_else(|e| e.into_inner());
                if std::ptr::eq(seed, &SEED) && DISK_LOADED.load(Ordering::Acquire) {
                    *guard = None;
                    None
                } else {
                    guard.as_mut().and_then(|catalog| {
                        catalog.pending_shaders.take_if(|p| {
                            p.len == bytes.len()
                                && (bytes.is_empty() || p.ptr == bytes.as_ptr() as usize)
                        })
                    })
                }
            };
            if let Some(pending) = pending
                && pending.fingerprint.is_clean_at(whole)
            {
                let hashes: HashSet<String> = entries.keys().map(|&h| hex_string(h)).collect();
                let mut guard = seed.lock().unwrap_or_else(|e| e.into_inner());
                if std::ptr::eq(seed, &SEED) && DISK_LOADED.load(Ordering::Acquire) {
                    *guard = None;
                } else {
                    let catalog = guard.get_or_insert_with(CatalogSeed::default);
                    catalog.shaders = Some(SeededShaders {
                        dir: pending.dir,
                        fingerprint: pending.fingerprint,
                        hashes,
                        whole,
                    });
                }
            }
        }
        Self(entries)
    }

    pub(crate) fn resolve(&mut self, stage: &'static str, short: &str) -> Option<Arc<Shader>> {
        let key = parse_hex_u64(short)?;
        let (full, bytes, held) = self.0.get_mut(&key)?;
        Some(
            held.get_or_insert_with(|| super::shader_hashed(stage, bytes, *full))
                .clone(),
        )
    }
}

/// Deduplicates identical raw graphics-state subobject slices across the
/// pipeline catalog into cached `(GraphicsState, describe())` entries. Both
/// decoding and formatting run once per distinct render state (~1.6k states
/// across ~81k graphics pipelines), and the cache is dropped as soon as
/// catalog scanning finishes.
#[derive(Default)]
struct GraphicsStates<'a>(HashMap<&'a [u8], (GraphicsState, String)>);

impl<'a> GraphicsStates<'a> {
    fn get(&mut self, raw: &'a [u8]) -> (&GraphicsState, &str) {
        let (state, described) = self.0.entry(raw).or_insert_with(|| {
            let built = decode_graphics_state(raw);
            let desc = built.describe();
            (built, desc)
        });
        (state, described.as_str())
    }
}

/// Inline storage for a listed recipe's `(stage, short_hash)` pairs: avoids
/// heap allocation for all typical 1–4 stage pipelines while remaining
/// lossless for arbitrary stage counts.
struct ShaderList {
    inline: [(&'static str, u64); 4],
    len: usize,
    overflow: Vec<(&'static str, u64)>,
}

impl ShaderList {
    const fn new() -> Self {
        Self {
            inline: [("", 0); 4],
            len: 0,
            overflow: Vec::new(),
        }
    }

    fn push(&mut self, entry: (&'static str, u64)) {
        if self.overflow.is_empty() && self.len < self.inline.len() {
            self.inline[self.len] = entry;
            self.len += 1;
        } else {
            if self.overflow.is_empty() {
                self.overflow.extend_from_slice(&self.inline[..self.len]);
            }
            self.overflow.push(entry);
        }
    }

    fn as_slice(&self) -> &[(&'static str, u64)] {
        if self.overflow.is_empty() {
            &self.inline[..self.len]
        } else {
            self.overflow.as_slice()
        }
    }
}

/// Exact same key hash as [`super::make::ls::key_of`], accepting a cached
/// `GraphicsState::describe()` string (empty when there is no graphics state)
/// so catalog scanning does not re-format identical render states.
fn key_of_described<'a>(
    shaders: impl Iterator<Item = (&'a str, &'a str)>,
    described: &str,
) -> String {
    let mut key = blake3::Hasher::new();
    for (stage, hash) in shaders {
        key.update(stage.as_bytes());
        key.update(hash.as_bytes());
    }
    key.update(described.as_bytes());
    key.finalize().to_hex()[..32].to_owned()
}

struct RawListed<'a> {
    shaders: ShaderList,
    state: Option<&'a [u8]>,
}

impl<'a> RawListed<'a> {
    fn key_cached(&self, cache: &mut GraphicsStates<'a>) -> String {
        let described = match self.state {
            Some(raw) => cache.get(raw).1,
            None => "",
        };
        self.key_with(described)
    }

    fn key_with(&self, described: &str) -> String {
        let shaders = self.shaders.as_slice();
        let mut stack = [[0u8; 16]; 4];
        let mut heap = Vec::new();
        let hexes: &[[u8; 16]] = if shaders.len() <= stack.len() {
            for (slot, &(_, h)) in stack.iter_mut().zip(shaders) {
                *slot = hex_u64(h);
            }
            &stack[..shaders.len()]
        } else {
            heap.extend(shaders.iter().map(|&(_, h)| hex_u64(h)));
            &heap
        };
        key_of_described(
            shaders.iter().zip(hexes).map(|(&(stage, _), buf)| {
                (stage, std::str::from_utf8(buf).expect("ASCII hex"))
            }),
            described,
        )
    }

    fn shaders_owned(&self) -> Vec<(&'static str, String)> {
        let slice = self.shaders.as_slice();
        let mut out = Vec::with_capacity(slice.len());
        for &(stage, hash) in slice {
            out.push((stage, hex_string(hash)));
        }
        out
    }
}

/// The keys of the pipelines a draw of some run asked a quad mask variant
/// of.
pub(crate) fn quads() -> HashSet<String> {
    super::blobs::dir().map_or_else(HashSet::new, |dir| read_key_file(dir, QUADS_FILE))
}

/// The keys of the graphics pipelines draws of earlier runs asked for.
pub(crate) fn drawn() -> HashSet<String> {
    super::blobs::dir().map_or_else(HashSet::new, |dir| read_key_file(dir, DRAWN_FILE))
}

/// Reads a newline-separated key file (accepting both plain `<key>` lines and
/// legacy `<key> <session>` lines from earlier builds).
fn read_key_file(dir: &Path, file: &str) -> HashSet<String> {
    let listed = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
    listed
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// One creation read back from the file, borrowing its raw subobject bytes
/// zero-copy from the catalog buffer.
pub(crate) struct Listed<'a> {
    /// Stage and container hash, as `Shader` has them.
    pub(crate) shaders: Vec<(&'static str, String)>,
    /// A stream's validated raw subobject bytes; `None` if it was no stream.
    state: Option<&'a [u8]>,
    /// Cached decoded graphics state populated by [`visit_list`].
    decoded: Option<&'a GraphicsState>,
    /// Cached `GraphicsState::describe()` string populated by [`visit_list`].
    described: Option<&'a str>,
}

impl<'a> Listed<'a> {
    /// The graphics state the title's call made of these subobjects.
    pub(crate) fn graphics(&self) -> Option<Box<GraphicsState>> {
        if let Some(cached) = self.decoded {
            return Some(Box::new(cached.clone()));
        }
        self.state.map(|raw| Box::new(decode_graphics_state(raw)))
    }

    /// The key the title pipeline has across runs (`make::ls::key_of`).
    #[allow(dead_code)]
    pub(crate) fn key(&self) -> String {
        if let Some(described) = self.described {
            return key_of_described(
                self.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())),
                described,
            );
        }
        super::make::ls::key_of(
            self.shaders.iter().map(|(stage, hash)| (*stage, hash.as_str())),
            self.graphics().as_deref(),
        )
    }
}

fn decode_graphics_state(raw: &[u8]) -> GraphicsState {
    let mut graphics = GraphicsState::default();
    let mut at = Reader(raw);
    while !at.0.is_empty() {
        let (Some(kind), Some(len)) = (at.u32(), at.u32()) else {
            break;
        };
        let Some(data) = at.bytes(len as usize) else {
            break;
        };
        if kind == INPUT_LAYOUT {
            let Some((names, fields)) = input_layout(data) else {
                continue;
            };
            graphics.set_input_layout(names, fields);
        } else {
            // The type, then the data as the title had it at +4; the
            // room of the largest subobject, so a short record reads
            // zeros.
            let mut subobject = [0u8; 4 + 336];
            subobject[..4].copy_from_slice(&kind.to_le_bytes());
            let copy_len = data.len().min(336);
            subobject[4..4 + copy_len].copy_from_slice(&data[..copy_len]);
            // SAFETY: a whole subobject of any type the state reads.
            unsafe { graphics.read(kind, subobject.as_ptr()) };
        }
    }
    graphics
}

/// An input layout's semantic names and raw element fields from a record's data.
fn input_layout(data: &[u8]) -> Option<(Vec<CString>, Vec<[u32; 6]>)> {
    let mut at = Reader(data);
    let count = at.u32()? as usize;
    // Each element takes at least 28 bytes (4-byte name length + six u32 fields);
    // bound the preallocation so a corrupt untrusted count cannot abort on OOM.
    let cap = count.min(at.0.len() / 28);
    let mut names = Vec::with_capacity(cap);
    let mut fields = Vec::with_capacity(cap);
    for _ in 0..count {
        let len = at.u32()? as usize;
        names.push(CString::new(at.bytes(len)?).ok()?);
        fields.push([
            at.u32()?,
            at.u32()?,
            at.u32()?,
            at.u32()?,
            at.u32()?,
            at.u32()?,
        ]);
    }
    Some((names, fields))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(taken)
    }

    fn u8(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }

    fn u32(&mut self) -> Option<u32> {
        self.bytes(4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.bytes(8)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_le_bytes)
    }
}

/// One record's body, validated in place without copying subobject payloads.
fn raw_listed(body: &[u8]) -> Option<RawListed<'_>> {
    let mut at = Reader(body);
    let mut shaders = ShaderList::new();
    for _ in 0..at.u8()? {
        let stage = *STAGES.get(usize::from(at.u8()?))?;
        shaders.push((stage, at.u64()?));
    }
    let state = match at.u8()? {
        0 => None,
        _ => {
            let raw = at.0;
            while !at.0.is_empty() {
                let _kind = at.u32()?;
                let len = at.u32()? as usize;
                let _ = at.bytes(len)?;
            }
            Some(raw)
        }
    };
    Some(RawListed { shaders, state })
}

/// Visits each valid recipe zero-copy in file order, returning the append boundary.
fn visit_raw_listed<'a>(bytes: &'a [u8], mut visit: impl FnMut(RawListed<'a>)) -> u64 {
    if !bytes.starts_with(TAG) {
        return 0;
    }
    let mut at = Reader(&bytes[TAG.len()..]);
    let mut whole = TAG.len();
    while let Some(record) = at
        .u32()
        .and_then(|len| Some((len, at.bytes(len as usize)?)))
        .and_then(|(len, body)| raw_listed(body).map(|l| (len, l)))
    {
        whole += 4 + record.0 as usize;
        visit(record.1);
    }
    whole as u64
}

/// Visits each valid recipe in file order, returning the append boundary.
/// Process one at a time so the decoded graphics state of every earlier
/// recipe does not accumulate while the pending pipelines are made.
#[cfg(test)]
fn visit_listed<'a>(bytes: &'a [u8], mut visit: impl FnMut(Listed<'a>)) -> u64 {
    visit_raw_listed(bytes, |raw| {
        visit(Listed {
            shaders: raw.shaders_owned(),
            state: raw.state,
            decoded: None,
            described: None,
        });
    })
}

#[cfg(test)]
fn parse(bytes: &[u8]) -> (Vec<Listed<'_>>, u64) {
    let mut records = Vec::new();
    let whole = visit_listed(bytes, |record| records.push(record));
    (records, whole)
}

fn visit_list_in(
    dir: &Path,
    seed: Option<&Mutex<Option<CatalogSeed>>>,
    mut visit: impl FnMut(Listed<'_>),
) {
    let Ok((bytes, fingerprint)) = read_fingerprinted(&dir.join(FILE)) else {
        if let Some(seed) = seed {
            let mut guard = seed.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(catalog) = guard.as_mut() {
                catalog.list = None;
            }
        }
        return;
    };
    let mut states = GraphicsStates::default();
    let mut keys = seed.map(|_| HashSet::new());
    let whole = visit_raw_listed(&bytes, |raw| {
        let shaders = raw.shaders_owned();
        match raw.state {
            Some(state_bytes) => {
                let (decoded, described) = states.get(state_bytes);
                if let Some(keys) = &mut keys {
                    keys.insert(raw.key_with(described));
                }
                visit(Listed {
                    shaders,
                    state: Some(state_bytes),
                    decoded: Some(decoded),
                    described: Some(described),
                });
            }
            None => {
                if let Some(keys) = &mut keys {
                    keys.insert(raw.key_with(""));
                }
                visit(Listed {
                    shaders,
                    state: None,
                    decoded: None,
                    described: Some(""),
                });
            }
        }
    });
    if let (Some(seed), Some(keys)) = (seed, keys) {
        let mut guard = seed.lock().unwrap_or_else(|e| e.into_inner());
        if std::ptr::eq(seed, &SEED) && DISK_LOADED.load(Ordering::Acquire) {
            *guard = None;
            return;
        }
        let catalog = guard.get_or_insert_with(CatalogSeed::default);
        catalog.list = fingerprint.is_clean_at(whole).then(|| SeededList {
            dir: dir.to_path_buf(),
            fingerprint,
            keys,
            whole,
        });
    }
}

/// Visits every saved creation, or nothing without a catalog file.
pub(crate) fn visit_list(visit: impl FnMut(Listed<'_>)) {
    if let Some(dir) = super::blobs::dir() {
        let seed = (!DISK_LOADED.load(Ordering::Acquire)).then_some(&SEED);
        visit_list_in(dir, seed, visit);
    }
}

#[cfg(test)]
#[path = "created/retry_tests.rs"]
mod retry_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visiting_recipes_stops_at_the_start_of_a_bad_record() {
        let recipe = [0, 0];
        let mut file = TAG.to_vec();
        file.extend_from_slice(&2u32.to_le_bytes());
        file.extend_from_slice(&recipe);
        let whole = file.len() as u64;
        for body in [&[1, 255][..], &recipe] {
            file.extend_from_slice(&(body.len() as u32).to_le_bytes());
            file.extend_from_slice(body);
        }
        let mut visited = 0;
        assert_eq!(visit_listed(&file, |_| visited += 1), whole);
        assert_eq!(visited, 1);
        assert_eq!(visit_listed(b"wrong tag", |_| panic!("unexpected recipe")), 0);
    }

    #[test]
    fn listed_shaders_share_live_creations_and_ignore_a_torn_last_record() {
        let data = b"synthetic listed shader";
        let mut file = SHADERS_TAG.to_vec();
        file.extend_from_slice(&(data.len() as u32).to_le_bytes());
        file.extend_from_slice(data);
        let whole = file.len();
        file.extend_from_slice(&12u32.to_le_bytes());
        file.push(9);
        let mut count = 0;
        assert_eq!(visit_shaders(&file, |_, _| count += 1), whole as u64);
        assert_eq!(count, 1);
        let live = super::super::shader("pixel", data);
        let mut stored = ListedShaders::new(&file);
        assert!(stored.resolve("pixel", "not in the file").is_none());
        for _ in 0..2 {
            assert!(Arc::ptr_eq(&live, &stored.resolve("pixel", &live.hash).unwrap()));
        }
    }

    #[test]
    fn drawn_pipeline_keys_save_deduplicate_and_reload() {
        let dir = std::env::temp_dir().join(format!(
            "victory-drawn-keys-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let noted = Mutex::new(Some(Noted {
            drawn: HashSet::from(["aaa".to_owned(), "bbb".to_owned()]),
            fresh_drawn: vec!["aaa".to_owned(), "bbb".to_owned()],
            ..Noted::default()
        }));
        let mut disk = None;
        assert!(matches!(
            save_to(&dir, &mut disk, &noted, append_shaders),
            Some(Ok((0, 0)))
        ));
        assert_eq!(
            read_key_file(&dir, DRAWN_FILE),
            HashSet::from(["aaa".to_owned(), "bbb".to_owned()])
        );
        // Re-noting an existing key and a new key appends only the new key on disk.
        {
            let mut guard = noted.lock().unwrap();
            let n = guard.as_mut().unwrap();
            n.fresh_drawn.push("aaa".to_owned());
            n.fresh_drawn.push("ccc".to_owned());
        }
        assert!(matches!(
            save_to(&dir, &mut disk, &noted, append_shaders),
            Some(Ok((0, 0)))
        ));
        let raw = std::fs::read_to_string(dir.join(DRAWN_FILE)).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines, vec!["aaa", "bbb", "ccc"]);
        // Also accepts legacy `<key> <session>` format gracefully.
        std::fs::write(dir.join(DRAWN_FILE), "aaa 4\nbbb\nccc 2\n").unwrap();
        assert_eq!(
            read_key_file(&dir, DRAWN_FILE),
            HashSet::from(["aaa".to_owned(), "bbb".to_owned(), "ccc".to_owned()])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn short_hash_hex_u64_and_parse_match_blake3_prefix() {
        for input in [b"".as_slice(), b"a", b"shader container bytes", &[0xff; 64]] {
            let full = blake3::hash(input);
            let h = short_hash(full);
            let buf = hex_u64(h);
            let expected = &full.to_hex()[..16];
            assert_eq!(std::str::from_utf8(&buf).unwrap(), expected);
            assert_eq!(hex_string(h), expected);
            assert_eq!(parse_hex_u64(expected), Some(h));
        }
        assert_eq!(hex_string(0), "0000000000000000");
        assert_eq!(hex_string(0x0001_0203_abcd_ef09), "00010203abcdef09");
        assert_eq!(hex_string(u64::MAX), "ffffffffffffffff");
        assert_eq!(parse_hex_u64("00010203abcdef09"), Some(0x0001_0203_abcd_ef09));
        // Reject uppercase, wrong length, and non-hex strings.
        assert_eq!(parse_hex_u64("00010203ABCDEF09"), None);
        assert_eq!(parse_hex_u64("0"), None);
        assert_eq!(parse_hex_u64("00010203abcdef090"), None);
        assert_eq!(parse_hex_u64("not in the file!"), None);
    }

    #[test]
    fn shader_list_handles_inline_and_overflow_stages() {
        let mut list = ShaderList::new();
        assert!(list.as_slice().is_empty());
        let items = [
            ("vertex", 1),
            ("pixel", 2),
            ("domain", 3),
            ("hull", 4),
            ("geometry", 5),
            ("mesh", 6),
        ];
        for (idx, &item) in items.iter().enumerate() {
            list.push(item);
            assert_eq!(list.as_slice(), &items[..=idx]);
        }
    }

    #[test]
    fn corrupt_input_layout_element_count_does_not_abort() {
        let mut body = vec![0u8, 1u8]; // 0 shaders, has graphics state
        body.extend_from_slice(&INPUT_LAYOUT.to_le_bytes());
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(&u32::MAX.to_le_bytes());
        let mut file = TAG.to_vec();
        file.extend_from_slice(&(body.len() as u32).to_le_bytes());
        file.extend_from_slice(&body);

        let mut seen = 0;
        let whole = visit_listed(&file, |record| {
            seen += 1;
            let state = record.graphics().expect("has graphics state");
            assert_eq!(state.describe(), GraphicsState::default().describe());
        });
        assert_eq!(seen, 1);
        assert_eq!(whole, file.len() as u64);
    }

    #[test]
    fn graphics_state_dedup_and_key_of_described_match_make_ls_key_of() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        use windows::core::PCSTR;

        let sem = CString::new("POSITION").unwrap();
        // Console-only DXGI_FORMAT(118) remaps via `pc_format` to 45.
        let elem = D3D12_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(sem.as_ptr().cast()),
            SemanticIndex: 0,
            Format: DXGI_FORMAT(118),
            InputSlot: 1,
            AlignedByteOffset: 12,
            InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        };
        let layout = D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: &elem,
            NumElements: 1,
        };
        let mut layout_sub = [0u64; 3];
        layout_sub[0] = u64::from(INPUT_LAYOUT);
        let mut mask_sub = [0u8; 8];
        mask_sub[..4].copy_from_slice(&9u32.to_le_bytes());
        mask_sub[4..8].copy_from_slice(&0x55aa_u32.to_le_bytes());

        let mut expected = GraphicsState::default();
        unsafe {
            layout_sub
                .as_mut_ptr()
                .cast::<u8>()
                .add(8)
                .cast::<D3D12_INPUT_LAYOUT_DESC>()
                .write_unaligned(layout);
            assert!(expected.read(INPUT_LAYOUT, layout_sub.as_ptr().cast()));
            assert!(expected.read(9, mask_sub.as_ptr()));
        }

        let mut rec_a = Record::new(true);
        let mut rec_b = Record::new(true);
        let mut rec_c = Record::new(true);
        let s1 = super::super::shader("vertex", b"vs-a");
        let s2 = super::super::shader("pixel", b"ps-a");
        let s3 = super::super::shader("pixel", b"ps-b");
        rec_a.shader(&s1);
        rec_a.shader(&s2);
        rec_b.shader(&s1);
        rec_b.shader(&s3);
        rec_c.shader(&s1);
        rec_c.shader(&s2);
        let mut mask_sub_c = mask_sub;
        mask_sub_c[4..8].copy_from_slice(&0x1234_u32.to_le_bytes());
        unsafe {
            for rec in [&mut rec_a, &mut rec_b] {
                rec.subobject(INPUT_LAYOUT, layout_sub.as_ptr().cast(), 24);
                rec.subobject(9, mask_sub.as_ptr(), 8);
            }
            rec_c.subobject(INPUT_LAYOUT, layout_sub.as_ptr().cast(), 24);
            rec_c.subobject(9, mask_sub_c.as_ptr(), 8);
        }

        let mut file = TAG.to_vec();
        for body in [rec_a.body(), rec_b.body(), rec_c.body()] {
            file.extend_from_slice(&(body.len() as u32).to_le_bytes());
            file.extend_from_slice(&body);
        }

        let mut raw_records = Vec::new();
        let whole = visit_raw_listed(&file, |r| raw_records.push(r));
        assert_eq!(whole, file.len() as u64);
        assert_eq!(raw_records.len(), 3);

        let mut cache = GraphicsStates::default();
        let k_a = raw_records[0].key_cached(&mut cache);
        let k_b = raw_records[1].key_cached(&mut cache);
        let k_c = raw_records[2].key_cached(&mut cache);
        // `rec_a` and `rec_b` share identical state bytes, so only 2 unique states are cached.
        assert_eq!(cache.0.len(), 2);

        const GOLDEN_KEY: &str = "4c62d289523e020bb8d6062ef4017d4b";
        const GOLDEN_DESC: &str = concat!(
            "D3D12_BLEND_DESC { AlphaToCoverageEnable: BOOL(0), IndependentBlendEnable: BOOL(0), RenderTarget: [",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }, ",
            "D3D12_RENDER_TARGET_BLEND_DESC { BlendEnable: BOOL(0), LogicOpEnable: BOOL(0), SrcBlend: D3D12_BLEND(2), DestBlend: D3D12_BLEND(1), BlendOp: D3D12_BLEND_OP(1), SrcBlendAlpha: D3D12_BLEND(2), DestBlendAlpha: D3D12_BLEND(1), BlendOpAlpha: D3D12_BLEND_OP(1), LogicOp: D3D12_LOGIC_OP(4), RenderTargetWriteMask: 15 }] } ",
            "21930 ",
            "D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE(3), CullMode: D3D12_CULL_MODE(3), FrontCounterClockwise: BOOL(0), DepthBias: 0, DepthBiasClamp: 0.0, SlopeScaledDepthBias: 0.0, DepthClipEnable: BOOL(1), MultisampleEnable: BOOL(0), AntialiasedLineEnable: BOOL(0), ForcedSampleCount: 0, ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE(0) } ",
            "D3D12_DEPTH_STENCIL_DESC { DepthEnable: BOOL(1), DepthWriteMask: D3D12_DEPTH_WRITE_MASK(1), DepthFunc: D3D12_COMPARISON_FUNC(2), StencilEnable: BOOL(0), StencilReadMask: 255, StencilWriteMask: 255, FrontFace: D3D12_DEPTH_STENCILOP_DESC { StencilFailOp: D3D12_STENCIL_OP(1), StencilDepthFailOp: D3D12_STENCIL_OP(1), StencilPassOp: D3D12_STENCIL_OP(1), StencilFunc: D3D12_COMPARISON_FUNC(8) }, BackFace: D3D12_DEPTH_STENCILOP_DESC { StencilFailOp: D3D12_STENCIL_OP(1), StencilDepthFailOp: D3D12_STENCIL_OP(1), StencilPassOp: D3D12_STENCIL_OP(1), StencilFunc: D3D12_COMPARISON_FUNC(8) } } ",
            "[\"\\\"POSITION\\\" 0 45 1 12 0 0\"] 0 0 ",
            "D3D12_RT_FORMAT_ARRAY { RTFormats: [DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0), DXGI_FORMAT(0)], NumRenderTargets: 0 } ",
            "0 DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }"
        );
        assert_eq!(expected.describe(), GOLDEN_DESC);
        assert_eq!(k_a, GOLDEN_KEY);

        let (recipes, _) = parse(&file);
        assert_eq!(recipes[0].graphics().unwrap().describe(), GOLDEN_DESC);
        assert_eq!(k_a, recipes[0].key());
        assert_eq!(k_b, recipes[1].key());
        assert_eq!(k_c, recipes[2].key());
    }
}

#[cfg(test)]
mod seed_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        static MADE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "victory-seed-{tag}-{}-{}-{seq}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn stored_short(container: &[u8]) -> u64 {
        short_hash(blake3::hash(container))
    }

    fn body(shaders: &[(u8, u64)], stream: bool) -> Vec<u8> {
        let mut body = vec![shaders.len() as u8];
        for (stage, hash) in shaders {
            body.push(*stage);
            body.extend_from_slice(&hash.to_le_bytes());
        }
        body.push(u8::from(stream));
        body
    }

    fn file_of(tag: &[u8; 8], bodies: &[&[u8]], torn: Option<(u32, &[u8])>) -> Vec<u8> {
        let mut file = tag.to_vec();
        for body in bodies {
            file.extend_from_slice(&(body.len() as u32).to_le_bytes());
            file.extend_from_slice(body);
        }
        if let Some((len, part)) = torn {
            file.extend_from_slice(&len.to_le_bytes());
            file.extend_from_slice(part);
        }
        file
    }

    /// Simulates the exact startup scan sequence performed by `ls_make::listed`.
    fn scan_like_listed(dir: &Path, seed: &Mutex<Option<CatalogSeed>>) -> usize {
        let bytes = container_bytes_in(dir, Some(seed));
        let mut stored = ListedShaders::new_with_seed(&bytes, Some(seed));
        let mut visited = 0usize;
        visit_list_in(dir, Some(seed), |listed| {
            visited += 1;
            let _resolved: Option<Vec<Arc<Shader>>> = listed
                .shaders
                .iter()
                .map(|(stage, hash)| stored.resolve(stage, hash))
                .collect();
            let _ = listed.graphics();
        });
        visited
    }

    #[test]
    fn seeded_index_reuses_startup_scan_and_matches_disk_read() {
        let dir = temp_dir("clean");
        let (c1, c2) = (b"first stored container".as_slice(), b"second stored container".as_slice());
        let (h1, h2) = (stored_short(c1), stored_short(c2));
        let unstored = stored_short(b"never stored");
        let a = body(&[(1, h1)], false);
        let b = body(&[(0, h2), (1, h1)], true);
        let c = body(&[(0, unstored)], false);
        let d = body(&[(0, h1)], false);
        std::fs::write(dir.join(FILE), file_of(TAG, &[&a, &b, &c, &d], None)).unwrap();
        std::fs::write(dir.join(SHADERS_FILE), file_of(SHADERS_TAG, &[c1, c2], None)).unwrap();
        std::fs::write(dir.join(QUADS_FILE), "q1\n\nq2\n").unwrap();
        std::fs::write(dir.join(DRAWN_FILE), "d1 3\nd2\n").unwrap();

        let seed = Mutex::new(None);
        assert_eq!(scan_like_listed(&dir, &seed), 4);

        let (seeded, hits) = Disk::read_with_seed(&dir, Some(&seed)).unwrap();
        assert_eq!(hits, SeedHits { list: true, shaders: true });
        assert!(seed.lock().unwrap().is_none(), "seed consumed on first Disk load");

        let fresh = Disk::read(&dir).unwrap();
        assert_eq!(seeded, fresh);
        assert_eq!(seeded.keys.len(), 4);
        assert_eq!(seeded.shaders.len(), 2);
        assert_eq!(seeded.quads.len(), 2);
        assert_eq!(seeded.drawn.len(), 2);

        // Missing files also seed cleanly without errors.
        let empty_dir = temp_dir("empty");
        let empty_seed = Mutex::new(None);
        assert_eq!(scan_like_listed(&empty_dir, &empty_seed), 0);
        let (empty_seeded, empty_hits) = Disk::read_with_seed(&empty_dir, Some(&empty_seed)).unwrap();
        assert_eq!(empty_hits, SeedHits { list: true, shaders: true });
        assert_eq!(empty_seeded, Disk::read(&empty_dir).unwrap());
        assert_eq!((empty_seeded.whole, empty_seeded.shaders_whole), (0, 0));

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty_dir);
    }

    #[test]
    fn torn_files_do_not_trust_seed_and_reread_on_first_save() {
        let dir = temp_dir("torn");
        let c1 = b"stored container before torn tail".as_slice();
        let h1 = stored_short(c1);
        let a = body(&[(1, h1)], false);
        std::fs::write(dir.join(FILE), file_of(TAG, &[&a], Some((64, &[1, 2, 3])))).unwrap();
        std::fs::write(
            dir.join(SHADERS_FILE),
            file_of(SHADERS_TAG, &[c1], Some((100, &[9, 9, 9]))),
        )
        .unwrap();

        let seed = Mutex::new(None);
        assert_eq!(scan_like_listed(&dir, &seed), 1);

        let (disk, hits) = Disk::read_with_seed(&dir, Some(&seed)).unwrap();
        assert_eq!(hits, SeedHits { list: false, shaders: false });
        assert_eq!(disk, Disk::read(&dir).unwrap());
        assert_eq!(disk.keys.len(), 1);
        assert_eq!(disk.shaders.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_save_keeps_records_appended_since_seed() {
        let (ours, theirs, mine) = (
            body(&[(1, 1)], false),
            body(&[(1, 2)], false),
            body(&[(1, 3)], false),
        );
        let noted_mine = || {
            Mutex::new(Some(Noted {
                fresh: vec![("mine".to_owned(), mine.clone())],
                ..Noted::default()
            }))
        };
        for grown in [false, true] {
            let dir = temp_dir(if grown { "grown" } else { "unchanged" });
            std::fs::write(dir.join(FILE), file_of(TAG, &[&ours], None)).unwrap();
            let seed = Mutex::new(None);
            assert_eq!(scan_like_listed(&dir, &seed), 1);

            let before: &[&[u8]] = if grown {
                std::fs::write(dir.join(FILE), file_of(TAG, &[&ours, &theirs], None)).unwrap();
                &[&ours, &theirs]
            } else {
                &[&ours]
            };

            let mut disk = None;
            assert!(
                matches!(
                    save_to_with_seed(&dir, &mut disk, &noted_mine(), Some(&seed), append_shaders),
                    Some(Ok((1, _)))
                ),
                "grown={grown}"
            );
            let after: Vec<&[u8]> = before.iter().copied().chain([mine.as_slice()]).collect();
            assert_eq!(
                std::fs::read(dir.join(FILE)).unwrap(),
                file_of(TAG, &after, None),
                "grown={grown}"
            );
            assert_eq!(disk.unwrap().keys.len(), after.len(), "grown={grown}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn first_save_rereads_when_shaders_file_is_replaced_with_same_length_contents() {
        let a = super::super::shader("pixel", b"stored shader container A");
        let b = super::super::shader("pixel", b"stored shader container B");
        assert_eq!(a.container.len(), b.container.len());
        assert_ne!(a.hash, b.hash);

        for mode in ["renamed", "in-place-same-mtime"] {
            let dir = temp_dir(&format!("replaced-{mode}"));
            let path = dir.join(SHADERS_FILE);
            let seeded_bytes = file_of(SHADERS_TAG, &[&a.container], None);
            std::fs::write(&path, &seeded_bytes).unwrap();

            let seed = Mutex::new(None);
            assert_eq!(scan_like_listed(&dir, &seed), 0);

            let replaced = file_of(SHADERS_TAG, &[&b.container], None);
            assert_eq!(replaced.len(), seeded_bytes.len());
            match mode {
                "renamed" => {
                    let staged = dir.join("staged.bin");
                    std::fs::write(&staged, &replaced).unwrap();
                    std::fs::rename(&staged, &path).unwrap();
                }
                "in-place-same-mtime" => {
                    let then = std::fs::metadata(&path).unwrap().modified().unwrap();
                    let mut file = OpenOptions::new().write(true).truncate(true).open(&path).unwrap();
                    file.write_all(&replaced).unwrap();
                    file.set_modified(then).unwrap();
                }
                _ => unreachable!(),
            }

            let noted = Mutex::new(Some(Noted::default()));
            let mut record = Record::new(false);
            record.shader(&a);
            let key = super::super::make::ls::key_of(
                std::iter::once((a.stage, a.hash.as_str())),
                None,
            );
            noted
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .note(&key, &record, std::slice::from_ref(&a));
            let mut disk = None;
            assert!(
                matches!(
                    save_to_with_seed(&dir, &mut disk, &noted, Some(&seed), append_shaders),
                    Some(Ok((1, 1)))
                ),
                "mode={mode}"
            );

            let mut stored = Vec::new();
            visit_shaders(&std::fs::read(&path).unwrap(), |_, body| {
                stored.push(body.to_vec());
            });
            assert_eq!(
                stored,
                [b.container.clone(), a.container.clone()],
                "mode={mode}: A must be appended after same-length replacement"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn unreadable_catalog_file_seeds_nothing_and_surfaces_error_on_save() {
        let dir = temp_dir("unreadable");
        std::fs::create_dir_all(dir.join(FILE)).unwrap();
        let seed = Mutex::new(None);
        assert_eq!(scan_like_listed(&dir, &seed), 0);
        assert!(Disk::read_with_seed(&dir, Some(&seed)).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
