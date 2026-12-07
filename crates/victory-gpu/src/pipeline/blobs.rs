//! Compiled host pipelines kept on disk, one cached blob each.
//!
//! Each host pipeline's own cache, `GetCachedBlob`, is kept in a file of
//! its own, named by a hash of all that its host description holds
//! ([`name`]: kind, root signature, the translated shaders' code, which
//! changes when a translation does, the graphics state, and the primed
//! static sampler places from `samplers::prime`), and handed back at
//! creation as `D3D12_CACHED_PIPELINE_STATE`. A pipeline is written once,
//! when it is made, and nothing written is written again.
//!
//! The host's pipeline library, which this replaces when
//! `VICTORY_LS_PIPELINES=1`, is written whole at every save: 5.35 GB with
//! the pipelines of earlier translations in it, over 79 s under Proton, and
//! a run that ended before a save did lost all it had compiled (two runs
//! compiled the same 2,500 one after the other).
//!
//! - An entry's name is split into its first two hex digits and the rest.
//!   Native Windows uses a directory scoped to the adapter, driver version,
//!   and PIX capture mode (`blobs-windows-v1-<adapter>-<driver>-<mode>`),
//!   or keeps blobs in process if that identity is unavailable.
//!   Each file has a header of ours (a tag, the blob's length and a hash
//!   of it), then the host's blob. A file that is short, of another tag or
//!   whose hash does not match is counted as damaged and taken as absent.
//! - Entries are written once, by one writer thread below normal priority
//!   fed by a channel, to a temporary name and renamed when complete: a
//!   file under an entry's name is always whole. The one lock shared with
//!   creation is the map of blobs still queued, held for a lookup, an
//!   insert or a removal and never over a disk call. What the queue holds
//!   when the process is killed is lost and compiled again by the next run.
//! - The host refuses a blob of another adapter, driver or vkd3d-proton
//!   build (`D3D12_ERROR_ADAPTER_NOT_FOUND`, `D3D12_ERROR_DRIVER_VERSION_MISMATCH`,
//!   also for a blob it finds damaged) or of another description
//!   (`E_INVALIDARG`). The pipeline is then created without it, the code
//!   counted, and the entry replaced.
//! - **NVIDIA static-sampler safety**: NVIDIA drivers embed process-local
//!   static-sampler table indices inside `GetCachedBlob` / `CachedPSO` just as
//!   in `ID3D12PipelineLibrary`. Therefore [`name`] includes the primed
//!   places from `samplers::prime` (`library::with_static_sampler_places`),
//!   and [`pipeline`] NEVER loads, passes over, or stores a blob when
//!   `library::skip_cache_for_static_samplers()` is true (unprimed samplers).
//! - **Compiler memory guard**: every fresh compilation (`create(None)`)
//!   acquires a `crate::compilemem::begin(name)` permit so mass pre-creation
//!   cannot OOM on 16–32 GB systems.
//! - **Stale translator cleanup**: only when explicitly opted in via
//!   `VICTORY_DROP_STALE_BLOBS=1` (default OFF; legacy
//!   `VICTORY_DROP_STALE_LIBRARY=1` never wipes content-addressed S12 blobs),
//!   a translator stamp mismatch in `blobs.translator` clears ONLY `blobs/`
//!   while preserving `created-pipelines.bin`, `created-shaders.bin`,
//!   `drawn-pipelines.txt`, `dispatched-pipelines.txt`, and `quad-pipelines.txt`.
//! - The list of the title's creations (`created`) is appended to by the
//!   writer (at most every 20 s, from the sweep), and at the end.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

/// Sidecar recording the shader translation hash that populated `blobs/`
/// (`VICTORY_DROP_STALE_BLOBS=1`).
const BLOBS_TRANSLATOR_FILE: &str = "blobs.translator";

/// The cache's folder for pipelines: the entries in `blobs/` under it, the
/// lists of the title's creations (`super::created`) beside them.
static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Keeps compiled pipelines and the lists of the title's creations in
/// `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder they are kept in, if any.
pub(crate) fn dir() -> Option<&'static PathBuf> {
    DIR.get()
}

/// Writes `bytes` to `path` via a sibling `.tmp` file + rename.
fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(path);
            let res = std::fs::rename(&tmp, path);
            if res.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            res
        }
    }
}

/// When `drop_stale` (`VICTORY_DROP_STALE_BLOBS=1`) is true, checks
/// `dir/blobs.translator` against `current_stamp` and clears ONLY `blobs_dir`
/// on mismatch (leaving `created-pipelines.bin`, `created-shaders.bin`,
/// `drawn-pipelines.txt`, `dispatched-pipelines.txt`, and `quad-pipelines.txt`
/// untouched). Returns `true` if stale blobs were removed.
fn drop_stale_blobs_with(
    dir: &Path,
    blobs_dir: &Path,
    drop_stale: bool,
    current_stamp: &str,
) -> bool {
    if !drop_stale {
        return false;
    }
    let stamp_path = dir.join(BLOBS_TRANSLATOR_FILE);
    let saved_stamp = std::fs::read_to_string(&stamp_path).ok();
    let stale = blobs_dir.exists()
        && saved_stamp.as_deref().map(str::trim) != Some(current_stamp.trim());
    if stale {
        let removed = std::fs::remove_dir_all(blobs_dir);
        let _ = write_atomically(&stamp_path, current_stamp.as_bytes());
        tracing::info!(
            path = %blobs_dir.display(),
            removed = removed.is_ok(),
            "stale pipeline blobs discarded; keeping created-pipelines lists (VICTORY_DROP_STALE_BLOBS=1)"
        );
        return true;
    }
    if saved_stamp.is_none() {
        let _ = write_atomically(&stamp_path, current_stamp.as_bytes());
    }
    false
}

/// The persistent properties of the device used to create native blobs.
#[derive(Clone, Copy)]
pub(crate) struct WindowsIdentity {
    pub(crate) adapter: [u8; 32],
    pub(crate) driver: u64,
    pub(crate) pix: bool,
}

static WINDOWS_IDENTITY: OnceLock<Option<WindowsIdentity>> = OnceLock::new();

/// Called once the native device and its capture mode have been selected.
#[allow(dead_code)]
pub(crate) fn set_windows_identity(identity: Option<WindowsIdentity>) {
    let _ = WINDOWS_IDENTITY.set(identity);
}

/// Detects the current Windows adapter, driver package version, and PIX
/// capture mode lazily from the live `Host` device if `set_windows_identity`
/// was not already called.
fn detect_windows_identity() -> Option<WindowsIdentity> {
    if let Some(id) = WINDOWS_IDENTITY.get() {
        return *id;
    }
    let host = crate::host::host()?;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory2, DXGI_ADAPTER_FLAG_REMOTE, DXGI_ADAPTER_FLAG_SOFTWARE,
        DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter3, IDXGIDevice, IDXGIFactory4,
    };
    use windows::core::Interface;
    // SAFETY: live D3D12 device and DXGI factory / adapter calls.
    let (desc, driver) = unsafe {
        let luid = host.device.GetAdapterLuid();
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(luid).ok()?;
        let desc = adapter.GetDesc1().ok()?;
        let driver = adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok()? as u64;
        (desc, driver)
    };
    if desc.Flags & (DXGI_ADAPTER_FLAG_SOFTWARE.0 | DXGI_ADAPTER_FLAG_REMOTE.0) as u32 != 0
        || desc.VendorId == 0
        || desc.DeviceId == 0
        || driver == 0
    {
        return None;
    }
    let pix = unsafe {
        let wide: Vec<u16> = "WinPixGpuCapturer.dll\0".encode_utf16().collect();
        !windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(wide.as_ptr()).is_null()
    };
    let mut hash = blake3::Hasher::new();
    for id in [desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision] {
        hash.update(&id.to_le_bytes());
    }
    let end = desc
        .Description
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(desc.Description.len());
    for &unit in &desc.Description[..end] {
        let unit = u8::try_from(unit).map_or(unit, |ascii| u16::from(ascii.to_ascii_lowercase()));
        hash.update(&unit.to_le_bytes());
    }
    let identity = Some(WindowsIdentity {
        adapter: *hash.finalize().as_bytes(),
        driver,
        pix,
    });
    let _ = WINDOWS_IDENTITY.set(identity);
    identity
}

#[allow(dead_code)]
enum Scope<'a> {
    NativeWindows(Option<WindowsIdentity>),
    Wine { pix: bool, vkd3d: Option<&'a str> },
}

type Pending = Mutex<HashMap<String, Arc<[u8]>>>;
type KnownOnDisk = RwLock<HashSet<String>>;

/// Scans the `00`..`ff` hex subdirectories under `dir` once via `read_dir` and
/// returns every valid-length (`> HEADER`) blob entry name.
///
/// On Windows, `DirEntry::metadata()` reads `WIN32_FIND_DATA` directly from
/// `FindNextFileW`, avoiding ~84k per-file NTFS `stat` syscalls at startup.
fn scan_existing_blobs(dir: &Path) -> HashSet<String> {
    let began = Instant::now();
    let mut known = HashSet::new();
    let Ok(subdirs) = std::fs::read_dir(dir) else {
        return known;
    };
    for sub in subdirs.flatten() {
        let Ok(ft) = sub.file_type() else { continue };
        if !ft.is_dir() {
            continue;
        }
        let sub_name = sub.file_name();
        let Some(prefix) = sub_name.to_str() else { continue };
        if prefix.len() != 2 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(sub.path()) else {
            continue;
        };
        for entry in files.flatten() {
            let file_name = entry.file_name();
            let Some(rest) = file_name.to_str() else { continue };
            // Skip writer staging files (`<rest>.<pid>.tmp`) and stray files.
            if rest.len() != 30 || !rest.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue;
            }
            if entry
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() > HEADER as u64)
            {
                let mut full = String::with_capacity(prefix.len() + rest.len());
                full.push_str(prefix);
                full.push_str(rest);
                full.make_ascii_lowercase();
                known.insert(full);
            }
        }
    }
    if !known.is_empty() {
        tracing::debug!(
            count = known.len(),
            ms = began.elapsed().as_millis() as u64,
            folder = %dir.display(),
            "pipeline blobs: indexed existing entries on disk"
        );
    }
    known
}

struct Store {
    entries: Option<PathBuf>,
    /// Entries awaiting the writer, or retained for this process when the
    /// native device's identity could not be established.
    pending: Arc<Pending>,
    /// Valid-length (`> HEADER`) entries known to exist on disk, indexed once
    /// at startup and kept updated by the writer and `read`.
    known_on_disk: Arc<KnownOnDisk>,
}

impl Store {
    fn entries_dir(root: &Path, scope: Scope<'_>) -> Option<PathBuf> {
        match scope {
            Scope::NativeWindows(Some(identity)) => {
                let adapter = blake3::Hash::from_bytes(identity.adapter);
                let mode = if identity.pix { "pix" } else { "plain" };
                Some(root.join(format!(
                    "blobs-windows-v1-{adapter}-{:016x}-{mode}",
                    identity.driver
                )))
            }
            Scope::NativeWindows(None) => None,
            Scope::Wine { pix: true, .. } => Some(root.join("blobs-pix")),
            Scope::Wine {
                pix: false,
                vkd3d: Some(host),
            } => Some(root.join(format!("blobs-{host}"))),
            Scope::Wine {
                pix: false,
                vkd3d: None,
            } => Some(root.join("blobs")),
        }
    }

    fn from_entries(entries: Option<PathBuf>) -> Self {
        let known_on_disk = Arc::new(RwLock::new(
            entries
                .as_deref()
                .filter(|dir| dir.exists())
                .map(scan_existing_blobs)
                .unwrap_or_default(),
        ));
        Self {
            entries,
            pending: Arc::default(),
            known_on_disk,
        }
    }

    fn new(root: &Path, scope: Scope<'_>) -> Self {
        Self::from_entries(Self::entries_dir(root, scope))
    }

    fn on_disk(&self, name: &str) -> bool {
        if self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(name)
        {
            return true;
        }
        self.known_on_disk
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(name)
    }

    fn forget_on_disk(&self, name: &str) {
        if self
            .known_on_disk
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(name)
        {
            self.known_on_disk
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(name);
        }
    }
}

/// Whether compiled pipelines are kept on disk and loaded from there
/// (`VICTORY_LS_PIPELINE_BLOBS=0` turns that off). Off, every pipeline is made
/// without a blob and none is kept, while the lists of the title's creations
/// are still read and written.
fn blobs_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = blobs_switch(std::env::var("VICTORY_LS_PIPELINE_BLOBS").ok().as_deref());
        if !on {
            tracing::info!(
                "pipeline blobs: off (VICTORY_LS_PIPELINE_BLOBS=0), every pipeline is made anew"
            );
        }
        on
    })
}

/// `VICTORY_LS_PIPELINE_BLOBS`: `0` or `off` turns the blobs off; unset or any
/// other value keeps them.
fn blobs_switch(value: Option<&str>) -> bool {
    !value
        .map(str::trim)
        .is_some_and(|v| v == "0" || v.eq_ignore_ascii_case("off"))
}

/// Explicit opt-in (`VICTORY_DROP_STALE_BLOBS=1`, default OFF) to discard
/// `blobs/` on a translator-stamp mismatch. Legacy `VICTORY_DROP_STALE_LIBRARY=1`
/// NEVER wipes content-addressed S12 blobs.
fn drop_stale_blobs_switch(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

fn drop_stale_blobs_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        drop_stale_blobs_switch(std::env::var("VICTORY_DROP_STALE_BLOBS").ok().as_deref())
    })
}

/// Whether startup should discard `blobs/` on a translator-stamp mismatch.
/// Gated strictly on explicit `VICTORY_DROP_STALE_BLOBS=1` (default OFF) and
/// never active when `hw_rt_requested` (`VICTORY_HW_RT=1`): S12 blobs are
/// content-addressed by exact translated DXIL + PSO state, so valid blobs
/// coexist across compatible builds and RT toggles without wiping them.
fn should_drop_stale_blobs(drop_stale_blobs: bool, hw_rt_requested: bool) -> bool {
    drop_stale_blobs && !hw_rt_requested
}

fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Store> = OnceLock::new();
    let dir = DIR.get()?;
    if !blobs_on() {
        return None;
    }
    Some(STORE.get_or_init(|| {
        let identity = detect_windows_identity();
        let entries = Store::entries_dir(dir, Scope::NativeWindows(identity));
        if let Some(entries_dir) = &entries {
            if should_drop_stale_blobs(drop_stale_blobs_requested(), crate::hwrt::requested()) {
                let stamp = super::library::current_translator_stamp();
                drop_stale_blobs_with(dir, entries_dir, true, &stamp);
            }
            tracing::debug!(folder = %entries_dir.display(), "pipeline blobs: scoped entries");
        } else {
            tracing::warn!(
                "pipeline blobs: the native adapter or driver identity is unavailable, blobs are kept in this process"
            );
        }
        Store::from_entries(entries)
    }))
}

/// Appends the title's creations the list on disk lacks
/// (`super::created::save`), and says so.
pub(crate) fn save_created() {
    match super::created::save() {
        Some(Ok((new, listed))) if new > 0 => {
            tracing::debug!(new, listed, "pipeline creations: listed for the next start")
        }
        Some(Err(e)) => {
            tracing::warn!(error = %e, "pipeline creations: the list for the next start is not saved")
        }
        _ => {}
    }
}

/// Host pipelines made, and created from their blobs, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);

/// The pipeline creations running now: thread, what (load, make), the
/// pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// Names the pipeline this thread makes next: its shaders.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// The pipeline this thread is making ([`label`]).
fn label_now() -> String {
    LABEL.with(|l| l.borrow().clone())
}

/// A creation of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the pipeline creations
/// running at that moment.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipelines: ");
    let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    if calls.is_empty() {
        text.push_str("no creation running");
    }
    for (i, (thread, what, name, since)) in calls.iter().enumerate() {
        let _ = write!(
            text,
            "{}{what} of {name} running for {:.1} ms on thread {thread}",
            if i == 0 { "" } else { ", " },
            now.saturating_sub(*since) as f64 / 1000.0
        );
    }
    text
}

/// A pipeline's name on disk: the hash of what its host description holds,
/// including any primed NVIDIA static-sampler table places active on this
/// thread (`library::with_static_samplers`).
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let mut h = blake3::Hasher::new();
    for part in [kind.as_bytes(), root]
        .into_iter()
        .chain(code.iter().copied())
        .chain([state.as_bytes()])
    {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    // NVIDIA static-sampler safety: mix primed sampler table places into the
    // blob key so a different sampler prime order never loads a stale blob.
    super::library::with_static_sampler_places(|p| {
        if !p.is_empty() {
            h.update(&(p.len() as u64).to_le_bytes());
            h.update(p.as_bytes());
        }
    });
    h.finalize().to_hex()[..32].to_owned()
}

/// The entry's file for the pipeline named `name` ([`name`], 32 hex
/// digits).
fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the blob's length (u64, little-endian) and
/// the first 16 bytes of its blake3 hash; the blob follows.
const TAG: &[u8; 8] = b"VICBLOB1";
const HEADER: usize = 8 + 8 + 16;

fn header(blob: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(blob.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(blob).as_bytes()[..16]);
    header
}

/// Decodes and validates a blob file's bytes (header tag, non-empty length,
/// and 16-byte blake3 digest).
fn parse_entry_bytes(bytes: &[u8]) -> Found {
    let whole = bytes.len() > HEADER
        && &bytes[..8] == TAG
        && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default())
            == (bytes.len() - HEADER) as u64
        && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16];
    if whole {
        Found::Blob(Arc::from(&bytes[HEADER..]))
    } else {
        Found::Damaged
    }
}

thread_local! {
    /// This thread makes a pipeline only for its blob ([`unless_on_disk`]),
    /// and whether [`pipeline`] passed one over because it had one.
    static WARMING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// `make`'s result and whether it was passed over: with `warming`, a
/// graphics or mesh pipeline [`pipeline`] is asked for on this thread
/// meanwhile is not created if its entry is on disk or queued for the
/// writer ([`Store::on_disk`]); `make` then sees the creation fail, and says
/// nothing of it ([`passed_over`]). For a pipeline made at the menu for
/// its blob alone (`super::make::ls`): at a start after the first, every one.
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    WARMING.set((warming, false));
    let made = make();
    let (_, passed) = WARMING.replace((false, false));
    (made, passed)
}

/// Whether [`pipeline`] passed over the creation it was last asked for on
/// this thread ([`unless_on_disk`]): not a failure, and not to be tried
/// another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().1
}

/// What [`read`] found for a pipeline.
#[derive(Debug)]
enum Found {
    /// The host's blob.
    Blob(Arc<[u8]>),
    /// No entry.
    Absent,
    /// An entry that is short, of another tag or whose hash does not match.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, or on disk.
fn read(store: &Store, name: &str) -> Found {
    if let Some(blob) = store
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(name)
    {
        return Found::Blob(blob.clone());
    }
    let Some(dir) = &store.entries else {
        return Found::Absent;
    };
    let began = Instant::now();
    let bytes = std::fs::read(path_of(dir, name));
    let found = match bytes {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Absent,
        Err(_) => Found::Damaged,
        Ok(bytes) => parse_entry_bytes(&bytes),
    };
    COUNTS.read.add(began.elapsed());
    if !matches!(found, Found::Blob(_)) {
        store.forget_on_disk(name);
    }
    found
}

/// A time measured many times: how many, the total and the longest, in
/// microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

/// The kinds of pipeline [`pipeline`] is given.
const KINDS: [&str; 3] = ["compute", "graphics", "mesh"];

struct Counts {
    /// Pipelines whose entry was not on disk, was damaged, or was refused
    /// by the host (and created without it).
    absent: AtomicU64,
    damaged: AtomicU64,
    /// Entries written, and their bytes (header included); writes that
    /// failed; `GetCachedBlob` calls that failed; pipelines skipped from blob
    /// caching due to unprimed static samplers.
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    blob_failed: AtomicU64,
    unprimed_skipped: AtomicU64,
    /// Entries in the writer's queue now, and the most at once.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    write: Timed,
    get_blob: Timed,
    read: Timed,
    /// Creation by kind ([`KINDS`]): with a blob (accepted), and without.
    with_blob: [Timed; 3],
    without: [Timed; 3],
    /// The bytes of the blobs pipelines were created with, by kind: what a
    /// pipeline kept alive holds on the host's side is about its blob.
    blob_bytes: [AtomicU64; 3],
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    blob_failed: AtomicU64::new(0),
    unprimed_skipped: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    write: Timed::new(),
    get_blob: Timed::new(),
    read: Timed::new(),
    with_blob: [const { Timed::new() }; 3],
    without: [const { Timed::new() }; 3],
    blob_bytes: [const { AtomicU64::new(0) }; 3],
};

/// Blobs the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Pipelines not created because their entry was there ([`unless_on_disk`]).
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

/// Pure gate used by [`pipeline`]: returns `true` when the blob disk cache
/// MUST be bypassed because the current pipeline has unprimed NVIDIA static
/// samplers (`samplers::primed_places` returned `None`).
#[inline]
pub(crate) fn should_skip_blob_cache() -> bool {
    super::library::skip_cache_for_static_samplers()
}

/// The pipeline named `name`, of `kind`: by `create` with its cached blob
/// if there is one, else (or if the host refuses it) by `create(None)`,
/// its blob then queued for the writer. Returned at once in every case.
///
/// When [`should_skip_blob_cache()`] is true (unprimed static samplers),
/// NEVER loads, passes over, or stores a cached blob — compiles directly
/// under `crate::compilemem::begin(name)`.
pub(crate) fn pipeline(
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    pipeline_in(store(), name, kind, create, cached_blob)
}

fn pipeline_in<T>(
    store: Option<&Store>,
    name: &str,
    kind: &str,
    create: impl Fn(Option<&[u8]>) -> windows::core::Result<T>,
    cached_blob: impl FnOnce(&T) -> windows::core::Result<Arc<[u8]>>,
) -> windows::core::Result<T> {
    let kind_idx = KINDS.iter().position(|&k| k == kind).unwrap_or(KINDS.len() - 1);
    if should_skip_blob_cache() {
        COUNTS.unprimed_skipped.fetch_add(1, Relaxed);
        let Some(_permit) = crate::compilemem::begin(name) else {
            return Err(crate::memguard::refusal());
        };
        let created = Instant::now();
        let pso = {
            let _call = call("make", name);
            create(None)?
        };
        COUNTS.without[kind_idx].add(created.elapsed());
        MADE.fetch_add(1, Relaxed);
        return Ok(pso);
    }
    if WARMING.get().0 && kind != "compute" && store.is_some_and(|store| store.on_disk(name)) {
        WARMING.set((true, true));
        PASSED_OVER.fetch_add(1, Relaxed);
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    let began = Instant::now();
    let (found, replace) = match store.map_or(Found::Absent, |store| read(store, name)) {
        Found::Blob(blob) => {
            let created = Instant::now();
            let made = {
                let _call = call("load", name);
                create(Some(&blob))
            };
            match made {
                Ok(pso) => {
                    COUNTS.with_blob[kind_idx].add(created.elapsed());
                    COUNTS.blob_bytes[kind_idx].fetch_add(blob.len() as u64, Relaxed);
                    LOADED.fetch_add(1, Relaxed);
                    crate::host::trail(|| {
                        format!(
                            "pipeline blobs: created {} from its blob in {:.1} ms",
                            label_now(),
                            began.elapsed().as_secs_f64() * 1e3
                        )
                    });
                    return Ok(pso);
                }
                Err(e) => {
                    if let Some(store) = store {
                        store.forget_on_disk(name);
                    }
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::debug!(
                            error = %e,
                            "pipeline blobs: the host refused a cached blob (another driver, adapter or vkd3d-proton \
                             build, or a damaged blob), the pipeline is made without it and its entry replaced; the \
                             counts line has them by code"
                        );
                    }
                    (format!("its blob refused: {e}"), true)
                }
            }
        }
        Found::Absent => {
            COUNTS.absent.fetch_add(1, Relaxed);
            ("no blob".to_owned(), false)
        }
        Found::Damaged => {
            COUNTS.damaged.fetch_add(1, Relaxed);
            ("its blob damaged".to_owned(), true)
        }
    };
    let created = Instant::now();
    let pso = {
        let Some(_permit) = crate::compilemem::begin(name) else {
            return Err(crate::memguard::refusal());
        };
        let _call = call("make", name);
        create(None)?
    };
    COUNTS.without[kind_idx].add(created.elapsed());
    MADE.fetch_add(1, Relaxed);
    crate::host::trail(|| {
        format!(
            "pipeline blobs: made {} in {:.1} ms ({found})",
            label_now(),
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    let Some(store) = store else {
        return Ok(pso);
    };
    let asked = Instant::now();
    let blob = cached_blob(&pso);
    COUNTS.get_blob.add(asked.elapsed());
    match blob {
        Ok(blob) if !blob.is_empty() => keep(store, name, blob, replace),
        Ok(_) => {
            COUNTS.blob_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.blob_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    error = %e,
                    "pipeline blobs: the host gave none for a pipeline, it is compiled again by the next run"
                );
            }
        }
    }
    Ok(pso)
}

fn cached_blob(pso: &ID3D12PipelineState) -> windows::core::Result<Arc<[u8]>> {
    // SAFETY: a live pipeline; the blob is copied out before it is let go.
    let blob = unsafe { pso.GetCachedBlob()? };
    // SAFETY: valid ID3DBlob returned by GetCachedBlob.
    let size = unsafe { blob.GetBufferSize() };
    if size == 0 {
        return Ok(Arc::from([]));
    }
    // SAFETY: the nonempty blob owns these bytes until it is released.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), size) };
    Ok(Arc::from(bytes))
}

/// What the writer is given.
enum Job {
    /// An entry: written unless one is there already, or over it
    /// (`replace`: the one there was refused or damaged).
    Entry {
        dir: PathBuf,
        pending: Arc<Pending>,
        known_on_disk: Arc<KnownOnDisk>,
        name: String,
        blob: Arc<[u8]>,
        replace: bool,
    },
    /// The list of the title's creations, and the counts' line after it.
    Created,
}

/// Publishes the blob for this process and, when scoped, for later runs.
fn keep(store: &Store, name: &str, blob: Arc<[u8]>, replace: bool) {
    let mut pending = store.pending.lock().unwrap_or_else(|e| e.into_inner());
    pending.insert(name.to_owned(), blob.clone());
    let Some(dir) = &store.entries else { return };
    COUNTS
        .queue_peak
        .fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    if !send(Job::Entry {
        dir: dir.clone(),
        pending: store.pending.clone(),
        known_on_disk: store.known_on_disk.clone(),
        name: name.to_owned(),
        blob,
        replace,
    }) {
        pending.remove(name);
        COUNTS.queue.fetch_sub(1, Relaxed);
    }
}

/// The entries given to the writer and not written yet.
pub(crate) fn queued_writes() -> u64 {
    COUNTS.queue.load(Relaxed)
}

/// Removes a completed job's blob if a later job has not replaced it.
fn forget(pending: &Pending, name: &str, blob: &Arc<[u8]>) {
    let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
    if pending.get(name).is_some_and(|entry| Arc::ptr_eq(entry, blob)) {
        pending.remove(name);
    }
    COUNTS.queue.fetch_sub(1, Relaxed);
}

/// Sends `job` to the writer, started on first use; whether it went.
fn send(job: Job) -> bool {
    static WRITER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (sender, jobs) = channel::<Job>();
        let spawned = std::thread::Builder::new()
            .name("victory-pipeline-blobs".into())
            .spawn(move || {
                // Below the title's threads and ours that it waits for.
                // SAFETY: a plain call on our own thread.
                unsafe {
                    use windows::Win32::System::Threading::*;
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                for job in jobs {
                    match job {
                        Job::Entry {
                            dir,
                            pending,
                            known_on_disk,
                            name,
                            blob,
                            replace,
                        } => {
                            let published = write(&dir, &name, &blob, replace);
                            {
                                let mut known = known_on_disk
                                    .write()
                                    .unwrap_or_else(|e| e.into_inner());
                                if published {
                                    known.insert(name.clone());
                                } else if replace {
                                    known.remove(&name);
                                }
                            }
                            forget(&pending, &name, &blob);
                        }
                        Job::Created => {
                            save_created();
                            say("a save of the list");
                        }
                    }
                }
            });
        match spawned {
            Ok(_) => Some(Mutex::new(sender)),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "pipeline blobs: no thread to write them, pipelines are not kept"
                );
                None
            }
        }
    });
    writer
        .as_ref()
        .is_some_and(|sender| sender.lock().unwrap_or_else(|e| e.into_inner()).send(job).is_ok())
}

/// Writes the entry named `name` (the writer's thread): to a temporary
/// name beside it, renamed over it when whole. Returns `true` if a valid-length
/// file is present on disk after the operation.
fn write(dir: &Path, name: &str, blob: &[u8], replace: bool) -> bool {
    let path = path_of(dir, name);
    if !replace && path.is_file() {
        return std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() > HEADER as u64);
    }
    let began = Instant::now();
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&header(blob))?;
            file.write_all(blob)
        })
        .and_then(|()| {
            if replace && path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            std::fs::rename(&tmp, &path)
        });
    COUNTS.write.add(began.elapsed());
    match written {
        Ok(()) => {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS
                .written_bytes
                .fetch_add((HEADER + blob.len()) as u64, Relaxed);
            true
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(
                    error = %e,
                    path = %path.display(),
                    "pipeline blobs: an entry was not written"
                );
            }
            false
        }
    }
}

/// Called once a second by the host's sweep: at most
/// every 20 s, when the title created pipelines the list lacks or
/// entries were written since the last time, the writer appends to the
/// list and says the counts.
pub(crate) fn save_soon() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    static WRITTEN: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    if now < LAST.load(Relaxed) + 20_000 {
        return;
    }
    let written = COUNTS.written.load(Relaxed);
    if !super::created::waiting() && WRITTEN.load(Relaxed) == written {
        return;
    }
    LAST.store(now, Relaxed);
    WRITTEN.store(written, Relaxed);
    send(Job::Created);
}

/// At the end (`save_pipeline_cache`): waits up to 2 s for the
/// writer's queue to be written, then says the counts.
pub(crate) fn end() {
    let began = Instant::now();
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    say("the end");
}

/// The counts' line, said `at` a save of the list, the end, or the
/// diagnostics report.
fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused
            .iter()
            .map(|(code, n)| format!("{n} with {:#x}", *code as u32))
            .collect();
        if codes.is_empty() {
            "0".to_owned()
        } else {
            format!("{n} ({})", codes.join(", "))
        }
    };
    let by_kind = |timed: &[Timed; 3]| {
        KINDS
            .iter()
            .zip(timed)
            .map(|(kind, t)| format!("{kind} {}", t.text()))
            .collect::<Vec<_>>()
            .join("; ")
    };
    let blob_mb = KINDS
        .iter()
        .zip(&COUNTS.blob_bytes)
        .map(|(kind, b)| format!("{kind} {:.0}", b.load(Relaxed) as f64 / 1e6))
        .collect::<Vec<_>>()
        .join("; ");
    let loaded: u64 = COUNTS.with_blob.iter().map(Timed::n).sum();
    let made: u64 = COUNTS.without.iter().map(Timed::n).sum();
    tracing::debug!(
        at,
        loaded_with_blob = loaded,
        made_without = made,
        no_entry = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        unprimed_static_samplers_skipped = COUNTS.unprimed_skipped.load(Relaxed),
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        no_blob_from_host = COUNTS.blob_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        writes = %COUNTS.write.text(),
        get_cached_blob = %COUNTS.get_blob.text(),
        reads = %COUNTS.read.text(),
        create_with_blob = %by_kind(&COUNTS.with_blob),
        create_without = %by_kind(&COUNTS.without),
        blob_mb = %blob_mb,
        "pipeline blobs since the start: pipelines created with their blob and made without one (no entry \
         on disk, a damaged entry, or a blob the host refused, by result code), entries written by the writer \
         thread and their MB, its queue now and at most, and the times: writes, GetCachedBlob, reads, creation \
         with a blob and without by kind, and the MB of the blobs created with by kind"
    );
}

/// The diagnostics report's line (`copystat`).
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    say("the diagnostics report");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob_header_roundtrip_and_damage_detection() {
        let payload = b"synthetic nvidia cached pso blob bytes 1234567890";
        let mut entry = Vec::with_capacity(HEADER + payload.len());
        entry.extend_from_slice(&header(payload));
        entry.extend_from_slice(payload);

        match parse_entry_bytes(&entry) {
            Found::Blob(got) => assert_eq!(&*got, payload),
            other => panic!("expected valid blob, got {other:?}"),
        }

        // Truncated header or payload -> Damaged
        assert!(matches!(parse_entry_bytes(&entry[..HEADER - 1]), Found::Damaged));
        assert!(matches!(parse_entry_bytes(&entry[..entry.len() - 1]), Found::Damaged));

        // Wrong tag -> Damaged
        let mut bad_tag = entry.clone();
        bad_tag[0] = b'X';
        assert!(matches!(parse_entry_bytes(&bad_tag), Found::Damaged));

        // Corrupted payload byte -> blake3 mismatch -> Damaged
        let mut bad_payload = entry.clone();
        bad_payload[HEADER] ^= 0xff;
        assert!(matches!(parse_entry_bytes(&bad_payload), Found::Damaged));
    }

    #[test]
    fn primed_places_key_distinguishes_blob_names() {
        // Guarded by primed static sampler places: different prime orders must
        // produce distinct blob names, and both must differ from no-samplers.
        let key = || name("graphics", b"root-bytes", &[b"vs", b"ps"], "state");
        let plain = key();
        let primed_a = {
            let _g = super::super::library::with_static_samplers(true, Some(&[0, 3, 7]));
            assert!(!should_skip_blob_cache());
            key()
        };
        let primed_b = {
            let _g = super::super::library::with_static_samplers(true, Some(&[1, 3, 7]));
            assert!(!should_skip_blob_cache());
            key()
        };
        assert_ne!(plain, primed_a);
        assert_ne!(primed_a, primed_b);
        assert_ne!(plain, primed_b);
        // After guards drop, thread-local state restores cleanly.
        assert_eq!(key(), plain);
        assert!(!should_skip_blob_cache());
    }

    #[test]
    fn unprimed_static_samplers_skip_blob_cache_and_never_pass_over() {
        // When static samplers are present but unprimed (`places = None`),
        // NVIDIA drivers bake process-local sampler indices into GetCachedBlob:
        // we MUST skip the blob cache and NEVER cache or pass over.
        assert!(!should_skip_blob_cache());
        {
            let _g = super::super::library::with_static_samplers(true, None);
            assert!(should_skip_blob_cache());
            let created_with_cached = std::cell::Cell::new(None);
            let (res, passed) = unless_on_disk(true, || {
                pipeline("0123456789abcdef0123456789abcdef", "graphics", |cached| {
                    created_with_cached.set(Some(cached.is_some()));
                    Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL))
                })
            });
            assert!(res.is_err());
            assert!(!passed, "unprimed static samplers must never be passed over by unless_on_disk");
            assert_eq!(
                created_with_cached.get(),
                Some(false),
                "unprimed static samplers must always call create(None), never create(Some(blob))"
            );
        }
        assert!(!should_skip_blob_cache());
    }

    #[test]
    fn drop_stale_blobs_clears_only_blobs_dir_and_keeps_created_lists() {
        let base = std::env::temp_dir().join(format!(
            "victory-blobs-stale-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let blobs_dir = base.join("blobs");
        let sub = blobs_dir.join("ab");
        std::fs::create_dir_all(&sub).unwrap();
        let blob_file = sub.join("cdef0123456789abcdef0123456789");
        std::fs::write(&blob_file, b"stale-blob").unwrap();
        let created_file = base.join(super::super::created::FILE);
        let drawn_file = base.join(super::super::created::DRAWN_FILE);
        std::fs::write(&created_file, b"VICPSOS1").unwrap();
        std::fs::write(&drawn_file, b"k1 1\n").unwrap();
        std::fs::write(base.join(BLOBS_TRANSLATOR_FILE), "old-stamp").unwrap();

        // Off: no-op
        assert!(!drop_stale_blobs_with(&base, &blobs_dir, false, "new-stamp"));
        assert!(blob_file.exists());

        // Matching stamp: no-op
        assert!(!drop_stale_blobs_with(&base, &blobs_dir, true, "old-stamp"));
        assert!(blob_file.exists());

        // Mismatched stamp: removes ONLY `blobs/`, preserves created & drawn lists.
        assert!(drop_stale_blobs_with(&base, &blobs_dir, true, "new-stamp"));
        assert!(!blobs_dir.exists());
        assert!(created_file.exists());
        assert!(drawn_file.exists());
        assert_eq!(
            std::fs::read_to_string(base.join(BLOBS_TRANSLATOR_FILE)).unwrap(),
            "new-stamp"
        );

        let _ = std::fs::remove_dir_all(&base);
        // Explicit opt-in switch (VICTORY_DROP_STALE_BLOBS=1) defaults OFF.
        assert!(!drop_stale_blobs_switch(None));
        assert!(!drop_stale_blobs_switch(Some("")));
        assert!(!drop_stale_blobs_switch(Some("0")));
        assert!(!drop_stale_blobs_switch(Some("true")));
        assert!(drop_stale_blobs_switch(Some("1")));
        assert!(drop_stale_blobs_switch(Some(" 1 ")));

        assert!(should_drop_stale_blobs(true, false));
        assert!(!should_drop_stale_blobs(false, false));
        assert!(
            !should_drop_stale_blobs(true, true),
            "VICTORY_HW_RT=1 must never wipe non-RT S12 blobs"
        );
    }

    #[test]
    fn blob_index_sees_preexisting_and_newly_written_ignores_truncated_and_drops_damaged() {
        const ID: WindowsIdentity = WindowsIdentity {
            adapter: [0x55; 32],
            driver: 42,
            pix: false,
        };
        const PREEXISTING: &str = "00112233445566778899aabbccddeeff";
        const TRUNC_EXACT: &str = "112233445566778899aabbccddeeff00";
        const TRUNC_SHORT: &str = "2233445566778899aabbccddeeff0011";
        const DAMAGED: &str = "33445566778899aabbccddeeff001122";
        const NEW_KEY: &str = "445566778899aabbccddeeff00112233";

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "victory-blobs-index-test-{}-{nonce}",
            std::process::id()
        ));
        let entries_dir = Store::entries_dir(&root, Scope::NativeWindows(Some(ID))).unwrap();

        let write_raw = |key: &str, bytes: &[u8]| {
            let p = path_of(&entries_dir, key);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
        };

        // 1. Pre-existing valid entry (len > HEADER)
        let payload = b"preexisting valid blob bytes";
        let mut valid_entry = Vec::with_capacity(HEADER + payload.len());
        valid_entry.extend_from_slice(&header(payload));
        valid_entry.extend_from_slice(payload);
        write_raw(PREEXISTING, &valid_entry);

        // 2. Truncated entries (len == HEADER and len < HEADER)
        write_raw(TRUNC_EXACT, &vec![0u8; HEADER]);
        write_raw(TRUNC_SHORT, b"short");

        // 3. Stray .tmp staging file (must be ignored by scan)
        let stray_tmp = path_of(&entries_dir, NEW_KEY).with_extension("9999.tmp");
        std::fs::create_dir_all(stray_tmp.parent().unwrap()).unwrap();
        std::fs::write(&stray_tmp, &valid_entry).unwrap();

        // 4. Damaged file with len > HEADER (indexed by size, dropped when read detects damage)
        write_raw(DAMAGED, &vec![0xAAu8; HEADER + 16]);

        let store = Store::new(&root, Scope::NativeWindows(Some(ID)));
        assert!(store.on_disk(PREEXISTING), "pre-existing valid blob must be indexed");
        assert!(!store.on_disk(TRUNC_EXACT), "file of exact HEADER length must be ignored");
        assert!(!store.on_disk(TRUNC_SHORT), "file shorter than HEADER must be ignored");
        assert!(!store.on_disk(NEW_KEY), "stray .tmp file must not be indexed as live blob");

        // Damaged entry is removed from known_on_disk once read() discovers corruption.
        assert!(store.on_disk(DAMAGED));
        assert!(matches!(read(&store, DAMAGED), Found::Damaged));
        assert!(!store.on_disk(DAMAGED), "damaged entry must be evicted from known_on_disk");

        // Missing file deleted externally is also evicted on read().
        std::fs::remove_file(path_of(&entries_dir, PREEXISTING)).unwrap();
        assert!(matches!(read(&store, PREEXISTING), Found::Absent));
        assert!(!store.on_disk(PREEXISTING), "missing entry must be evicted from known_on_disk");

        // Newly written blob is seen via pending first, then via known_on_disk after writer flushes.
        keep(&store, NEW_KEY, Arc::from(b"newly published blob".as_slice()), false);
        assert!(store.on_disk(NEW_KEY));
        let began = Instant::now();
        while !store.pending.lock().unwrap().is_empty() {
            assert!(began.elapsed() < Duration::from_secs(5), "writer did not flush in time");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(path_of(&entries_dir, NEW_KEY).is_file());
        assert!(
            store.on_disk(NEW_KEY),
            "newly written blob must remain indexed in known_on_disk after leaving pending"
        );
        assert!(store.known_on_disk.read().unwrap().contains(NEW_KEY));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn blobs_switch_honors_zero_and_off() {
        assert!(blobs_switch(None));
        assert!(blobs_switch(Some("")));
        assert!(blobs_switch(Some("1")));
        assert!(blobs_switch(Some("on")));
        assert!(!blobs_switch(Some("0")));
        assert!(!blobs_switch(Some(" 0 ")));
        assert!(!blobs_switch(Some("off")));
        assert!(!blobs_switch(Some("OFF")));
    }

    #[test]
    fn scoped_windows_store_isolates_adapter_driver_pix_and_falls_back_in_memory() {
        use std::cell::RefCell;
        use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};

        const PSO: &str = "0123456789abcdef0123456789abcdef";
        const ID_A: WindowsIdentity = WindowsIdentity {
            adapter: [0xA1; 32],
            driver: 10,
            pix: false,
        };
        const BLOB_A: &[u8] = b"driver blob made by A";
        const BLOB_B: &[u8] = b"driver blob made by B";

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "victory-blobs-scope-test-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let calls = RefCell::new(Vec::<&'static str>::new());
        let request = |store: &Store, own: &'static [u8], warmup: bool| -> bool {
            let (res, skipped) = unless_on_disk(warmup, || {
                pipeline_in(
                    Some(store),
                    PSO,
                    "graphics",
                    |cached| {
                        match cached {
                            Some(c) if c == own => calls.borrow_mut().push("accepted"),
                            Some(_) => {
                                calls.borrow_mut().push("rejected");
                                return Err(E_INVALIDARG.into());
                            }
                            None => calls.borrow_mut().push("compiled"),
                        }
                        Ok(Arc::<[u8]>::from(own))
                    },
                    |pso| Ok(pso.clone()),
                )
            });
            if skipped {
                assert_eq!(res.unwrap_err().code(), E_ABORT);
            } else {
                assert_eq!(&*res.unwrap(), own);
            }
            skipped
        };

        // Missing identity keeps blobs only in process memory.
        let mem = Store::new(&root, Scope::NativeWindows(None));
        assert!(mem.entries.is_none());
        assert!(!request(&mem, BLOB_A, true));
        assert!(request(&mem, BLOB_A, true));
        assert!(!request(&mem, BLOB_A, false));
        assert_eq!(calls.take(), vec!["compiled", "accepted"]);

        // Scoped driver A writes to disk; driver B is isolated and does not collide.
        let store_a = Store::new(&root, Scope::NativeWindows(Some(ID_A)));
        assert!(!request(&store_a, BLOB_A, true));
        assert_eq!(calls.take(), vec!["compiled"]);
        let path_a = path_of(store_a.entries.as_deref().unwrap(), PSO);
        let began = Instant::now();
        while !path_a.is_file() {
            assert!(began.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }

        let id_b = WindowsIdentity { driver: 20, ..ID_A };
        let store_b = Store::new(&root, Scope::NativeWindows(Some(id_b)));
        assert!(!store_b.on_disk(PSO));
        assert!(!request(&store_b, BLOB_B, true));
        assert_eq!(calls.take(), vec!["compiled"]);
        let path_b = path_of(store_b.entries.as_deref().unwrap(), PSO);
        let began = Instant::now();
        while !path_b.is_file() {
            assert!(began.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        }

        // Fresh Store handles with empty in-memory maps hit their respective scopes.
        let reopen_a = Store::new(&root, Scope::NativeWindows(Some(ID_A)));
        let reopen_b = Store::new(&root, Scope::NativeWindows(Some(id_b)));
        assert!(request(&reopen_a, BLOB_A, true));
        assert!(!request(&reopen_a, BLOB_A, false));
        assert_eq!(calls.take(), vec!["accepted"]);
        assert!(request(&reopen_b, BLOB_B, true));
        assert!(!request(&reopen_b, BLOB_B, false));
        assert_eq!(calls.take(), vec!["accepted"]);

        // Refused blob triggers recompile and replacement.
        assert!(!request(&reopen_a, BLOB_B, false));
        assert_eq!(calls.take(), vec!["rejected", "compiled"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
