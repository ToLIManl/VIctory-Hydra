//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! A request starts once it is submitted, not before: the title maps the
//! pages a batch is read into, and fills in their page lists, in its own
//! submit (`submit`).
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination (an address, or physical pages). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::{BTreeMap, HashMap, VecDeque};

#[path = "dstorage/destinations.rs"]
mod destinations;
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};

use victory_formats::bcpack::{self, Tables};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// `IDStorageFactoryX2`, the factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
/// `IDStorageFactoryX` and `IDStorageFactoryX1`, which older titles
/// ask for: their slots are the first ones of ours.
const FACTORY_X: Guid = Guid::new(
    0xfb3b_54ac,
    0xbf82,
    0x463a,
    [0xb7, 0x77, 0x73, 0x19, 0x58, 0x37, 0x86, 0x4d],
);
const FACTORY_X1: Guid = Guid::new(
    0xc74c_2a5b,
    0x1e43,
    0x46a5,
    [0xa2, 0x24, 0x91, 0x16, 0x35, 0x8e, 0x11, 0x18],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if [FACTORY, FACTORY_X, FACTORY_X1].contains(&iid) => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            no_interface(out)
        }
    }
}

/// `IUnknown`.
const IUNKNOWN: Guid = Guid::new(0, 0, 0, [0xc0, 0, 0, 0, 0, 0, 0, 0x46]);

/// A failed `QueryInterface`: `*out` null, as COM callers expect.
fn no_interface(out: Out) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null_mut()) };
    }
    E_NOINTERFACE
}

/// The factory's `QueryInterface`: itself for `IUnknown` and the factory's
/// id. (The ids of the factory's older levels are not public.)
extern "system" fn query_factory(this: Factory, iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY || iid == IUNKNOWN => put(out, this.cast_mut().cast()),
        _ => no_interface(out),
    }
}

/// `QueryInterface` of our other objects: itself, with a reference, for
/// `IUnknown`. (Their interface ids are not public.)
extern "system" fn query_instance<T>(this: *const Instance<T>, iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: as above.
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == IUNKNOWN => {
            add_ref_instance(this);
            put(out, this.cast_mut().cast())
        }
        _ => no_interface(out),
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    let kept = name.clone();
    tracing::info!(path = name, iid = iid_text(iid), "dstorage: file opened");
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let files = Files::new(file, Io::chosen(), &kept);
    let path = kept.encode_utf16().collect();
    let file = File { files, path, name: kept.clone() };
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), file);
    if stream_log::on() {
        stream_log::line(format_args!("F\t{:x}\t{kept}", file as usize));
    }
    WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner()).push((file as usize, kept));
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::info!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let written = (0..capacity).map(|_| AtomicU64::new(0)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries, written },
    );
    put(out, array)
}

/// `DSTORAGE_QUEUE_DESC1`: source type, capacity, priority, name, options.
/// `DSTORAGE_QUEUE_DESC` (2020, `CreateQueue`) is the same without
/// `options`.
#[repr(C)]
#[derive(Clone, Copy)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    /// `DSTORAGE_QUEUE_OPTIONS`.
    options: u64,
}

/// `DSTORAGE_QUEUE_OPTIONS::AutoSubmitDisabled`: the queue never submits
/// itself once half full; the title submits it (ours sets this).
const AUTO_SUBMIT_DISABLED: u64 = 1;

/// `CreateQueue` (0x18): a `DSTORAGE_QUEUE_DESC`, 0x18 bytes, which has no
/// options, so the queue submits itself once half full.
extern "system" fn create_queue_without_options(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    if desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes a description; only the fields it has are
    // read, each in place.
    let desc = unsafe {
        QueueDesc {
            source_type: (&raw const (*desc).source_type).read(),
            capacity: (&raw const (*desc).capacity).read(),
            priority: (&raw const (*desc).priority).read(),
            name: (&raw const (*desc).name).read(),
            options: 0,
        }
    };
    new_queue(desc, iid, out)
}

/// `CreateQueue1` (0x50): a `DSTORAGE_QUEUE_DESC1`.
extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    new_queue(desc, iid, out)
}

fn new_queue(desc: QueueDesc, iid: *const Guid, out: Out) -> HRESULT {
    let name = text(desc.name);
    let auto_submit = desc.options & AUTO_SUBMIT_DISABLED == 0;
    tracing::info!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        options = desc.options,
        auto_submit,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    // An unnamed manual-reset event, reset when the record is retrieved.
    // SAFETY: plain event creation.
    let error_event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) } as usize;
    let mut lane = Lane::new(desc.priority, desc.capacity);
    lane.error_event = error_event;
    lane.auto_submit = auto_submit;
    lanes.lanes.insert(id, lane);
    drop(lanes);
    let queue = Queue {
        id,
        desc,
        error_event,
    };
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), queue),
    )
}

/// The console pins its workers; ours are the host's to place.
extern "system" fn set_cpu_affinity(_: Factory, affinity: u64) -> HRESULT {
    tracing::debug!(affinity = format_args!("{affinity:#x}"), "dstorage: CPU affinity (not applied)");
    S_OK
}

extern "system" fn set_debug_flags(_: Factory, flags: u32) {
    tracing::debug!(flags = format_args!("{flags:#x}"), "dstorage: debug flags (not applied)");
}

/// `DSTORAGE_STATS`: 0x100 bytes of counters, all zero here.
// shortcut: no counters are kept; count opened files and requests if a
// title shows them.
extern "system" fn get_stats(_: Factory, out: *mut [u8; 0x100]) {
    if !out.is_null() {
        // SAFETY: the title passes room for the structure.
        unsafe { out.write([0; 0x100]) };
    }
}

const DEFAULT_STAGING_FLOOR_MB: u64 = 256;
const MIN_STAGING_OVERRIDE_MB: u64 = 32;
const MAX_STAGING_OVERRIDE_MB: u64 = 2048;

/// Parses `VICTORY_DSTORAGE_STAGING_MB`: `0`, unset, or invalid returns `None`
/// (preserving the existing 256 MiB floor default); positive values are clamped
/// safely to `32..=2048` MiB.
fn dstorage_staging_override_mb_from(val: Option<&str>) -> Option<u64> {
    let mb = val?.trim().parse::<u64>().ok()?;
    if mb == 0 {
        None
    } else {
        Some(mb.clamp(MIN_STAGING_OVERRIDE_MB, MAX_STAGING_OVERRIDE_MB))
    }
}

fn dstorage_staging_floor_bytes_from(val: Option<&str>) -> u64 {
    dstorage_staging_override_mb_from(val).unwrap_or(DEFAULT_STAGING_FLOOR_MB) << 20
}

/// Parses `VICTORY_DSTORAGE_PRIORITY`: unset or invalid defaults to `-1`
/// (`THREAD_PRIORITY_BELOW_NORMAL`); explicit values clamp to `-2..=2`
/// (including `0` = `THREAD_PRIORITY_NORMAL`).
fn dstorage_worker_priority_from(val: Option<&str>) -> i32 {
    val.and_then(|v| v.trim().parse::<i32>().ok())
        .map_or(-1, |p| p.clamp(-2, 2))
}

/// The title asks for 32 MiB and stops if this fails. Give PC worker threads
/// enough staging headroom (default 256 MiB; `VICTORY_DSTORAGE_STAGING_MB`
/// `0`/unset = 256 MiB, positive values clamped to `32..=2048` MiB) so
/// multi-MB RPF chunks don't starve the remaining cores.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    static FLOOR_BYTES: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let floor = *FLOOR_BYTES.get_or_init(|| {
        let raw = std::env::var("VICTORY_DSTORAGE_STAGING_MB").ok();
        dstorage_staging_floor_bytes_from(raw.as_deref())
    });
    tracing::info!(size, floor, "dstorage: staging buffer size");
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = u64::from(size).max(floor);
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    query_factory as *const (),
    add_ref as *const (),
    add_ref as *const (),
    create_queue_without_options as *const (), // 0x18 CreateQueue
    open_file as *const (),                    // 0x20
    create_status_array as *const (),          // 0x28
    set_cpu_affinity as *const (),             // 0x30
    set_debug_flags as *const (),              // 0x38
    set_staging_buffer_size as *const (),      // 0x40
    get_stats as *const (),                    // 0x48
    create_queue as *const (),                 // 0x50 CreateQueue1
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    files: Files,
    /// The path the title opened it by, for what is said of a request of
    /// it that fails ([`source_path`]).
    name: String,
    /// The path as the title named it, for error records.
    path: Vec<u16>,
}

/// The path of the file `request` reads from; empty for a request whose
/// source is memory. A request that fails says it (#812: every chunk of two
/// entries failed, and only the order of the log said which archive).
fn source_path(request: &Request) -> &str {
    if request.options & MEMORY_SOURCE != 0 || request.source.is_null() {
        return "";
    }
    // SAFETY: a file object we created; the title keeps it open.
    &unsafe { &*request.source.cast::<Instance<File>>() }.state.name
}

/// How files are read (`VICTORY_DSTORAGE_IO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Io {
    /// `one`: all workers through the one handle, as before. The host does
    /// the reads of a handle one after the other.
    One,
    /// `handles`: a handle for each worker.
    Handles,
    /// `overlapped`: one handle, whose reads the host does side by side.
    Overlapped,
    /// `direct`: a handle for each worker, past the host's file cache.
    Direct,
}

impl Io {
    fn chosen() -> Io {
        static CHOSEN: OnceLock<Io> = OnceLock::new();
        *CHOSEN.get_or_init(|| {
            let io = match std::env::var("VICTORY_DSTORAGE_IO").as_deref().map(str::trim) {
                Ok("one") => Io::One,
                Ok("handles") => Io::Handles,
                Ok("overlapped") => Io::Overlapped,
                Ok("direct") => Io::Direct,
                _ => Io::DEFAULT,
            };
            tracing::info!(?io, "dstorage: how files are read (VICTORY_DSTORAGE_IO)");
            io
        })
    }

    const DEFAULT: Io = Io::Handles;
}

/// Serializes raw disk reads to spinning HDDs so multiple `dstorage` workers can
/// serve SSD `bcpack-cache` hits and run ZLIB/BCPack CPU decoding in parallel
/// without causing HDD head seek thrashing (`VICTORY_DSTORAGE_HDD_SERIALIZE`:
/// `auto` [default], `1`/`force` = always serialize, `0`/`off` = never).
static HDD_READ_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrioHddMode {
    Off,
    Soft,
    Full,
}

impl PrioHddMode {
    const fn is_on(self) -> bool {
        !matches!(self, Self::Off)
    }

    const fn readahead_for(self, soft_eligible: bool) -> bool {
        match self {
            Self::Full => true,
            Self::Soft => soft_eligible,
            Self::Off => false,
        }
    }

    const fn raw_cache_on(self) -> bool {
        matches!(self, Self::Full)
    }
}

/// `VICTORY_DSTORAGE_PRIO_HDD`:
/// - `0` / unset (default): `Off`
/// - `soft` / `2`: priority + C-LOOK `HddArbiter` + <=512 KiB chunk preemption +
///   256 KiB read-ahead for small reads of `.ttpf` and `levels.rpf` + fast-worker lane split,
///   keeping stock worker count (`off_the_frames_cores`) and `BELOW_NORMAL` (`-1`) thread priority,
///   and bounding non-urgent (`class < 2`) concurrent reads (`VICTORY_DSTORAGE_SOFT_BG_CONC`,
///   default `2`) and bytes per 50 ms frame window (`VICTORY_DSTORAGE_SOFT_MB_PER_FRAME`, default `8` MiB).
/// - `1`: `Full` (8 workers at `NORMAL` priority + 16x256 KiB read-ahead for all HDD files + raw cache).
fn prio_hdd_mode() -> PrioHddMode {
    static MODE: OnceLock<PrioHddMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = match std::env::var("VICTORY_DSTORAGE_PRIO_HDD")
            .ok()
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("1") => PrioHddMode::Full,
            Some("soft" | "2") => PrioHddMode::Soft,
            _ => PrioHddMode::Off,
        };
        match mode {
            PrioHddMode::Full => tracing::info!(
                "dstorage: priority HDD arbiter + <=512 KiB chunk preemption + fast-worker partition + 256 KiB read-ahead + raw SSD cache enabled (VICTORY_DSTORAGE_PRIO_HDD=1)"
            ),
            PrioHddMode::Soft => tracing::info!(
                bg_conc = soft_bg_concurrency(),
                bg_mb_per_frame = soft_bg_bytes_per_window() >> 20,
                "dstorage: soft priority HDD arbiter enabled (<=512 KiB chunk preemption, 256 KiB read-ahead for .ttpf & levels.rpf, BELOW_NORMAL workers, bounded background MB/frame; VICTORY_DSTORAGE_PRIO_HDD=soft)"
            ),
            PrioHddMode::Off => {}
        }
        mode
    })
}

fn soft_bg_concurrency() -> usize {
    static CONC: OnceLock<usize> = OnceLock::new();
    *CONC.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_SOFT_BG_CONC")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map_or(2, |n| n.clamp(1, 8))
    })
}

fn soft_bg_bytes_per_window() -> u64 {
    static BYTES: OnceLock<u64> = OnceLock::new();
    *BYTES.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_SOFT_MB_PER_FRAME")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(8 << 20, |mb| mb.clamp(1, 128) << 20)
    })
}

const SOFT_BG_WINDOW: std::time::Duration = std::time::Duration::from_millis(50);

thread_local! {
    /// Priority class (`0` = Low, `1` = Normal, `2` = High) of the `Job` currently
    /// executing on this worker thread; defaults to `2` (`High`) outside `work()`.
    static CURRENT_JOB_CLASS: std::cell::Cell<u8> = const { std::cell::Cell::new(2) };
}

fn current_job_class() -> u8 {
    CURRENT_JOB_CLASS.with(std::cell::Cell::get)
}

struct JobClassGuard(u8);

impl JobClassGuard {
    fn enter(class: u8) -> Self {
        Self(CURRENT_JOB_CLASS.with(|c| c.replace(class)))
    }
}

impl Drop for JobClassGuard {
    fn drop(&mut self) {
        CURRENT_JOB_CLASS.with(|c| c.set(self.0));
    }
}

#[derive(Clone, Copy)]
struct HddWaiter {
    class: u8,
    file_id: u64,
    offset: u64,
    waiter_id: u64,
}

struct HddArbiterState {
    busy: bool,
    granted: Option<u64>,
    next_waiter_id: u64,
    last_file_id: u64,
    last_offset: u64,
    waiters: Vec<HddWaiter>,
}

impl HddArbiterState {
    const fn new() -> Self {
        Self {
            busy: false,
            granted: None,
            next_waiter_id: 1,
            last_file_id: 0,
            last_offset: 0,
            waiters: Vec::new(),
        }
    }

    /// Orders waiting HDD reads by highest `class` (`2 > 1 > 0`), breaking ties
    /// by C-LOOK nearest `offset >= last_offset` on the active `file_id` (wrapping
    /// to lowest `offset` on that file before switching files, then FIFO `waiter_id`).
    fn waiter_sort_key(&self, w: &HddWaiter) -> (std::cmp::Reverse<u8>, u8, u64, u64, u64) {
        let same_file = self.last_file_id != 0 && w.file_id == self.last_file_id;
        let (sweep_tier, file_group) = if same_file && w.offset >= self.last_offset {
            (0u8, 0u64)
        } else if same_file {
            (1u8, 0u64)
        } else {
            (2u8, w.file_id)
        };
        (
            std::cmp::Reverse(w.class),
            sweep_tier,
            file_group,
            w.offset,
            w.waiter_id,
        )
    }
}

struct HddArbiter {
    state: Mutex<HddArbiterState>,
    cv: Condvar,
}

struct HddArbiterGuard<'a> {
    arbiter: &'a HddArbiter,
}

impl HddArbiter {
    const fn new() -> Self {
        Self {
            state: Mutex::new(HddArbiterState::new()),
            cv: Condvar::new(),
        }
    }

    fn acquire(&self, class: u8, file_id: u64, offset: u64) -> HddArbiterGuard<'_> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.busy && state.granted.is_none() && state.waiters.is_empty() {
            state.busy = true;
            if file_id != 0 {
                state.last_file_id = file_id;
            }
            state.last_offset = offset;
            return HddArbiterGuard { arbiter: self };
        }
        let waiter_id = state.next_waiter_id;
        state.next_waiter_id = state.next_waiter_id.wrapping_add(1).max(1);
        state.waiters.push(HddWaiter {
            class,
            file_id,
            offset,
            waiter_id,
        });
        while state.granted != Some(waiter_id) {
            state = self.cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.granted = None;
        if file_id != 0 {
            state.last_file_id = file_id;
        }
        state.last_offset = offset;
        HddArbiterGuard { arbiter: self }
    }

    fn advance_head(&self, file_id: u64, new_offset: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if file_id != 0 {
            state.last_file_id = file_id;
        }
        state.last_offset = new_offset;
    }

    fn has_higher_waiter(&self, class: u8) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiters.iter().any(|w| w.class > class)
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.waiters.is_empty() {
            state.busy = false;
            state.granted = None;
            return;
        }
        let best_idx = (0..state.waiters.len())
            .min_by_key(|&i| state.waiter_sort_key(&state.waiters[i]))
            .unwrap_or(0);
        let winner = state.waiters.swap_remove(best_idx);
        state.busy = true;
        state.granted = Some(winner.waiter_id);
        self.cv.notify_all();
    }
}

impl Drop for HddArbiterGuard<'_> {
    fn drop(&mut self) {
        self.arbiter.release();
    }
}

static HDD_ARBITER: HddArbiter = HddArbiter::new();

const HDD_READAHEAD_SLOTS: usize = 16;
const HDD_READAHEAD_BLOCK: usize = 256 * 1024;
const HDD_READAHEAD_MAX_REQ: usize = 128 * 1024;
const HDD_READAHEAD_ALIGN_MASK: u64 = !4095u64;

struct HddReadAheadSlot {
    cache_id: u64,
    base: u64,
    valid_len: usize,
    eof: bool,
    last_used: u64,
    data: Option<Box<[u8]>>,
}

impl HddReadAheadSlot {
    const EMPTY: Self = Self {
        cache_id: 0,
        base: 0,
        valid_len: 0,
        eof: false,
        last_used: 0,
        data: None,
    };
}

/// Bounded 16-slot × 256 KiB (`4 MiB` max, allocated lazily on first HDD read)
/// sequential read-ahead buffer for small `.ttpf` / `levels.rpf` (Soft) or all HDD (Full) reads.
struct HddReadAhead {
    slots: [HddReadAheadSlot; HDD_READAHEAD_SLOTS],
    tick: u64,
}

impl HddReadAhead {
    const fn new() -> Self {
        Self {
            slots: [HddReadAheadSlot::EMPTY; HDD_READAHEAD_SLOTS],
            tick: 0,
        }
    }

    /// Fast RAM-only cache lookup so adjacent small reads hit memory without
    /// waiting on `HDD_ARBITER` or performing another disk seek.
    fn try_read_cached(&mut self, cache_id: u64, offset: u64, out: &mut [u8]) -> Option<usize> {
        if out.is_empty() {
            return Some(0);
        }
        if cache_id == 0 || out.len() > HDD_READAHEAD_MAX_REQ {
            return None;
        }
        let req_end = offset.checked_add(out.len() as u64)?;
        for slot in &mut self.slots {
            if slot.cache_id != cache_id || (slot.valid_len == 0 && !slot.eof) || offset < slot.base {
                continue;
            }
            let slot_end = slot.base.saturating_add(slot.valid_len as u64);
            if req_end <= slot_end {
                self.tick = self.tick.wrapping_add(1);
                slot.last_used = self.tick;
                let rel = (offset - slot.base) as usize;
                let buf = slot.data.as_deref().expect("valid read-ahead slot has buffer");
                out.copy_from_slice(&buf[rel..rel + out.len()]);
                return Some(out.len());
            }
            if slot.eof {
                self.tick = self.tick.wrapping_add(1);
                slot.last_used = self.tick;
                if offset >= slot_end {
                    return Some(0);
                }
                let rel = (offset - slot.base) as usize;
                let n = (slot.valid_len - rel).min(out.len());
                let buf = slot.data.as_deref().expect("valid read-ahead slot has buffer");
                out[..n].copy_from_slice(&buf[rel..rel + n]);
                return Some(n);
            }
        }
        None
    }

    fn read_through(
        &mut self,
        cache_id: u64,
        offset: u64,
        out: &mut [u8],
        mut raw_read: impl FnMut(&mut [u8], u64) -> std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if cache_id == 0 || out.len() > HDD_READAHEAD_MAX_REQ {
            return raw_read(out, offset);
        }
        if offset.checked_add(out.len() as u64).is_none() {
            return raw_read(out, offset);
        }
        if let Some(n) = self.try_read_cached(cache_id, offset, out) {
            return Ok(n);
        }

        let base = offset & HDD_READAHEAD_ALIGN_MASK;
        if base.checked_add(HDD_READAHEAD_BLOCK as u64).is_none() {
            return raw_read(out, offset);
        }
        let rel = (offset - base) as usize;
        let victim_idx = self
            .slots
            .iter()
            .position(|s| s.cache_id == cache_id && s.base == base)
            .or_else(|| self.slots.iter().position(|s| s.valid_len == 0 && !s.eof))
            .unwrap_or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, s)| s.last_used)
                    .map_or(0, |(i, _)| i)
            });

        let slot = &mut self.slots[victim_idx];
        slot.cache_id = 0;
        slot.valid_len = 0;
        slot.eof = false;
        let buf = slot
            .data
            .get_or_insert_with(|| vec![0u8; HDD_READAHEAD_BLOCK].into_boxed_slice());

        let mut filled = 0usize;
        let mut hit_eof = false;
        while filled < HDD_READAHEAD_BLOCK {
            match raw_read(&mut buf[filled..], base + filled as u64) {
                Ok(0) => {
                    hit_eof = true;
                    break;
                }
                Ok(n) => {
                    filled += n;
                }
                Err(err) => {
                    return Err(err);
                }
            }
        }

        if filled == 0 {
            return Ok(0);
        }

        self.tick = self.tick.wrapping_add(1);
        slot.cache_id = cache_id;
        slot.base = base;
        slot.valid_len = filled;
        slot.eof = hit_eof;
        slot.last_used = self.tick;

        let avail = filled.saturating_sub(rel);
        let n = avail.min(out.len());
        if n > 0 {
            out[..n].copy_from_slice(&buf[rel..rel + n]);
        }
        Ok(n)
    }
}

static HDD_READAHEAD: Mutex<HddReadAhead> = Mutex::new(HddReadAhead::new());

#[derive(Clone, Copy, PartialEq, Eq)]
enum HddSerialize {
    Auto,
    Always,
    Off,
}

fn hdd_serialize_mode() -> HddSerialize {
    static MODE: OnceLock<HddSerialize> = OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_DSTORAGE_HDD_SERIALIZE").as_deref().map(str::trim) {
        Ok("0" | "off" | "false" | "no") => HddSerialize::Off,
        Ok("1" | "on" | "force" | "always" | "true") => HddSerialize::Always,
        _ => HddSerialize::Auto,
    })
}

/// Returns `true` for archives eligible for 256 KiB sequential read-ahead in
/// `VICTORY_DSTORAGE_PRIO_HDD=soft` (`.ttpf` texture databases and `levels.rpf`),
/// avoiding extra seeks on bursts of small (`<= 128 KiB`) gameplay reads.
fn is_soft_readahead_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit(['\\', '/']).next().unwrap_or("");
    file.ends_with(".ttpf") || file == "levels.rpf"
}

/// A file as the workers read it: the handle the title opened, and those
/// made from it when a worker first reads.
struct Files {
    first: std::fs::File,
    others: Box<[OnceLock<Option<std::fs::File>>]>,
    io: Io,
    cache_id: u64,
    is_hdd: bool,
    soft_readahead: bool,
    name: Box<str>,
}

impl Files {
    fn new(first: std::fs::File, io: Io, name: &str) -> Files {
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        let others = match io {
            Io::One => 0,
            Io::Overlapped => 1,
            Io::Handles | Io::Direct => workers,
        };
        let cache_id = super::bcpack_cache::file_cache_id(&first, name);
        let is_hdd = match hdd_serialize_mode() {
            HddSerialize::Off => false,
            HddSerialize::Always => true,
            HddSerialize::Auto => super::bcpack_cache::file_is_hdd(&first) == Some(true),
        };
        if is_hdd {
            static LOGGED: AtomicBool = AtomicBool::new(false);
            if !LOGGED.swap(true, Ordering::Relaxed) {
                tracing::info!(
                    file = name,
                    "dstorage: HDD detected; serializing raw disk reads while SSD cache hits and ZLIB/BCPack decode run in parallel (VICTORY_DSTORAGE_HDD_SERIALIZE)"
                );
            }
        }
        Files {
            first,
            others: (0..others).map(|_| OnceLock::new()).collect(),
            io,
            cache_id,
            is_hdd,
            soft_readahead: is_soft_readahead_path(name),
            name: name.into(),
        }
    }

    #[cfg(test)]
    fn open_for_test(path: &str, io: Io) -> Files {
        Files::new(std::fs::File::open(path).unwrap(), io, path)
    }
}

/// Maximum bytes read per HDD lock hold when priority HDD arbitration or
/// `VICTORY_STREAM_PREFETCH=1` is active, so urgent/gameplay reads (`ttdb`,
/// `levels`, `anim`, `packs`, `collision`) preempt large `audio.rpf` / background
/// reads between `<= 512 KiB` chunks instead of stalling frames for 100–300 ms.
const HDD_PREEMPT_CHUNK_BYTES: usize = 512 * 1024;

/// Computes the chunk size to read under one HDD lock hold.
/// When `chunk_enabled` is OFF, returns `remaining` (stock unchunked read).
/// When `chunk_enabled` is ON, caps each HDD hold to `HDD_PREEMPT_CHUNK_BYTES` (512 KiB).
#[inline]
fn hdd_chunk_len(remaining: usize, chunk_enabled: bool) -> usize {
    if chunk_enabled {
        remaining.min(HDD_PREEMPT_CHUNK_BYTES)
    } else {
        remaining
    }
}

fn parse_prio_toggle_env(raw: Option<&str>) -> bool {
    !matches!(
        raw.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false")
    )
}

fn parse_prio_opt_in_env(raw: Option<&str>) -> bool {
    matches!(
        raw.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "on" | "true")
    )
}

fn parse_coll_prio_env(raw: Option<&str>) -> bool {
    parse_prio_toggle_env(raw)
}

fn parse_veh_ped_prio_env(raw: Option<&str>) -> bool {
    parse_prio_opt_in_env(raw)
}

/// `VICTORY_DSTORAGE_COLL_PRIO`:
/// Default ON (`1`) unless explicitly set to `0` / `off` / `false`.
/// Promotes ONLY explicit collision/bounds/physics/navmesh/road archives & RAGE 9
/// collision resource extensions (`collision`, `bounds`, `physics`, `navmesh`, `roads`,
/// `col_*`, `*_col.*`, `*_col_*`, `.ybn`, `.ybd`, `.ynv`, `.ynd`) to urgent `class = 2`
/// so urgent collision reads stay tight (`<= 20-30%`) and actually preempt on HDD.
/// Broad world packs (`\pack\`, `core_restofworld`, `story000`, `shared_minigame`,
/// 7.9 GiB `core_bvh4`) and `.ttpf` texture archives stay `class = 1`.
fn coll_prio_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_coll_prio_env(std::env::var("VICTORY_DSTORAGE_COLL_PRIO").ok().as_deref());
        tracing::info!(
            enabled = on,
            "dstorage: collision/bounds/road priority promotion (VICTORY_DSTORAGE_COLL_PRIO)"
        );
        on
    })
}

/// `VICTORY_DSTORAGE_VEH_PED_PRIO`:
/// Default OFF (`0`) — opt-in via `1` / `on` / `true`.
/// By default vehicle & pedestrian texture archives (`ttdb_vehicles*`, `ttdb_peds*`,
/// `peds_loose`, `decorations_*`) stay `class = 1` (Normal) so they do not crowd
/// urgent `class = 2` collision/bounds/core-world reads on HDD.
fn veh_ped_prio_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_veh_ped_prio_env(
            std::env::var("VICTORY_DSTORAGE_VEH_PED_PRIO").ok().as_deref(),
        );
        tracing::info!(
            enabled = on,
            "dstorage: vehicle/ped texture priority promotion (VICTORY_DSTORAGE_VEH_PED_PRIO)"
        );
        on
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestPrioOrigin {
    Default,
    CoreWorld,
    CollPromoted,
    VehPedPromoted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RequestClassDecision {
    class: u8,
    origin: RequestPrioOrigin,
}

static PRIO_CLASS_C0: AtomicU64 = AtomicU64::new(0);
static PRIO_CLASS_C1: AtomicU64 = AtomicU64::new(0);
static PRIO_CLASS_C2: AtomicU64 = AtomicU64::new(0);
static PRIO_CORE_WORLD: AtomicU64 = AtomicU64::new(0);
static PRIO_COLL_PROMOTED: AtomicU64 = AtomicU64::new(0);
static PRIO_VEH_PED_PROMOTED: AtomicU64 = AtomicU64::new(0);
static PRIO_STATS_LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);
static PRIO_STATS_LAST_LOG_REQS: AtomicU64 = AtomicU64::new(0);
static PRIO_STATS_ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();

// Always-on queue backpressure & overflow-tail telemetry (active even without `VICTORY_DSTORAGE_STUCK_MS`).
static DSQ_FULL_WAITS: AtomicU64 = AtomicU64::new(0);
static DSQ_FULL_WAIT_US: AtomicU64 = AtomicU64::new(0);
static DSQ_FULL_WAIT_MAX_US: AtomicU64 = AtomicU64::new(0);
static DSQ_FULL_WARN_HITS: AtomicU64 = AtomicU64::new(0);
static DSQ_MARK_OVERFLOWS: AtomicU64 = AtomicU64::new(0);

/// Records an always-on DirectStorage full-queue room wait to `spike_attr` (`dsq_wait`),
/// always-on atomics (`DSQ_FULL_WAITS`, `DSQ_FULL_WAIT_US`, `DSQ_FULL_WAIT_MAX_US`),
/// and emits a warning on `>= 10 ms` waits (first hit + powers of two) even when
/// `VICTORY_DSTORAGE_STUCK_MS` is unset.
fn record_dsq_full_wait(
    queue_id: u64,
    wait_us: u64,
    is_mark: bool,
    read_entries: usize,
    mark_entries: usize,
    capacity: usize,
) {
    let wait_ms = wait_us / 1_000;
    victory_core::larp_bus::spike_attr::add_dsq_wait_us(wait_us);
    let total_waits = DSQ_FULL_WAITS.fetch_add(1, Ordering::Relaxed) + 1;
    let total_wait_us = DSQ_FULL_WAIT_US.fetch_add(wait_us, Ordering::Relaxed) + wait_us;
    DSQ_FULL_WAIT_MAX_US.fetch_max(wait_us, Ordering::Relaxed);
    if stuck::on() && wait_ms >= stuck::limit() {
        tracing::warn!(
            queue = queue_id,
            ms = wait_ms,
            us = wait_us,
            is_mark,
            read_entries,
            mark_entries,
            capacity,
            "dstorage stuck: an enqueue waited for room in a full queue"
        );
    } else if wait_ms >= 10 {
        let hit = DSQ_FULL_WARN_HITS.fetch_add(1, Ordering::Relaxed) + 1;
        if hit.is_power_of_two() {
            tracing::warn!(
                queue = queue_id,
                ms = wait_ms,
                us = wait_us,
                is_mark,
                read_entries,
                mark_entries,
                capacity,
                total_waits,
                total_wait_ms = total_wait_us / 1_000,
                "dstorage: enqueue waited for room in a full queue"
            );
        }
    }
}

fn record_prio_class_decision(decision: RequestClassDecision) {
    match decision.class {
        0 => {
            PRIO_CLASS_C0.fetch_add(1, Ordering::Relaxed);
        }
        1 => {
            PRIO_CLASS_C1.fetch_add(1, Ordering::Relaxed);
        }
        _ => {
            PRIO_CLASS_C2.fetch_add(1, Ordering::Relaxed);
        }
    }
    match decision.origin {
        RequestPrioOrigin::CoreWorld => {
            PRIO_CORE_WORLD.fetch_add(1, Ordering::Relaxed);
        }
        RequestPrioOrigin::CollPromoted => {
            PRIO_COLL_PROMOTED.fetch_add(1, Ordering::Relaxed);
        }
        RequestPrioOrigin::VehPedPromoted => {
            PRIO_VEH_PED_PROMOTED.fetch_add(1, Ordering::Relaxed);
        }
        RequestPrioOrigin::Default => {}
    }
}

fn maybe_log_prio_class_stats() {
    let c0 = PRIO_CLASS_C0.load(Ordering::Relaxed);
    let c1 = PRIO_CLASS_C1.load(Ordering::Relaxed);
    let c2 = PRIO_CLASS_C2.load(Ordering::Relaxed);
    let total = c0.saturating_add(c1).saturating_add(c2);
    let prev_reqs = PRIO_STATS_LAST_LOG_REQS.load(Ordering::Relaxed);
    if total <= prev_reqs {
        return;
    }
    let now_ms = PRIO_STATS_ORIGIN
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64;
    let prev_ms = PRIO_STATS_LAST_LOG_MS.load(Ordering::Relaxed);
    let hit_reqs = total.saturating_sub(prev_reqs) >= 5_000;
    let hit_time = now_ms.saturating_sub(prev_ms) >= 30_000;
    if (hit_reqs || hit_time)
        && PRIO_STATS_LAST_LOG_REQS
            .compare_exchange(prev_reqs, total, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        PRIO_STATS_LAST_LOG_MS.store(now_ms, Ordering::Relaxed);
        let core_rpf = PRIO_CORE_WORLD.load(Ordering::Relaxed);
        let coll_promoted = PRIO_COLL_PROMOTED.load(Ordering::Relaxed);
        let veh_ped_promoted = PRIO_VEH_PED_PROMOTED.load(Ordering::Relaxed);
        let dsq_full_waits = DSQ_FULL_WAITS.load(Ordering::Relaxed);
        let dsq_full_wait_ms = DSQ_FULL_WAIT_US.load(Ordering::Relaxed) / 1_000;
        let dsq_full_wait_max_ms = DSQ_FULL_WAIT_MAX_US.load(Ordering::Relaxed) / 1_000;
        let dsq_mark_overflows = DSQ_MARK_OVERFLOWS.load(Ordering::Relaxed);
        tracing::info!(
            c0,
            c1,
            c2,
            core_rpf,
            coll_promoted,
            veh_ped_promoted,
            dsq_full_waits,
            dsq_full_wait_ms,
            dsq_full_wait_max_ms,
            dsq_mark_overflows,
            "dstorage: prio class stats"
        );
    }
}

fn is_background_media_path(lower: &str, file: &str) -> bool {
    file.contains("audio")
        || file.contains("movies")
        || file.contains("movie")
        || file.contains("sfx")
        || file.contains("speech")
        || file.contains("radio")
        || file.contains("cutscene")
        || lower.contains("\\audio\\")
        || lower.contains("/audio/")
        || lower.contains("\\movies\\")
        || lower.contains("/movies/")
        || lower.contains("\\cutscene\\")
        || lower.contains("/cutscene/")
}

fn is_core_world_rpf(file: &str) -> bool {
    file == "levels.rpf"
        || file.contains("navmesh")
        || file == "data.rpf"
        || file == "packs.rpf"
        || file.contains("script")
        || file == "common.rpf"
}

fn is_veh_ped_archive(lower: &str, file: &str) -> bool {
    file.contains("ttdb_vehicles")
        || file.contains("vehicles_loose")
        || file.contains("ttdb_peds")
        || file.contains("peds_loose")
        || file.contains("decorations_")
        || file.contains("vehicles")
        || file.contains("peds")
        || lower.contains("\\vehicles\\")
        || lower.contains("/vehicles/")
        || lower.contains("\\peds\\")
        || lower.contains("/peds/")
}

/// Explicit collision, physics bounds, navmesh, and road archives/resources only
/// (`VICTORY_DSTORAGE_COLL_PRIO`, default ON).
/// Broad world packs (`\pack\`, `core_restofworld`, `story000`, `shared_minigame`,
/// 7.9 GiB `core_bvh4`) and `.ttpf` texture archives (`ttdb_props`, `ttdb_maps`,
/// `ttdb_terrain`, `ttdb_interiors`, `octa_imposters`) are intentionally excluded
/// so urgent `class = 2` stays tight (`<= 20-30%`) and actually preempts on HDD.
fn is_collision_bounds_road_archive(lower: &str, file: &str) -> bool {
    file.contains("collision")
        || file.contains("bounds")
        || file.contains("physics")
        || file.contains("navmesh")
        || file.contains("roads")
        || file.contains("_col_")
        || file.contains("_col.")
        || file.starts_with("col_")
        || file.ends_with(".ybn")
        || file.ends_with(".ybd")
        || file.ends_with(".ynv")
        || file.ends_with(".ynd")
        || lower.contains("\\collision\\")
        || lower.contains("/collision/")
        || lower.contains("\\bounds\\")
        || lower.contains("/bounds/")
        || lower.contains("\\roads\\")
        || lower.contains("/roads/")
}

/// Per-request priority classification for `VICTORY_STREAM_PREFETCH=1` (`OCCLUSION_PREFETCH_plan.md` §2.1):
/// RAGE 9 creates all 17 `fiDeviceDirectStorage` queues with `priority = 2` (`class = 2`), so
/// queue-level priority never separates urgent collision/bounds/core-world reads from textures or
/// background audio/movie/anim streams.
/// - `0` (Background — throttled under `VICTORY_DSTORAGE_PRIO_HDD=soft` when driving `speed >= 10 m/s`
///   or queue depth `pending > 64`): `audio.rpf`, `sfx*.rpf`, `movies.rpf`, `anim.rpf`, `cutscene*.rpf`,
///   `speech*.rpf`, `radio*.rpf`. Always evaluated strictly FIRST before any promotion.
/// - `2` (Urgent — unthrottled, targeted `<= 20-30%` of traffic):
///   - minimal core world/navmesh/script/metadata RPFs (`levels.rpf`, `navmeshes.rpf`, `data.rpf`,
///     `packs.rpf`, `script.rpf`, `*_script.rpf`, `common.rpf`);
///   - explicit collision/bounds/physics/navmesh/road archives & RAGE 9 collision resources
///     (`collision`, `bounds`, `physics`, `navmesh`, `roads`, `col_*`, `*_col.*`, `*_col_*`,
///     `.ybn`, `.ybd`, `.ynv`, `.ynd`) when `VICTORY_DSTORAGE_COLL_PRIO` is enabled (default ON);
///   - vehicle/ped archives ONLY when explicitly opted in (`VICTORY_DSTORAGE_VEH_PED_PRIO=1`, default OFF);
///   - tiny (`<= 64 KiB`) fast `MEMORY_SOURCE` metadata requests (`file.is_empty()`).
/// - `1` (Normal — runs strictly ahead of `class = 0` in `start_for_soft_with_policy`):
///   all `.ttpf` texture databases (maps, terrain, props, interiors, vehicles, peds, graphics, UI,
///   VFX, weapons, lighting — including `<= 256 KiB` tile reads), broad `pack\*.rpf` archives
///   (`story000.rpf`, 7.9 GiB `core_bvh4.rpf`, `core_restofworld*.rpf`, `shared_minigame000*.rpf`,
///   `core_licenses_data.rpf`), `textures.rpf`, `shaders.rpf`, `appdata0.rpf`.
#[cfg_attr(not(test), allow(dead_code))]
fn classify_request_class(
    path: &str,
    size: u32,
    is_fast_no_hdd: bool,
    speed_mps: f32,
    pending: u64,
) -> u8 {
    classify_request_decision(
        path,
        size,
        is_fast_no_hdd,
        speed_mps,
        pending,
        coll_prio_enabled(),
        veh_ped_prio_enabled(),
    )
    .class
}

#[cfg_attr(not(test), allow(dead_code))]
fn classify_request_class_with(
    path: &str,
    size: u32,
    is_fast_no_hdd: bool,
    speed_mps: f32,
    pending: u64,
    coll_prio: bool,
) -> u8 {
    classify_request_decision(
        path,
        size,
        is_fast_no_hdd,
        speed_mps,
        pending,
        coll_prio,
        veh_ped_prio_enabled(),
    )
    .class
}

#[cfg_attr(not(test), allow(dead_code))]
fn classify_request_class_with_flags(
    path: &str,
    size: u32,
    is_fast_no_hdd: bool,
    speed_mps: f32,
    pending: u64,
    coll_prio: bool,
    veh_ped_prio: bool,
) -> u8 {
    classify_request_decision(
        path,
        size,
        is_fast_no_hdd,
        speed_mps,
        pending,
        coll_prio,
        veh_ped_prio,
    )
    .class
}

fn classify_request_decision(
    path: &str,
    size: u32,
    is_fast_no_hdd: bool,
    _speed_mps: f32,
    _pending: u64,
    coll_prio: bool,
    veh_ped_prio: bool,
) -> RequestClassDecision {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit(['\\', '/']).next().unwrap_or("");

    if file.is_empty() {
        return RequestClassDecision {
            class: if is_fast_no_hdd && size <= 64 * 1024 { 2 } else { 1 },
            origin: RequestPrioOrigin::Default,
        };
    }
    if is_background_media_path(&lower, file) {
        return RequestClassDecision {
            class: 0,
            origin: RequestPrioOrigin::Default,
        };
    }
    if is_core_world_rpf(file) {
        return RequestClassDecision {
            class: 2,
            origin: RequestPrioOrigin::CoreWorld,
        };
    }
    if coll_prio && is_collision_bounds_road_archive(&lower, file) {
        return RequestClassDecision {
            class: 2,
            origin: RequestPrioOrigin::CollPromoted,
        };
    }
    if veh_ped_prio && is_veh_ped_archive(&lower, file) {
        return RequestClassDecision {
            class: 2,
            origin: RequestPrioOrigin::VehPedPromoted,
        };
    }
    RequestClassDecision {
        class: 1,
        origin: RequestPrioOrigin::Default,
    }
}

/// Reads at `offset`; as [`FileExt::seek_read`].
impl Files {
    fn read_at(&self, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED};
        let trace_on = victory_gpu::trace_log::enabled();
        let flags = match self.io {
            Io::One | Io::Handles => 0,
            Io::Overlapped => FILE_FLAG_OVERLAPPED,
            Io::Direct => FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING,
        };
        let prio_mode = prio_hdd_mode();
        let prefetch_on = victory_gpu::stream_prefetch_enabled();
        let chunk_on = prio_mode.is_on() || prefetch_on;
        if self.is_hdd && chunk_on {
            let class = current_job_class();
            let other = match self.others.len() {
                0 => None,
                n => self.others[this_thread() % n]
                    .get_or_init(|| reopen(&self.first, flags))
                    .as_ref(),
            };
            let use_readahead = prio_mode.readahead_for(self.soft_readahead)
                && self.io != Io::Direct
                && self.cache_id != 0;
            let mut total = 0usize;
            let mut total_io_us = 0u64;
            while total < out.len() {
                let chunk_len = hdd_chunk_len(out.len() - total, chunk_on);
                let slice = &mut out[total..total + chunk_len];
                let chunk_off = offset + total as u64;
                if use_readahead && slice.len() <= HDD_READAHEAD_MAX_REQ {
                    let hit = {
                        let mut ra = HDD_READAHEAD.lock().unwrap_or_else(|e| e.into_inner());
                        ra.try_read_cached(self.cache_id, chunk_off, slice)
                    };
                    if let Some(n) = hit {
                        if n == 0 {
                            break;
                        }
                        total += n;
                        continue;
                    }
                }
                let t_lock = std::time::Instant::now();
                let _hdd_guard = HDD_ARBITER.acquire(class, self.cache_id, chunk_off);
                let lock_us = t_lock.elapsed().as_micros() as u64;
                victory_core::larp_bus::spike_attr::add_hdd_lock_us(lock_us);
                if trace_on {
                    TRACE_HDD_LOCK_WAIT_US.fetch_add(lock_us, Ordering::Relaxed);
                }
                let mut raw_end = chunk_off;
                let res = {
                    let mut raw_read = |buf: &mut [u8], at: u64| -> std::io::Result<usize> {
                        let t_io = std::time::Instant::now();
                        let res = match (other, self.io) {
                            (Some(file), Io::Overlapped) => read_overlapped(file, buf, at),
                            (Some(file), Io::Direct) => read_direct(file, buf, at),
                            (file, _) => file.unwrap_or(&self.first).seek_read(buf, at),
                        };
                        let io_us = t_io.elapsed().as_micros() as u64;
                        total_io_us = total_io_us.saturating_add(io_us);
                        victory_core::larp_bus::spike_attr::add_hdd_read_us(io_us);
                        if trace_on {
                            TRACE_DISK_READ_US.fetch_add(io_us, Ordering::Relaxed);
                        }
                        if let Ok(n) = res {
                            raw_end = at.saturating_add(n as u64);
                        }
                        res
                    };
                    if use_readahead && slice.len() <= HDD_READAHEAD_MAX_REQ {
                        let mut ra = HDD_READAHEAD.lock().unwrap_or_else(|e| e.into_inner());
                        ra.read_through(self.cache_id, chunk_off, slice, &mut raw_read)
                    } else {
                        raw_read(slice, chunk_off)
                    }
                };
                if raw_end > chunk_off {
                    HDD_ARBITER.advance_head(self.cache_id, raw_end);
                }
                drop(_hdd_guard);
                match res {
                    Ok(0) => break,
                    Ok(n) => {
                        total += n;
                        if total < out.len() && HDD_ARBITER.has_higher_waiter(class) {
                            std::thread::yield_now();
                        }
                    }
                    Err(e) => {
                        if victory_core::larp_bus::spike_attr::would_record_file_read(total_io_us) {
                            let bytes = if total > 0 { total } else { out.len() } as u64;
                            victory_core::larp_bus::spike_attr::record_file_read(
                                &self.name,
                                bytes,
                                total_io_us,
                            );
                        }
                        return if total > 0 { Ok(total) } else { Err(e) };
                    }
                }
            }
            if victory_core::larp_bus::spike_attr::would_record_file_read(total_io_us) {
                victory_core::larp_bus::spike_attr::record_file_read(
                    &self.name,
                    total as u64,
                    total_io_us,
                );
            }
            return Ok(total);
        }
        let _hdd_guard = self.is_hdd.then(|| {
            let t_lock = std::time::Instant::now();
            let guard = HDD_READ_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let lock_us = t_lock.elapsed().as_micros() as u64;
            victory_core::larp_bus::spike_attr::add_hdd_lock_us(lock_us);
            if trace_on {
                TRACE_HDD_LOCK_WAIT_US.fetch_add(lock_us, Ordering::Relaxed);
            }
            guard
        });
        let other = match self.others.len() {
            0 => None,
            n => self.others[this_thread() % n].get_or_init(|| reopen(&self.first, flags)).as_ref(),
        };
        let t_io = std::time::Instant::now();
        let res = match (other, self.io) {
            (Some(file), Io::Overlapped) => read_overlapped(file, out, offset),
            (Some(file), Io::Direct) => read_direct(file, out, offset),
            (file, _) => file.unwrap_or(&self.first).seek_read(out, offset),
        };
        let io_us = t_io.elapsed().as_micros() as u64;
        if self.is_hdd {
            victory_core::larp_bus::spike_attr::add_hdd_read_us(io_us);
        }
        if trace_on {
            TRACE_DISK_READ_US.fetch_add(io_us, Ordering::Relaxed);
        }
        if victory_core::larp_bus::spike_attr::would_record_file_read(io_us) {
            let bytes = match &res {
                Ok(n) => *n as u64,
                Err(_) => out.len() as u64,
            };
            victory_core::larp_bus::spike_attr::record_file_read(&self.name, bytes, io_us);
        }
        res
    }
}

/// A number for this thread: 0 for the first that asks, and so on.
fn this_thread() -> usize {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    thread_local! {
        static NUMBER: usize = NEXT.fetch_add(1, Ordering::Relaxed) as usize;
    }
    NUMBER.with(|n| *n)
}

/// Another handle to `file`, for reading; `None` if the host gives none
/// (then the first one is used).
fn reopen(file: &std::fs::File, flags: u32) -> Option<std::fs::File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
    // SAFETY: a file we hold open.
    let handle = unsafe { ReOpenFile(file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, flags) };
    if handle == INVALID_HANDLE_VALUE {
        tracing::warn!(error = %std::io::Error::last_os_error(), flags, "dstorage: a file could not be opened again");
        return None;
    }
    // SAFETY: a handle just opened, ours alone.
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

/// A read through a handle opened for overlapped reads, waited for.
fn read_overlapped(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, ERROR_IO_PENDING, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::CreateEventW;
    /// Set when this thread's read is done.
    struct Event(HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: our own event.
            unsafe { CloseHandle(self.0) };
        }
    }
    thread_local! {
        static DONE: Event =
            // SAFETY: a plain manual-reset event.
            Event(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
    }
    DONE.with(|done| {
        if done.0.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut overlapped = OVERLAPPED { hEvent: done.0, ..Default::default() };
        overlapped.Anonymous.Anonymous.Offset = offset as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let len = out.len().min(1 << 30) as u32;
        let mut n = 0;
        // SAFETY: `out` and `overlapped` stay until the read is done, which
        // is waited for.
        let mut read = unsafe {
            ReadFile(file.as_raw_handle(), out.as_mut_ptr(), len, std::ptr::null_mut(), &mut overlapped)
        } != 0;
        let mut error = std::io::Error::last_os_error();
        if read || error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
            // SAFETY: as above.
            read = unsafe { GetOverlappedResult(file.as_raw_handle(), &overlapped, &mut n, 1) } != 0;
            error = std::io::Error::last_os_error();
        }
        match error.raw_os_error() {
            _ if read => Ok(n as usize),
            Some(code) if code == ERROR_HANDLE_EOF as i32 => Ok(0),
            _ => Err(error),
        }
    })
}

/// A read past the file cache: of the whole sectors around the bytes, into
/// a buffer of this thread's, unless `out` takes them as they are.
fn read_direct(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    /// Every disk's sectors are at most this; offsets, sizes and addresses
    /// are multiples of it.
    const SECTOR: usize = 4096;
    /// Read at a time.
    const MOST: usize = 1 << 20;
    let sector = SECTOR as u64;
    if offset.is_multiple_of(sector) && out.len().is_multiple_of(SECTOR) && (out.as_ptr() as usize).is_multiple_of(SECTOR) {
        return read_overlapped(file, out, offset);
    }
    thread_local! {
        static BUFFER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; MOST + SECTOR]);
    }
    BUFFER.with_borrow_mut(|buffer| {
        let skip = buffer.as_ptr().align_offset(SECTOR);
        let before = (offset % sector) as usize;
        let len = (before + out.len()).next_multiple_of(SECTOR).min(MOST);
        let aligned = &mut buffer[skip..skip + len];
        let read = read_overlapped(file, aligned, offset - before as u64)?;
        let n = read.saturating_sub(before).min(out.len());
        out[..n].copy_from_slice(&aligned[before..before + n]);
        Ok(n)
    })
}

type FileRef = *const Instance<File>;

/// `IDStorageFileX::Close`: the file may not be used in requests after it.
/// Reads already running hold it, so the handles close with the last
/// reference instead.
extern "system" fn close_file(_: FileRef) {
    tracing::debug!("dstorage: file closed by the title (handles kept until released)");
}

/// `IDStorageFileX::GetHandle`: a new handle to the file (read access,
/// read sharing), which the title closes with `CloseHandle`.
extern "system" fn file_handle(this: FileRef) -> HANDLE {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a file we created and the title still holds.
    let first = unsafe { &*this }.state.files.first.as_raw_handle();
    let mut out: HANDLE = std::ptr::null_mut();
    // SAFETY: our own handle, duplicated within our process.
    let ok = unsafe {
        DuplicateHandle(GetCurrentProcess(), first, GetCurrentProcess(), &mut out, 0, 0, DUPLICATE_SAME_ACCESS)
    };
    if ok == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "dstorage: GetHandle failed");
        return std::ptr::null_mut();
    }
    out
}

/// Padded past the slots known, so a later interface's method logs
/// instead of jumping through whatever follows the table.
static FILE_VTABLE: Methods<12> = Methods([
    query_instance::<File> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    close_file as *const (),  // 0x18 Close
    file_handle as *const (), // 0x20 GetHandle
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
    missing::<8> as *const (),
    missing::<9> as *const (),
    missing::<10> as *const (),
    missing::<11> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
    /// For the log: when each entry was written ([`stream_log::now`]); 0
    /// once the title has seen it.
    written: Box<[AtomicU64]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    let done = status_result(this, index) != E_PENDING;
    if victory_gpu::trace_log::enabled() {
        #[derive(Clone, Copy)]
        struct HlePollStreak {
            start: std::time::Instant,
            last: std::time::Instant,
            misses: u32,
        }
        thread_local! {
            static POLL_STREAK: std::cell::Cell<Option<HlePollStreak>> = const { std::cell::Cell::new(None) };
        }
        let now = std::time::Instant::now();
        if done {
            if let Some(prev) = POLL_STREAK.with(|s| s.take()) {
                let dur = if now.saturating_duration_since(prev.last) <= std::time::Duration::from_millis(50) {
                    now.saturating_duration_since(prev.start)
                } else {
                    prev.last.saturating_duration_since(prev.start)
                };
                let wait_ms = dur.as_secs_f64() * 1000.0;
                if prev.misses >= 2 && wait_ms >= 200.0 {
                    // SAFETY: plain Win32 TEB read.
                    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
                    let (fn_rva, caller_rva) = victory_loader::rage_hook::resolve_stack_title_rva();
                    on_rage_stream_freeze(victory_loader::rage_hook::StreamFreezeEvent {
                        kind: "DSTORAGE_POLL_WAIT",
                        wait_ms,
                        tid,
                        fn_rva,
                        caller_rva,
                        present_frames: 0,
                    });
                }
            }
        } else {
            POLL_STREAK.with(|slot| match slot.get() {
                Some(mut prev) if now.saturating_duration_since(prev.last) <= std::time::Duration::from_millis(50) => {
                    prev.last = now;
                    prev.misses = prev.misses.saturating_add(1);
                    slot.set(Some(prev));
                }
                prev_opt => {
                    if let Some(prev) = prev_opt {
                        let wait_ms = prev.last.saturating_duration_since(prev.start).as_secs_f64() * 1000.0;
                        if prev.misses >= 2 && wait_ms >= 200.0 {
                            // SAFETY: plain Win32 TEB read.
                            let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
                            let (fn_rva, caller_rva) = victory_loader::rage_hook::resolve_stack_title_rva();
                            on_rage_stream_freeze(victory_loader::rage_hook::StreamFreezeEvent {
                                kind: "DSTORAGE_POLL_WAIT",
                                wait_ms,
                                tid,
                                fn_rva,
                                caller_rva,
                                present_frames: 0,
                            });
                        }
                    }
                    slot.set(Some(HlePollStreak { start: now, last: now, misses: 1 }));
                }
            });
        }
    }
    if done && stream_log::on() {
        // SAFETY: as above.
        let written = &unsafe { &*this }.state.written;
        if let Some(at) = written.get(index as usize).map(|w| w.swap(0, Ordering::Relaxed)).filter(|&at| at != 0) {
            stream_log::line(format_args!("P\t{:x}\t{at}\t{}", this as usize, stream_log::now()));
        }
    }
    done
}

/// Padded as `FILE_VTABLE`.
static STATUS_VTABLE: Methods<8> = Methods([
    query_instance::<StatusArray> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Queues.

/// A queue object: its lane in the scheduler, the description it was
/// created with (for `Query`), and its error event (0 if none could be
/// made).
struct Queue {
    id: u64,
    desc: QueueDesc,
    error_event: usize,
}

impl Drop for Queue {
    fn drop(&mut self) {
        // Once closed no request finishes, so nothing sets the event after.
        close_lane(self.id);
        if self.error_event != 0 {
            // SAFETY: our own event.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.error_event as HANDLE) };
        }
    }
}

/// `DSTORAGE_ERROR_RECORD`, its `FirstFailure` flattened:
/// the HRESULT, the command type, then the arm of its union for a request
/// (`EnqueueRequest`'s parameters), the only command that fails here.
#[repr(C)]
#[derive(Clone, Copy)]
struct ErrorRecord {
    /// Failed requests since the last `RetrieveErrorRecord`.
    failure_count: u32,
    _pad: u32,
    hresult: HRESULT,
    /// `DSTORAGE_COMMAND_TYPE`.
    command_type: i32,
    options: u64,
    destination: *mut c_void,
    destination_size: u32,
    /// For a file source, the file's path (`MAX_PATH`).
    filename: [u16; 260],
    file_offset: u64,
    /// For a memory source.
    source: *const c_void,
    source_size: u32,
    tag: u64,
    /// `DSTORAGE_REQUEST_MAX_NAME`.
    name: [u8; 64],
}

/// `DSTORAGE_COMMAND_TYPE_NONE` and `_REQUEST`.
const COMMAND_NONE: i32 = -1;
const COMMAND_REQUEST: i32 = 0;

impl ErrorRecord {
    /// No failure: a zero count and no command.
    fn none() -> ErrorRecord {
        // SAFETY: plain data; zero (null pointers) is a valid value.
        let mut record: ErrorRecord = unsafe { std::mem::zeroed() };
        record.command_type = COMMAND_NONE;
        record
    }

    /// The record of a failed request, read while it has not completed:
    /// its name and file are still the title's to read.
    fn of(request: &Request, hresult: HRESULT) -> ErrorRecord {
        let mut record = ErrorRecord {
            hresult,
            command_type: COMMAND_REQUEST,
            options: request.options,
            destination: request.destination,
            destination_size: request.destination_size,
            source_size: request.source_size,
            tag: request.tag,
            ..ErrorRecord::none()
        };
        if request.options & MEMORY_SOURCE != 0 {
            record.source = request.source;
        } else if !request.source.is_null() {
            // SAFETY: a file object we created; the title keeps it open.
            let file = &unsafe { &*request.source.cast::<Instance<File>>() }.state;
            let path = &file.path;
            let n = path.len().min(record.filename.len() - 1);
            record.filename[..n].copy_from_slice(&path[..n]);
            record.file_offset = request.offset;
        }
        if !request.name.is_null() {
            // SAFETY: the title's NUL-terminated name, valid until completion.
            let name = unsafe { CStr::from_ptr(request.name) }.to_bytes();
            let n = name.len().min(record.name.len() - 1);
            record.name[..n].copy_from_slice(&name[..n]);
        }
        record
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const COST: [u64; 3] = [100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;
/// Maximum smaller requests that may bypass a blocked minimum-virtual-time
/// winner before `Lanes::start` / `start_for_soft_with_policy` pauses bypasses
/// so in-flight staging drains (`larp-main` v1.2.1 `#1549`).
const MAX_HOL_BYPASS: usize = 4;

#[derive(Clone, Copy)]
struct BlockedWinner {
    lane: u64,
    seq: u64,
    bypasses: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HddMissPolicy {
    /// Worker may pick HDD misses of any priority class (`2`, `1`, `0`).
    Any,
    /// Worker may pick HDD misses only for urgent `class == 2` requests (plus fast
    /// SSD-cache/memory requests of any class), enabling `< 4 ms` 512 KiB chunk
    /// preemption in `HDD_ARBITER` while remaining workers stay pure fast-cache.
    UrgentOnly,
    /// Pure fast worker: SSD cache hits, SSD files, and memory sources only.
    None,
}

struct Lanes {
    lanes: HashMap<u64, Lane>,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Blocked minimum-virtual-time winner and its bypass count for HoL fairness (`#1549`).
    blocked: Option<BlockedWinner>,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
    /// Since the last debug summary: requests, bytes written, time spent
    /// running them.
    done: (u64, u64, std::time::Duration),
    refused: u64,
    /// BCPack bytes written and time spent on them.
    bcpack: (u64, std::time::Duration),
    since: Option<std::time::Instant>,
    /// For [`stuck`]: when each running read started.
    running_since: HashMap<(u64, u64), stuck::Started>,
    /// Soft mode (`PrioHddMode::Soft`): sliding 50 ms frame window and bytes
    /// admitted for non-urgent `class == 1` gameplay vs `class == 0` background media jobs.
    soft_bg_window_start: Option<std::time::Instant>,
    soft_bg_window_bytes: u64,
    soft_c0_window_bytes: u64,
    /// Number of currently running jobs whose effective class is `< 2` (`class 1` + `class 0`).
    running_bg: usize,
    /// Subset of `running_bg` whose effective class is `0` (`audio.rpf` / background media).
    running_c0: usize,
    /// S4: O(log N) index of all in-flight address destinations for `pager::State::written`.
    destinations: destinations::Destinations,
    /// Total pending + running read requests and their destination bytes (for S16 F3 panel).
    queued_reqs: u64,
    queued_bytes: u64,
}

/// Defensive OOM ceiling for tiny synchronization marks (`Status` / `Signal` / `Event`)
/// accepted above a queue's declared read `capacity` as a non-blocking overflow tail so
/// callers (e.g. RAGE 9's D3D12 Submission Thread) never stall waiting for HDD reads.
const MARK_OVERFLOW_CEILING: usize = 65_536;

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// O(1) count of `Command::Read` items currently in `unsubmitted`.
    unsubmitted_reads: usize,
    /// O(1) count of `Command::Status` / `Signal` / `Event` items currently in `unsubmitted`.
    unsubmitted_marks: usize,
    /// Submitted, by sequence number: reads not started, marks (status
    /// entries, fence signals, events) not yet reached, reads running (with
    /// their address destination for S4 `destinations`), and failures not yet
    /// reported.
    reads: VecDeque<(u64, Read)>,
    /// Per-effective-class counts of queued entries in `reads` (`0`, `1`, `2`)
    /// so urgent `class == 2` selection skips empty lanes in O(1) and scans past
    /// `FAST_SCAN_WINDOW` without HoL traps inside 4,095-entry RAGE 9 batches.
    class_counts: [usize; 3],
    statuses: VecDeque<(u64, Mark)>,
    running: BTreeMap<u64, Option<(usize, usize)>>,
    failures: BTreeMap<u64, HRESULT>,
    /// The queue's error event, and the failures since the title last
    /// retrieved them: how many, and the first in enqueue order with its
    /// sequence number.
    error_event: usize,
    errors: (u32, Option<(u64, Box<ErrorRecord>)>),
    closed: bool,
    /// Submits itself once half full (the queue's options did not disable
    /// it).
    auto_submit: bool,
}

// SAFETY: requests point into title memory and our own objects, which stay
// valid until the title has seen them complete; status arrays count their
// references atomically.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    class: u8,
    request: Request,
    note: Note,
    staging: u64,
    /// S5 (`mips`): destination classification captured at `enqueue_request` so a
    /// transient mip buffer stays held until `mips::landed()` runs on completion.
    #[cfg(windows)]
    into: Option<victory_gpu::mips::Destination>,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// Non-blocking snapshot of pending DirectStorage / BCPack requests across all queues.
pub fn pending_requests() -> u64 {
    let Some(sched) = SCHEDULER_PEEK.get() else {
        return 0;
    };
    let Ok(lanes) = sched.lanes.try_lock() else {
        return 0;
    };
    lanes
        .lanes
        .values()
        .map(|l| (l.unsubmitted.len() + l.reads.len() + l.running.len()) as u64)
        .sum()
}

static SCHEDULER_PEEK: OnceLock<&'static Scheduler> = OnceLock::new();

// ---------------------------------------------------------------------------
// Tracer `T3` (`VICTORY_TRACE=1`): World-Freeze Streaming Root-Cause Attribution
// ---------------------------------------------------------------------------

static TRACE_DISK_READ_US: AtomicU64 = AtomicU64::new(0);
static TRACE_HDD_LOCK_WAIT_US: AtomicU64 = AtomicU64::new(0);
static TRACE_DECOMP_US: AtomicU64 = AtomicU64::new(0);
static TRACE_QUEUE_WAIT_US: AtomicU64 = AtomicU64::new(0);
static TRACE_MAX_REQ_WAIT_MS: AtomicU64 = AtomicU64::new(0);
static TRACE_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static TRACE_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);
static TRACE_COMPLETED_REQS: AtomicU64 = AtomicU64::new(0);
static TRACE_COMPLETED_BYTES: AtomicU64 = AtomicU64::new(0);
static TRACE_STAGING_REFUSED: AtomicU64 = AtomicU64::new(0);

/// Ring buffer of up to 32 recent DirectStorage requests:
/// `(timestamp_ms, archive_basename_and_req_name, source_size, kind_tag)`.
static TRACE_RECENT_FILES: Mutex<VecDeque<(u64, String, u32, &'static str)>> =
    Mutex::new(VecDeque::new());

#[derive(Clone, Copy, Default)]
struct TraceCheckpoint {
    at_ms: u64,
    disk_read_us: u64,
    hdd_lock_us: u64,
    decomp_us: u64,
    queue_wait_us: u64,
    cache_hits: u64,
    cache_misses: u64,
    completed_reqs: u64,
    completed_bytes: u64,
    staging_refused: u64,
}

static TRACE_CHECKPOINTS: Mutex<(VecDeque<TraceCheckpoint>, u64, u64)> =
    Mutex::new((VecDeque::new(), 0, 0));
static TRACE_LAST_CKPT_MS: AtomicU64 = AtomicU64::new(0);

fn current_trace_checkpoint(at_ms: u64) -> TraceCheckpoint {
    TraceCheckpoint {
        at_ms,
        disk_read_us: TRACE_DISK_READ_US.load(Ordering::Relaxed),
        hdd_lock_us: TRACE_HDD_LOCK_WAIT_US.load(Ordering::Relaxed),
        decomp_us: TRACE_DECOMP_US.load(Ordering::Relaxed),
        queue_wait_us: TRACE_QUEUE_WAIT_US.load(Ordering::Relaxed),
        cache_hits: TRACE_CACHE_HITS.load(Ordering::Relaxed),
        cache_misses: TRACE_CACHE_MISSES.load(Ordering::Relaxed),
        completed_reqs: TRACE_COMPLETED_REQS.load(Ordering::Relaxed),
        completed_bytes: TRACE_COMPLETED_BYTES.load(Ordering::Relaxed),
        staging_refused: TRACE_STAGING_REFUSED.load(Ordering::Relaxed),
    }
}

fn maybe_record_trace_checkpoint(now_ms: u64) {
    let prev = TRACE_LAST_CKPT_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 25 {
        return;
    }
    if TRACE_LAST_CKPT_MS
        .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        let ckpt = current_trace_checkpoint(now_ms);
        if let Ok(mut guard) = TRACE_CHECKPOINTS.try_lock() {
            if guard.0.len() >= 512 {
                guard.0.pop_front();
            }
            guard.0.push_back(ckpt);
        }
    }
}

fn trace_safe_ascii_name(ptr: *const c_char) -> Option<String> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
        PAGE_GUARD, PAGE_NOACCESS, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOPY, VirtualQuery,
    };
    let addr = ptr as usize;
    if addr < 0x10000 {
        return None;
    }
    // SAFETY: zero-initializing POD `MEMORY_BASIC_INFORMATION`.
    let mut mbi: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: querying virtual memory attributes before reading title pointer.
    let queried = unsafe {
        VirtualQuery(
            ptr.cast::<c_void>(),
            &raw mut mbi,
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried == 0
        || mbi.State != MEM_COMMIT
        || (mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) != 0
    {
        return None;
    }
    let readable = (mbi.Protect
        & (PAGE_READONLY
            | PAGE_READWRITE
            | PAGE_WRITECOPY
            | PAGE_EXECUTE_READ
            | PAGE_EXECUTE_READWRITE))
        != 0;
    if !readable {
        return None;
    }
    let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
    let max_len = region_end.saturating_sub(addr).min(96);
    if max_len == 0 {
        return None;
    }
    // SAFETY: `[addr, addr + max_len)` is committed, readable, and non-guard.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), max_len) };
    let end = bytes.iter().position(|&b| b == 0)?;
    if end == 0 {
        return None;
    }
    let slice = &bytes[..end];
    if !slice.iter().all(|&b| (0x20..=0x7e).contains(&b)) {
        return None;
    }
    Some(String::from_utf8_lossy(slice).into_owned())
}

fn trace_record_recent_request(request: &Request) {
    let now_ms = victory_gpu::trace_log::elapsed_ms();
    maybe_record_trace_checkpoint(now_ms);
    let kind_tag = if request.options & MEMORY_SOURCE != 0 {
        "MEM"
    } else {
        match (request.options & ZLIB != 0, request.options & BCPACK != 0) {
            (true, true) => "ZLIB+BC",
            (false, true) => "BCPACK",
            (true, false) => "ZLIB",
            (false, false) => "RAW",
        }
    };
    let raw_path = source_path(request);
    let archive = raw_path
        .rsplit(['\\', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or(if request.options & MEMORY_SOURCE != 0 {
            "<mem>"
        } else {
            "<file>"
        });
    let label = match trace_safe_ascii_name(request.name) {
        Some(req_name) if !raw_path.is_empty() => format!("{archive}:{req_name}"),
        Some(req_name) => req_name,
        None => archive.to_owned(),
    };
    let mut ring = TRACE_RECENT_FILES.lock().unwrap_or_else(|e| e.into_inner());
    if ring.len() >= 32 {
        ring.pop_front();
    }
    ring.push_back((now_ms, label, request.source_size, kind_tag));
}

fn trace_record_completed_job(job: &Job, started: std::time::Instant) {
    if let Some(enq) = job.note.enqueued {
        let wait_dur = started.saturating_duration_since(enq);
        TRACE_QUEUE_WAIT_US.fetch_add(wait_dur.as_micros() as u64, Ordering::Relaxed);
        TRACE_MAX_REQ_WAIT_MS.fetch_max(wait_dur.as_millis() as u64, Ordering::Relaxed);
    }
    TRACE_COMPLETED_REQS.fetch_add(1, Ordering::Relaxed);
    TRACE_COMPLETED_BYTES.fetch_add(
        u64::from(job.request.destination_size.max(job.request.source_size)),
        Ordering::Relaxed,
    );
    maybe_record_trace_checkpoint(victory_gpu::trace_log::elapsed_ms());
}

/// Snapshots and deltas DirectStorage IO / decompression / queue counters over `window_ms`,
/// inspects live per-priority queue depths and GPU upload readiness, and formats active
/// archive/resource names from `TRACE_RECENT_FILES` within `[now_ms - window_ms - 50, now_ms]`.
pub fn take_trace_window_summary(window_ms: u64) -> String {
    let now_ms = victory_gpu::trace_log::elapsed_ms();
    let cur = current_trace_checkpoint(now_ms);
    let swapped_max_wait = TRACE_MAX_REQ_WAIT_MS.swap(0, Ordering::Relaxed);

    let (base, max_req_wait_ms) = {
        let mut guard = TRACE_CHECKPOINTS.lock().unwrap_or_else(|e| e.into_inner());
        let target_start = now_ms.saturating_sub(window_ms);
        let base_ckpt = guard
            .0
            .iter()
            .rev()
            .find(|c| c.at_ms <= target_start)
            .copied()
            .or_else(|| {
                if target_start > 0 {
                    guard.0.front().copied()
                } else {
                    None
                }
            })
            .unwrap_or_default();
        if guard.0.back().is_none_or(|c| c.at_ms < now_ms) {
            if guard.0.len() >= 512 {
                guard.0.pop_front();
            }
            guard.0.push_back(cur);
        }
        let max_wait = if swapped_max_wait > 0 {
            guard.1 = now_ms;
            guard.2 = swapped_max_wait;
            swapped_max_wait
        } else if now_ms.saturating_sub(guard.1) <= 25 {
            guard.2
        } else {
            0
        };
        (base_ckpt, max_wait)
    };

    let disk_ms = cur.disk_read_us.saturating_sub(base.disk_read_us) as f64 / 1000.0;
    let hdd_lock_ms = cur.hdd_lock_us.saturating_sub(base.hdd_lock_us) as f64 / 1000.0;
    let decomp_ms = cur.decomp_us.saturating_sub(base.decomp_us) as f64 / 1000.0;
    let qwait_ms = cur.queue_wait_us.saturating_sub(base.queue_wait_us) as f64 / 1000.0;
    let hits = cur.cache_hits.saturating_sub(base.cache_hits);
    let misses = cur.cache_misses.saturating_sub(base.cache_misses);
    let reqs = cur.completed_reqs.saturating_sub(base.completed_reqs);
    let done_mb = cur.completed_bytes.saturating_sub(base.completed_bytes) as f64 / (1024.0 * 1024.0);
    let refused = cur.staging_refused.saturating_sub(base.staging_refused);

    let mut prio_pend = [0u64; 3];
    let mut running_total = 0u64;
    let mut unsub_total = 0u64;
    let mut staged_mb = 0.0f64;
    let mut staging_mb = 0.0f64;
    if let Some(sched) = SCHEDULER_PEEK.get()
        && let Ok(lanes) = sched.lanes.try_lock()
    {
        staged_mb = lanes.staged as f64 / (1024.0 * 1024.0);
        staging_mb = lanes.staging as f64 / (1024.0 * 1024.0);
        for lane in lanes.lanes.values() {
            let pend = (lane.unsubmitted.len() + lane.reads.len() + lane.running.len()) as u64;
            prio_pend[lane.class.min(2)] += pend;
            running_total += lane.running.len() as u64;
            unsub_total += lane.unsubmitted.len() as u64;
        }
    }

    let wr = victory_gpu::world_readiness();

    let cutoff_ms = now_ms.saturating_sub(window_ms.saturating_add(50));
    let recent_items = {
        let ring = TRACE_RECENT_FILES.lock().unwrap_or_else(|e| e.into_inner());
        let mut grouped: Vec<(String, &'static str, u64, u32)> = Vec::new();
        for (ts, name, src_bytes, kind) in ring.iter() {
            if *ts < cutoff_ms {
                continue;
            }
            if let Some(entry) = grouped
                .iter_mut()
                .find(|(n, k, _, _)| n == name && *k == *kind)
            {
                entry.2 += u64::from(*src_bytes);
                entry.3 += 1;
            } else {
                grouped.push((name.clone(), *kind, u64::from(*src_bytes), 1));
            }
        }
        grouped.sort_unstable_by_key(|b| std::cmp::Reverse(b.2));
        if grouped.is_empty() {
            "none".to_owned()
        } else {
            grouped
                .into_iter()
                .take(4)
                .map(|(n, k, bytes, cnt)| {
                    if bytes >= 1024 * 1024 {
                        format!("{n}[{k}:{cnt}x/{:.2}MB]", bytes as f64 / (1024.0 * 1024.0))
                    } else {
                        format!("{n}[{k}:{cnt}x/{:.0}KB]", bytes as f64 / 1024.0)
                    }
                })
                .collect::<Vec<_>>()
                .join(",")
        }
    };

    format!(
        "disk_ms={disk_ms:.1}(hdd_lock_ms={hdd_lock_ms:.1}) bcpack_zlib_ms={decomp_ms:.1} ds_qwait_ms={qwait_ms:.1}(max_req_ms={max_req_wait_ms}) gpu_upload=[tex_due:{},tex_wait:{},mips_wait:{},tex_mb:{:.1},pso_comp:{},vram:{}/{}MB] ds_q=[low:{},norm:{},high:{}](run={running_total},unsub={unsub_total}) stage={staged_mb:.1}/{staging_mb:.0}MB(refused={refused}) done={reqs}({done_mb:.2}MB,cache={hits}/{}) resources={recent_items}",
        wr.heap_tex_due,
        wr.heap_tex_waiting,
        wr.levels_waiting,
        wr.tex_mb,
        wr.compiling,
        wr.vram_used_mb,
        wr.vram_budget_mb,
        prio_pend[0],
        prio_pend[1],
        prio_pend[2],
        hits + misses,
    )
}

fn on_rage_stream_freeze(ev: victory_loader::rage_hook::StreamFreezeEvent) {
    if !victory_gpu::trace_log::enabled() {
        return;
    }
    let summary = take_trace_window_summary(ev.wait_ms.round() as u64);
    victory_gpu::trace_log::emit(
        "T3",
        true,
        format!(
            "WHAT={} wait_ms={:.1} tid={} fn_rva={:#x} call_rva={:#x} present_frames={} | {summary}",
            ev.kind, ev.wait_ms, ev.tid, ev.fn_rva, ev.caller_rva, ev.present_frames
        ),
    );
}

/// Wires the `rage_hook` `T3` streaming-freeze callback once when `VICTORY_TRACE=1`.
pub fn ensure_trace_hooks_registered() {
    static REGISTERED: OnceLock<()> = OnceLock::new();
    let _ = REGISTERED.get_or_init(|| {
        victory_loader::rage_hook::register_stream_freeze_hook(on_rage_stream_freeze);
    });
}

static REAL_WAIT_SINGLE: AtomicUsize = AtomicUsize::new(0);
static REAL_WAIT_SINGLE_EX: AtomicUsize = AtomicUsize::new(0);
static REAL_WAIT_MULTI: AtomicUsize = AtomicUsize::new(0);
static REAL_WAIT_MULTI_EX: AtomicUsize = AtomicUsize::new(0);
static REAL_WAIT_ON_ADDRESS: AtomicUsize = AtomicUsize::new(0);
static REAL_SLEEP_CV_SRW: AtomicUsize = AtomicUsize::new(0);
static REAL_SLEEP_CV_CS: AtomicUsize = AtomicUsize::new(0);

std::thread_local! {
    static IN_MAIN_WAIT_TRACE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[inline]
fn run_traced_main_wait<R>(api_name: &'static str, call: impl FnOnce() -> R) -> R {
    use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    let main_tid = victory_loader::rage_hook::main_world_tid();
    // SAFETY: single TEB read (`gs:[0x48]`); worker threads exit immediately with zero overhead.
    if main_tid == 0 || unsafe { GetCurrentThreadId() } != main_tid {
        return call();
    }
    if IN_MAIN_WAIT_TRACE.with(|g| g.replace(true)) {
        return call();
    }
    let t0 = std::time::Instant::now();
    let out = call();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    if ms >= 200.0 {
        // SAFETY: preserving thread's Win32 LastError across stack walk and tracer snapshot.
        let saved_err = unsafe { GetLastError() };
        let (fn_rva, call_rva) = victory_loader::rage_hook::resolve_stack_title_rva();
        let summary = take_trace_window_summary(ms.round() as u64);
        victory_gpu::trace_log::emit(
            "T3",
            true,
            format!(
                "WHAT=MAIN_THREAD_STREAM_WAIT api={api_name} wait_ms={ms:.1} fn_rva={fn_rva:#x} call_rva={call_rva:#x} | {summary}"
            ),
        );
        // SAFETY: restoring saved Win32 LastError.
        unsafe { SetLastError(saved_err) };
    }
    IN_MAIN_WAIT_TRACE.with(|g| g.set(false));
    out
}

unsafe extern "system" fn traced_wait_for_single_object(handle: HANDLE, ms: u32) -> u32 {
    // SAFETY: `REAL_WAIT_SINGLE` holds the resolved `WaitForSingleObject` pointer.
    let real: unsafe extern "system" fn(HANDLE, u32) -> u32 =
        unsafe { std::mem::transmute(REAL_WAIT_SINGLE.load(Ordering::Acquire)) };
    run_traced_main_wait("WaitForSingleObject", || unsafe { real(handle, ms) })
}

unsafe extern "system" fn traced_wait_for_single_object_ex(
    handle: HANDLE,
    ms: u32,
    alertable: i32,
) -> u32 {
    // SAFETY: `REAL_WAIT_SINGLE_EX` holds the resolved `WaitForSingleObjectEx` pointer.
    let real: unsafe extern "system" fn(HANDLE, u32, i32) -> u32 =
        unsafe { std::mem::transmute(REAL_WAIT_SINGLE_EX.load(Ordering::Acquire)) };
    run_traced_main_wait("WaitForSingleObjectEx", || unsafe {
        real(handle, ms, alertable)
    })
}

unsafe extern "system" fn traced_wait_for_multiple_objects(
    count: u32,
    handles: *const HANDLE,
    wait_all: i32,
    ms: u32,
) -> u32 {
    // SAFETY: `REAL_WAIT_MULTI` holds the resolved `WaitForMultipleObjects` pointer.
    let real: unsafe extern "system" fn(u32, *const HANDLE, i32, u32) -> u32 =
        unsafe { std::mem::transmute(REAL_WAIT_MULTI.load(Ordering::Acquire)) };
    run_traced_main_wait("WaitForMultipleObjects", || unsafe {
        real(count, handles, wait_all, ms)
    })
}

unsafe extern "system" fn traced_wait_for_multiple_objects_ex(
    count: u32,
    handles: *const HANDLE,
    wait_all: i32,
    ms: u32,
    alertable: i32,
) -> u32 {
    // SAFETY: `REAL_WAIT_MULTI_EX` holds the resolved `WaitForMultipleObjectsEx` pointer.
    let real: unsafe extern "system" fn(u32, *const HANDLE, i32, u32, i32) -> u32 =
        unsafe { std::mem::transmute(REAL_WAIT_MULTI_EX.load(Ordering::Acquire)) };
    run_traced_main_wait("WaitForMultipleObjectsEx", || unsafe {
        real(count, handles, wait_all, ms, alertable)
    })
}

unsafe extern "system" fn traced_wait_on_address(
    address: *const c_void,
    compare: *const c_void,
    size: usize,
    ms: u32,
) -> i32 {
    // SAFETY: `REAL_WAIT_ON_ADDRESS` holds the resolved `WaitOnAddress` pointer.
    let real: unsafe extern "system" fn(*const c_void, *const c_void, usize, u32) -> i32 =
        unsafe { std::mem::transmute(REAL_WAIT_ON_ADDRESS.load(Ordering::Acquire)) };
    run_traced_main_wait("WaitOnAddress", || unsafe {
        real(address, compare, size, ms)
    })
}

unsafe extern "system" fn traced_sleep_condition_variable_srw(
    cv: *mut c_void,
    srw: *mut c_void,
    ms: u32,
    flags: u32,
) -> i32 {
    // SAFETY: `REAL_SLEEP_CV_SRW` holds the resolved `SleepConditionVariableSRW` pointer.
    let real: unsafe extern "system" fn(*mut c_void, *mut c_void, u32, u32) -> i32 =
        unsafe { std::mem::transmute(REAL_SLEEP_CV_SRW.load(Ordering::Acquire)) };
    run_traced_main_wait("SleepConditionVariableSRW", || unsafe {
        real(cv, srw, ms, flags)
    })
}

unsafe extern "system" fn traced_sleep_condition_variable_cs(
    cv: *mut c_void,
    cs: *mut c_void,
    ms: u32,
) -> i32 {
    // SAFETY: `REAL_SLEEP_CV_CS` holds the resolved `SleepConditionVariableCS` pointer.
    let real: unsafe extern "system" fn(*mut c_void, *mut c_void, u32) -> i32 =
        unsafe { std::mem::transmute(REAL_SLEEP_CV_CS.load(Ordering::Acquire)) };
    run_traced_main_wait("SleepConditionVariableCS", || unsafe { real(cv, cs, ms) })
}

/// Wraps the 7 Win32 thread-blocking wait imports for Tracer `T3` when `VICTORY_TRACE=1`.
pub fn trace_wait_import(name: &str, ours: usize) -> usize {
    if !victory_gpu::trace_log::enabled() || ours == 0 {
        return ours;
    }
    ensure_trace_hooks_registered();
    let bind = |slot: &AtomicUsize, wrapper: usize| -> usize {
        if ours != wrapper {
            let _ = slot.compare_exchange(0, ours, Ordering::Release, Ordering::Relaxed);
        }
        wrapper
    };
    match name {
        "WaitForSingleObject" => bind(
            &REAL_WAIT_SINGLE,
            traced_wait_for_single_object as *const () as usize,
        ),
        "WaitForSingleObjectEx" => bind(
            &REAL_WAIT_SINGLE_EX,
            traced_wait_for_single_object_ex as *const () as usize,
        ),
        "WaitForMultipleObjects" => bind(
            &REAL_WAIT_MULTI,
            traced_wait_for_multiple_objects as *const () as usize,
        ),
        "WaitForMultipleObjectsEx" => bind(
            &REAL_WAIT_MULTI_EX,
            traced_wait_for_multiple_objects_ex as *const () as usize,
        ),
        "WaitOnAddress" => bind(
            &REAL_WAIT_ON_ADDRESS,
            traced_wait_on_address as *const () as usize,
        ),
        "SleepConditionVariableSRW" => bind(
            &REAL_SLEEP_CV_SRW,
            traced_sleep_condition_variable_srw as *const () as usize,
        ),
        "SleepConditionVariableCS" => bind(
            &REAL_SLEEP_CV_CS,
            traced_sleep_condition_variable_cs as *const () as usize,
        ),
        _ => ours,
    }
}

#[cfg(windows)]
fn total_ram_gib() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        // SAFETY: MEMORYSTATUSEX is a plain Win32 POD struct.
        ..unsafe { std::mem::zeroed() }
    };
    // SAFETY: `dwLength` is initialized to the struct size and Windows fills the buffer.
    (unsafe { GlobalMemoryStatusEx(&mut mem) } != 0 && mem.ullTotalPhys > 0)
        .then_some(mem.ullTotalPhys >> 30)
}

#[cfg(not(windows))]
fn total_ram_gib() -> Option<u64> {
    None
}

/// Physical-RAM worker tiers matching `larp-main` v1.2.1 `#1549` and `ls_make::memory_cap`:
/// bounds unset `VICTORY_DSTORAGE_WORKERS` (4 at <=16 GiB, 6 at <=24 GiB, 12 at <=32 GiB,
/// 16 at <=64 GiB, 24 above, 8 if unknown; `ullTotalPhys >> 30` rounds down so 16/24/32/64 GiB
/// hosts report 15/23/31/63 GiB) to prevent thread/allocator pressure alongside D3D12 PSO
/// compilation. Explicit `VICTORY_DSTORAGE_WORKERS` stays uncapped by RAM (`clamp(1, 64)`).
fn memory_cap(ram_gib: Option<u64>) -> usize {
    match ram_gib {
        Some(gb) if gb <= 16 => 4,
        Some(gb) if gb <= 24 => 6,
        Some(gb) if gb <= 32 => 12,
        Some(gb) if gb <= 64 => 16,
        Some(_) => 24,
        None => 8,
    }
}

fn dstorage_workers_for(ram_gib: Option<u64>, parallelism: usize) -> usize {
    parallelism.max(1).min(memory_cap(ram_gib))
}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Scheduler> = OnceLock::new();
    static STARTED: OnceLock<bool> = OnceLock::new();
    let scheduler = SCHEDULER.get_or_init(|| {
        let initial_staging = std::env::var("VICTORY_DSTORAGE_STAGING_MB")
            .ok()
            .and_then(|v| dstorage_staging_override_mb_from(Some(&v)))
            .map_or(STAGING, |mb| mb << 20);
        tracing::info!(
            staging_bytes = initial_staging,
            staging_mb = initial_staging >> 20,
            "dstorage: scheduler staging cap initialized (VICTORY_DSTORAGE_STAGING_MB)"
        );
        Scheduler {
            lanes: Mutex::new(Lanes {
                lanes: HashMap::new(),
                next_id: 0,
                next_seq: 0,
                staged: 0,
                staging: initial_staging,
                starved: false,
                blocked: None,
                clock: [0; 3],
                now: 0,
                lane_now: [0; 3],
                done: Default::default(),
                refused: 0,
                bcpack: Default::default(),
                since: None,
                running_since: HashMap::new(),
                soft_bg_window_start: None,
                soft_bg_window_bytes: 0,
                soft_c0_window_bytes: 0,
                running_bg: 0,
                running_c0: 0,
                destinations: Default::default(),
                queued_reqs: 0,
                queued_bytes: 0,
            }),
            work: Condvar::new(),
            finished: Condvar::new(),
        }
    });
    let started = STARTED.get_or_init(|| {
        // As many workers as processors, those of the half that is not the frame's where the
        // process was placed (`VICTORY_DSTORAGE_WORKERS=<n>`: that many, clamped 1..=64; unset
        // capped by physical RAM via `#1549` `dstorage_workers_for`), below normal priority
        // (`VICTORY_DSTORAGE_PRIORITY=<-2..2>`, 0: normal, as before 2026-11-27).
        let prio_mode = prio_hdd_mode();
        let ram_gib = total_ram_gib();
        let ram_cap = memory_cap(ram_gib);
        let number = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<i32>().ok());
        let base_cores = if prio_mode == PrioHddMode::Full {
            victory_gpu::off_the_frames_cores().max(8)
        } else {
            victory_gpu::off_the_frames_cores()
        };
        let workers = match number("VICTORY_DSTORAGE_WORKERS") {
            Some(n) if n > 0 => (n as usize).clamp(1, 64),
            _ => dstorage_workers_for(ram_gib, base_cores),
        };
        let prio_env = std::env::var("VICTORY_DSTORAGE_PRIORITY").ok();
        let priority = match prio_env.as_deref() {
            None if prio_mode == PrioHddMode::Full => 0,
            val => dstorage_worker_priority_from(val),
        };
        let started = (0..workers)
            .filter(|&i| {
                let hdd_policy = match prio_mode {
                    PrioHddMode::Off => HddMissPolicy::Any,
                    PrioHddMode::Soft => {
                        if i == 0 || workers == 1 {
                            HddMissPolicy::Any
                        } else if i == 1 && workers >= 3 {
                            HddMissPolicy::UrgentOnly
                        } else {
                            HddMissPolicy::None
                        }
                    }
                    PrioHddMode::Full => {
                        if i < 2 {
                            HddMissPolicy::Any
                        } else {
                            HddMissPolicy::None
                        }
                    }
                };
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(move || {
                        #[cfg(windows)]
                        victory_gpu::keep_off_the_frames_cores("dstorage");
                        #[cfg(windows)]
                        {
                            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
                            // SAFETY: sets this worker thread's own Win32 priority (including `0` = `THREAD_PRIORITY_NORMAL`).
                            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
                        }
                        work(scheduler, prio_mode, hdd_policy)
                    })
                    .is_ok()
            })
            .count();
        if started == 0 {
            tracing::warn!("dstorage: no worker thread could start");
            return false;
        }
        tracing::info!(
            workers = started,
            ram_gib = ?ram_gib,
            ram_cap,
            priority,
            prio_hdd = ?prio_mode,
            "dstorage: workers (VICTORY_DSTORAGE_WORKERS, VICTORY_DSTORAGE_PRIORITY, VICTORY_DSTORAGE_PRIO_HDD)"
        );
        if victory_gpu::stream_prefetch_enabled() {
            let _ = coll_prio_enabled();
            let _ = veh_ped_prio_enabled();
        }
        stuck::watch(scheduler);
        let _ = SCHEDULER_PEEK.set(scheduler);
        #[cfg(windows)]
        {
            victory_gpu::register_dstorage_pending_fn(pending_requests);
            if victory_gpu::trace_log::enabled() {
                ensure_trace_hooks_registered();
            }
        }
        true
    });
    started.then_some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The walls trace (`VICTORY_WALLS_TRACE`): 0 or unset: off; 1: a line for
/// every read request that fails, with its file; 2: for every request (the
/// list of a launch's reads, by file and offset, is what a launch with the
/// first room's walls and one without are compared by).
fn walls_trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_WALLS_TRACE").ok().and_then(|v| v.trim().parse::<u8>().ok()).unwrap_or(0)
    })
}

/// The files opened, by the address of our file object, with their paths
/// (for the walls trace: a request names its file by that address).
static WALLS_FILES: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

/// The walls trace's line for a request that is done.
fn walls_request(request: &Request, result: &Result<(), HRESULT>, started: std::time::Instant) {
    let level = walls_trace();
    if level == 0 || (level == 1 && result.is_ok()) {
        return;
    }
    let file = if request.options & MEMORY_SOURCE != 0 {
        "memory".to_string()
    } else {
        let files = WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner());
        let source = request.source as usize;
        files.iter().find(|f| f.0 == source).map_or_else(|| "?".to_string(), |f| f.1.clone())
    };
    let hr = match result {
        Ok(()) => 0,
        Err(hr) => *hr as u32,
    };
    tracing::info!(
        file,
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        to_pages = request.options & PAGE_DESTINATION != 0,
        options = format_args!("{:#x}", request.options),
        ms = started.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        hr = format_args!("{hr:#010x}"),
        "walls trace: a read request is done"
    );
}

/// The stuck watch (`VICTORY_DSTORAGE_STUCK_MS=<n>`, off by default): once a
/// second, every command older than n ms is named once, with the stage it
/// sits in, and again with its whole age when it moves on. Stages: enqueued
/// and not submitted by the title, submitted and not started (with what
/// holds the start back), running, and a status entry held behind earlier
/// reads of its queue (entries are written in submit order).
mod stuck {
    use super::*;
    use std::collections::HashSet;

    pub(super) fn limit() -> u64 {
        static MS: OnceLock<u64> = OnceLock::new();
        *MS.get_or_init(|| {
            std::env::var("VICTORY_DSTORAGE_STUCK_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
        })
    }

    pub(super) fn on() -> bool {
        limit() > 0
    }

    /// A running read, as the watch names it.
    pub(super) struct Started {
        since: std::time::Instant,
        /// The file's name, without its folders.
        file: String,
        offset: u64,
        source: u32,
        destination: u32,
        options: u64,
    }

    impl Started {
        pub(super) fn new(request: &Request) -> Started {
            let file = if request.options & MEMORY_SOURCE != 0 {
                "memory".to_owned()
            } else {
                let files = WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner());
                let source = request.source as usize;
                files.iter().find(|f| f.0 == source).map_or_else(
                    || "?".to_owned(),
                    |f| f.1.rsplit(['\\', '/']).next().unwrap_or(&f.1).to_owned(),
                )
            };
            Started {
                since: std::time::Instant::now(),
                file,
                offset: request.offset,
                source: request.source_size,
                destination: request.destination_size,
                options: request.options,
            }
        }
    }

    fn ms(t: Option<std::time::Instant>) -> u64 {
        t.map_or(0, |t| t.elapsed().as_millis() as u64)
    }

    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    enum Stage {
        Unsubmitted,
        Unstarted,
        Running,
        Unwritten,
    }

    pub(super) fn watch(scheduler: &'static Scheduler) {
        if !on() {
            return;
        }
        let limit = limit();
        tracing::info!(ms = limit, "dstorage: stuck watch (VICTORY_DSTORAGE_STUCK_MS)");
        let _ = std::thread::Builder::new().name("dstorage stuck".into()).spawn(move || {
            // Queue, sequence number (0 for the unsubmitted list), stage:
            // when it got there.
            let mut named: HashMap<(u64, u64, Stage), std::time::Instant> = HashMap::new();
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                let mut seen = HashSet::new();
                let lanes = scheduler.lock();
                let mut name = |key: (u64, u64, Stage), age: u64, say: &dyn Fn(u64)| {
                    seen.insert(key);
                    if age >= limit && !named.contains_key(&key) {
                        let now = std::time::Instant::now();
                        named.insert(key, now.checked_sub(std::time::Duration::from_millis(age)).unwrap_or(now));
                        say(age);
                    }
                };
                for (&id, lane) in &lanes.lanes {
                    if let Some(first) = lane.unsubmitted.first() {
                        let age = match first {
                            Command::Read(read) => ms(read.note.enqueued),
                            Command::Status(status) => stream_log::now().saturating_sub(status.enqueued),
                            // (No time is kept for these.)
                            Command::Signal(_) | Command::Event(_) => 0,
                        };
                        let statuses = lane.unsubmitted.iter().filter(|c| matches!(c, Command::Status(_))).count();
                        name((id, 0, Stage::Unsubmitted), age, &|age| {
                            tracing::warn!(
                                queue = id,
                                ms = age,
                                commands = lane.unsubmitted.len(),
                                statuses,
                                capacity = lane.capacity,
                                "dstorage stuck: commands enqueued and not submitted"
                            )
                        });
                    }
                    if let Some((seq, Read { request, note, .. })) = lane.reads.front() {
                        let (seq, request, note) = (*seq, *request, *note);
                        name((id, seq, Stage::Unstarted), ms(note.submitted), &|age| {
                            tracing::warn!(
                                queue = id,
                                seq,
                                ms = age,
                                waiting = lane.reads.len(),
                                class = lane.class,
                                staged = lanes.staged,
                                staging = lanes.staging,
                                need = staging_bytes(&request),
                                running = lanes.running_since.len(),
                                "dstorage stuck: a read submitted and not started"
                            )
                        });
                    }
                    if let Some(&(seq, ref notice)) = lane.statuses.front() {
                        let (enqueued, index) = match notice {
                            Mark::Status(status) => (status.enqueued, Some(status.index)),
                            Mark::Signal(_) | Mark::Event(_) => (stream_log::now(), None),
                        };
                        let before = lane.reads.front().map(|r| r.0).into_iter().chain(lane.running.keys().next().copied()).min();
                        name((id, seq, Stage::Unwritten), stream_log::now().saturating_sub(enqueued), &|age| {
                            tracing::warn!(
                                queue = id,
                                seq,
                                ms = age,
                                index = ?index,
                                held_by = before,
                                unstarted = lane.reads.len(),
                                running = lane.running.len(),
                                "dstorage stuck: a status entry not written, earlier reads not done"
                            )
                        });
                    }
                }
                for (&(id, seq), read) in &lanes.running_since {
                    name((id, seq, Stage::Running), ms(Some(read.since)), &|age| {
                        tracing::warn!(
                            queue = id,
                            seq,
                            ms = age,
                            file = read.file.as_str(),
                            offset = read.offset,
                            source = read.source,
                            destination = read.destination,
                            options = format_args!("{:x}", read.options),
                            "dstorage stuck: a read running"
                        )
                    });
                }
                drop(lanes);
                named.retain(|key, since| {
                    let still = seen.contains(key);
                    if !still {
                        let stage = match key.2 {
                            Stage::Unsubmitted => "not submitted",
                            Stage::Unstarted => "not started",
                            Stage::Running => "running",
                            Stage::Unwritten => "status not written",
                        };
                        tracing::warn!(queue = key.0, seq = key.1, ms = since.elapsed().as_millis() as u64, stage, "dstorage stuck: moved on");
                    }
                    still
                });
            }
        });
    }
}

/// The streaming log (`VICTORY_DSTORAGE_LOG=<file>`): a line for every
/// request (`R`: queue, number, file, offset, source bytes, destination
/// bytes, options, when enqueued, submitted, started, done, result), every
/// status entry written (`S`: array, number, when enqueued, when written),
/// the title's first look at it after (`P`: array, when written, when
/// seen), every file opened (`F`), and each second what the title's mapping
/// calls cost (`M`, `xmem::map_costs`). Times are milliseconds since the
/// Unix epoch.
pub(crate) mod stream_log {
    use super::*;
    use std::io::Write;

    type Log = Mutex<std::io::BufWriter<std::fs::File>>;

    fn log() -> Option<&'static Log> {
        static LOG: OnceLock<Option<Log>> = OnceLock::new();
        LOG.get_or_init(|| {
            let path = std::env::var_os("VICTORY_DSTORAGE_LOG")?;
            let file = std::fs::File::create(&path).ok()?;
            std::thread::spawn(|| {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    if let Some(costs) = super::super::xmem::map_costs() {
                        line(format_args!("M\t{}\t{costs}", now()));
                    }
                    if let Some(log) = log() {
                        let _ = log.lock().unwrap_or_else(|e| e.into_inner()).flush();
                    }
                }
            });
            Some(Mutex::new(std::io::BufWriter::with_capacity(1 << 20, file)))
        })
        .as_ref()
    }

    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_LOG").is_some())
    }

    /// Milliseconds since the Unix epoch.
    pub(super) fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_millis() as u64)
    }

    pub(super) fn line(text: std::fmt::Arguments) {
        if let Some(log) = log() {
            let _ = writeln!(log.lock().unwrap_or_else(|e| e.into_inner()), "{text}");
        }
    }

    pub(super) fn request(job: &Job, started: std::time::Instant, result: &Result<(), HRESULT>) {
        if !on() {
            return;
        }
        let now = now();
        let ago = |t: Option<std::time::Instant>| now - t.map_or(0, |t| t.elapsed().as_millis() as u64);
        let r = &job.request;
        line(format_args!(
            "R\t{}\t{}\t{:x}\t{}\t{}\t{}\t{:x}\t{}\t{}\t{}\t{now}\t{:x}",
            job.lane,
            job.seq,
            r.source as usize,
            r.offset,
            r.source_size,
            r.destination_size,
            r.options,
            ago(job.note.enqueued),
            ago(job.note.submitted),
            ago(Some(started)),
            result.err().unwrap_or(0)
        ));
    }
}

const RAW_HDD_CACHE_MAX_BYTES: u32 = 256 * 1024;
const FAST_SCAN_WINDOW: usize = 64;

fn request_cache_key(
    files: &Files,
    request: &Request,
    allow_raw_hdd: bool,
) -> Option<super::bcpack_cache::CacheKey> {
    if request.options & MEMORY_SOURCE != 0 || files.cache_id == 0 {
        return None;
    }
    let options = request.options;
    if options & (ZLIB | BCPACK) == 0 {
        if !allow_raw_hdd
            || !files.is_hdd
            || request.source_size == 0
            || request.source_size > RAW_HDD_CACHE_MAX_BYTES
            || request.source_size > request.destination_size
        {
            return None;
        }
        return Some(super::bcpack_cache::CacheKey {
            file_id: files.cache_id,
            offset: request.offset,
            source_size: request.source_size,
            dest_size: request.source_size,
            transform: 0,
            intermediate_size: 0,
        });
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    Some(super::bcpack_cache::CacheKey {
        file_id: files.cache_id,
        offset: request.offset,
        source_size: request.source_size,
        dest_size: request.destination_size,
        transform: (options & (ZLIB | BCPACK)) as u32
            | if bc != 0 && victory_formats::bcpack::wd1_bcpack_fix_enabled() {
                1 << 16
            } else {
                0
            },
        intermediate_size: request.intermediate_size,
    })
}

/// Fast read-only classifier: returns `true` when `request` will NOT miss to a
/// spinning HDD (`MEMORY_SOURCE`, null/invalid source, SSD file, 0-byte read, or
/// O(1) RAM index hit in `BcpackCache` for compressed or `<= 256 KiB` raw chunks).
fn request_is_fast_no_hdd_with_cache(
    request: &Request,
    ssd_cache: Option<&super::bcpack_cache::BcpackCache>,
) -> bool {
    if request.options & MEMORY_SOURCE != 0 || request.source.is_null() {
        return true;
    }
    if request.options & !(ZLIB | BCPACK | PAGE_DESTINATION | MEMORY_SOURCE) != 0 {
        return true;
    }
    // SAFETY: a file object we created; the title keeps it open until completion.
    let files = &unsafe { &*request.source.cast::<Instance<File>>() }.state.files;
    if !files.is_hdd || request.source_size == 0 {
        return true;
    }
    ssd_cache
        .zip(request_cache_key(files, request, true))
        .is_some_and(|(cache, key)| cache.lookup(&key).is_some())
}

#[inline]
fn request_is_fast_no_hdd(request: &Request) -> bool {
    request_is_fast_no_hdd_with_cache(request, super::bcpack_cache::BcpackCache::global())
}

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler, prio_mode: PrioHddMode, hdd_policy: HddMissPolicy) {
    let bg_conc = soft_bg_concurrency();
    let bg_bytes = soft_bg_bytes_per_window();
    let prefetch_on = victory_gpu::stream_prefetch_enabled();
    let mut lanes = scheduler.lock();
    loop {
        let (next, retry_after) = match prio_mode {
            PrioHddMode::Off if prefetch_on => lanes.start_for_soft_with_policy(
                hdd_policy,
                std::time::Instant::now(),
                bg_conc,
                bg_bytes,
            ),
            PrioHddMode::Off => (lanes.start(), None),
            PrioHddMode::Full => (lanes.start_for(hdd_policy != HddMissPolicy::None), None),
            PrioHddMode::Soft => lanes.start_for_soft_with_policy(
                hdd_policy,
                std::time::Instant::now(),
                bg_conc,
                bg_bytes,
            ),
        };
        let Some(job) = next else {
            lanes = match retry_after {
                Some(wait_dur) => scheduler
                    .work
                    .wait_timeout(lanes, wait_dur)
                    .unwrap_or_else(|e| e.into_inner())
                    .0,
                None => scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner()),
            };
            continue;
        };
        drop(lanes);
        let started = std::time::Instant::now();
        let trace_on = victory_gpu::trace_log::enabled();
        if trace_on {
            trace_record_recent_request(&job.request);
        }
        let traced = Traced::start(&job);
        let reading = victory_gpu::timeline::span("streaming: a request");
        let mut job = job;
        let result = {
            #[cfg(windows)]
            let refused = matches!(job.into, Some(victory_gpu::mips::Destination::Refused));
            #[cfg(not(windows))]
            let refused = false;
            if refused {
                Err(E_INVALIDARG)
            } else {
                let _class_guard = (prio_mode.is_on() || prefetch_on).then(|| JobClassGuard::enter(job.class));
                #[cfg(windows)]
                let _mips_guard = matches!(job.into, Some(victory_gpu::mips::Destination::Buffer(_)))
                    .then(MipsBufferGuard::enter);
                execute(&job.request)
            }
        };
        reading.end();
        // #1549: release source staging budget before synchronous mip landing so another
        // queued read can enter staging without waiting on GPU upload scheduling.
        #[cfg(windows)]
        if matches!(job.into, Some(victory_gpu::mips::Destination::Buffer(_))) && job.staging > 0 {
            let mut lanes = scheduler.lock();
            lanes.release_staging(&mut job);
            if std::mem::take(&mut lanes.starved) {
                scheduler.work.notify_all();
            }
        }
        // S5 (`mips`): detile and queue mip handle upload BEFORE writing the
        // title's status entry (`lanes.finish`), releasing the buffer hold.
        #[cfg(windows)]
        if let Some(into) = job.into.take() {
            victory_gpu::mips::landed(into, result.is_ok());
        }
        if trace_on {
            trace_record_completed_job(&job, started);
        }
        walls_request(&job.request, &result, started);
        stream_log::request(&job, started, &result);
        if let Some(traced) = traced {
            traced.end(&job, &result);
        }
        lanes = scheduler.lock();
        lanes.finish(&job, result);
        lanes.count(&job, started);
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

impl Lanes {
    /// Counts a finished request; every 5 s a debug line sums them up.
    fn count(&mut self, job: &Job, started: std::time::Instant) {
        let (requests, bytes, busy) = &mut self.done;
        *requests += 1;
        *bytes += u64::from(job.request.destination_size);
        *busy += started.elapsed();
        if job.request.options & BCPACK != 0 {
            self.bcpack.0 += u64::from(job.request.destination_size);
            self.bcpack.1 += started.elapsed();
        }
        maybe_log_prio_class_stats();
        let since = *self.since.get_or_insert(started);
        let elapsed = since.elapsed();
        if elapsed.as_secs() >= 5 {
            let waiting: usize = self.lanes.values().map(|l| l.reads.len()).sum();
            let reading = READING.swap(0, Ordering::Relaxed) as f64 / 1e9;
            tracing::debug!(
                requests = *requests,
                mb_per_s = format_args!("{:.1}", *bytes as f64 / elapsed.as_secs_f64() / 1e6),
                busy_workers = format_args!("{:.2}", busy.as_secs_f64() / elapsed.as_secs_f64()),
                reading_workers = format_args!("{:.2}", reading / elapsed.as_secs_f64()),
                staging_waits = std::mem::take(&mut self.refused),
                bcpack_mb = self.bcpack.0 / 1_000_000,
                bcpack_workers = format_args!("{:.2}", self.bcpack.1.as_secs_f64() / elapsed.as_secs_f64()),
                waiting,
                dsq_full_waits = DSQ_FULL_WAITS.load(Ordering::Relaxed),
                dsq_mark_overflows = DSQ_MARK_OVERFLOWS.load(Ordering::Relaxed),
                "dstorage: last {:.1} s",
                elapsed.as_secs_f64()
            );
            self.done = Default::default();
            self.bcpack = Default::default();
            self.since = None;
        }
    }

    fn pop_job_at(&mut self, id: u64, class: usize, idx: usize, staging: u64) -> Option<Job> {
        let lane = self.lanes.get_mut(&id)?;
        let (seq, Read { request, note, effective_class, #[cfg(windows)] into }) = lane.reads.remove(idx)?;
        let count_class = effective_class.map_or(lane.class, usize::from).min(2);
        lane.class_counts[count_class] = lane.class_counts[count_class].saturating_sub(1);
        let eff_class = effective_class.map_or(class, usize::from).min(2);
        lane.running.insert(seq, request.address_destination());
        if eff_class < 2 {
            self.running_bg += 1;
            if eff_class == 0 {
                self.running_c0 += 1;
            }
        }
        if stuck::on() {
            self.running_since
                .insert((id, seq), stuck::Started::new(&request));
        }
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[eff_class];
        self.clock[eff_class] += size * COST[eff_class];
        self.lane_now[eff_class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            class: eff_class as u8,
            request,
            note,
            staging,
            #[cfg(windows)]
            into,
        })
    }

    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes, if the staging buffer
    /// has room for it (or nothing else holds any). If the winning lane's
    /// front request exceeds remaining staging, allows up to `MAX_HOL_BYPASS`
    /// smaller front requests from other lanes to bypass, then pauses bypasses
    /// until in-flight staging drains enough for the blocked winner (or
    /// `staged == 0` for oversized requests) (`larp-main` v1.2.1 `#1549`).
    fn start(&mut self) -> Option<Job> {
        if let Some(blocked) = self.blocked {
            let still_front = self
                .lanes
                .get(&blocked.lane)
                .and_then(|l| l.reads.front())
                .is_some_and(|(seq, _)| *seq == blocked.seq);
            if !still_front {
                self.blocked = None;
            }
        }

        let clock = self.clock;
        let staged = self.staged;
        let staging = self.staging;
        let key = |l: &Lane, seq: u64| (clock[l.class], l.class, l.clock, seq);
        let fits = |bytes: u64| staged == 0 || staged.saturating_add(bytes) <= staging;

        let (_, winner_id, winner_seq, winner_staging) = self
            .lanes
            .iter()
            .filter_map(|(&id, l)| {
                let (seq, Read { request, .. }) = l.reads.front()?;
                Some((key(l, *seq), id, *seq, staging_bytes(request)))
            })
            .min_by_key(|&(k, _, _, _)| k)?;

        let (id, job_staging) = if fits(winner_staging) {
            if self.blocked.is_some_and(|b| b.seq == winner_seq) {
                self.blocked = None;
            }
            (winner_id, winner_staging)
        } else {
            // Preserve accumulated bypasses if another blocked leader takes
            // over while `staged > 0` so alternating leaders cannot starve.
            let bypasses = self.blocked.map_or(0, |b| b.bypasses);
            if self.blocked.is_none_or(|b| b.seq != winner_seq) {
                self.blocked = Some(BlockedWinner {
                    lane: winner_id,
                    seq: winner_seq,
                    bypasses,
                });
            }
            if bypasses >= MAX_HOL_BYPASS {
                self.starved = true;
                self.refused += 1;
                if victory_gpu::trace_log::enabled() {
                    TRACE_STAGING_REFUSED.fetch_add(1, Ordering::Relaxed);
                }
                return None;
            }
            let Some((bypass_id, bypass_staging)) = self
                .lanes
                .iter()
                .filter_map(|(&id, l)| {
                    let (seq, Read { request, .. }) = l.reads.front()?;
                    let st = staging_bytes(request);
                    fits(st).then_some((key(l, *seq), id, st))
                })
                .min_by_key(|&(k, _, _)| k)
                .map(|(_, id, st)| (id, st))
            else {
                self.starved = true;
                self.refused += 1;
                if victory_gpu::trace_log::enabled() {
                    TRACE_STAGING_REFUSED.fetch_add(1, Ordering::Relaxed);
                }
                return None;
            };
            if let Some(blocked) = &mut self.blocked {
                blocked.bypasses += 1;
            }
            (bypass_id, bypass_staging)
        };
        let class = self.lanes.get(&id)?.class;
        self.pop_job_at(id, class, 0, job_staging)
    }

    fn clear_stale_blocked(&mut self) {
        if let Some(blocked) = self.blocked {
            let still_queued = self
                .lanes
                .get(&blocked.lane)
                .is_some_and(|l| l.reads.iter().any(|(seq, _)| *seq == blocked.seq));
            if !still_queued {
                self.blocked = None;
            }
        }
    }

    /// Priority-aware job selection for `VICTORY_DSTORAGE_PRIO_HDD=1`:
    /// - `allow_hdd_miss` (`i < 2`): strict priority `2 -> 1 -> 0` across classes,
    ///   preferring an HDD-miss request within the highest non-empty class so the
    ///   disk starts seeking immediately while fast workers drain fast jobs, falling
    ///   back to the front fitting request of that same class before lower classes.
    /// - `!allow_hdd_miss` (`i >= 2`): scans classes `2 -> 1 -> 0` up to `64` queued
    ///   reads per lane, starting only requests where `request_is_fast_no_hdd` is
    ///   true so SSD cache hits, `MEMORY_SOURCE`, and SSD reads never block on HDD.
    fn start_for(&mut self, allow_hdd_miss: bool) -> Option<Job> {
        let mut saw_staging_blocked = false;
        let mut class_lanes: Vec<(u64, u64, u64)> = Vec::new();

        for class in [2usize, 1, 0] {
            class_lanes.clear();
            for (&id, lane) in &self.lanes {
                if lane.class == class
                    && let Some(&(front_seq, _)) = lane.reads.front()
                {
                    class_lanes.push((lane.clock, front_seq, id));
                }
            }
            if class_lanes.is_empty() {
                continue;
            }
            class_lanes.sort_unstable();

            if allow_hdd_miss {
                for &(_, _, id) in &class_lanes {
                    let Some(lane) = self.lanes.get(&id) else {
                        continue;
                    };
                    let mut picked: Option<(usize, u64)> = None;
                    for (idx, (_, read)) in lane.reads.iter().take(FAST_SCAN_WINDOW).enumerate() {
                        if request_is_fast_no_hdd(&read.request) {
                            continue;
                        }
                        let staging = staging_bytes(&read.request);
                        if self.staged > 0 && self.staged + staging > self.staging {
                            saw_staging_blocked = true;
                            continue;
                        }
                        picked = Some((idx, staging));
                        break;
                    }
                    if let Some((idx, staging)) = picked {
                        return self.pop_job_at(id, class, idx, staging);
                    }
                }
                for &(_, _, id) in &class_lanes {
                    let Some(lane) = self.lanes.get(&id) else {
                        continue;
                    };
                    let mut picked: Option<(usize, u64)> = None;
                    for (idx, (_, read)) in lane.reads.iter().take(FAST_SCAN_WINDOW).enumerate() {
                        let staging = staging_bytes(&read.request);
                        if self.staged > 0 && self.staged + staging > self.staging {
                            saw_staging_blocked = true;
                            continue;
                        }
                        picked = Some((idx, staging));
                        break;
                    }
                    if let Some((idx, staging)) = picked {
                        return self.pop_job_at(id, class, idx, staging);
                    }
                }
                break;
            } else {
                for &(_, _, id) in &class_lanes {
                    let Some(lane) = self.lanes.get(&id) else {
                        continue;
                    };
                    let mut picked: Option<(usize, u64)> = None;
                    for (idx, (_, read)) in lane.reads.iter().take(FAST_SCAN_WINDOW).enumerate() {
                        if !request_is_fast_no_hdd(&read.request) {
                            continue;
                        }
                        let staging = staging_bytes(&read.request);
                        if self.staged > 0 && self.staged + staging > self.staging {
                            saw_staging_blocked = true;
                            continue;
                        }
                        picked = Some((idx, staging));
                        break;
                    }
                    if let Some((idx, staging)) = picked {
                        return self.pop_job_at(id, class, idx, staging);
                    }
                }
                if saw_staging_blocked {
                    break;
                }
            }
        }

        if saw_staging_blocked {
            self.starved = true;
            self.refused += 1;
            if victory_gpu::trace_log::enabled() {
                TRACE_STAGING_REFUSED.fetch_add(1, Ordering::Relaxed);
            }
        }
        None
    }

    /// Soft priority selection (`VICTORY_DSTORAGE_PRIO_HDD=soft`):
    /// - Urgent `class == 2` jobs run without concurrency or byte-window throttling.
    /// - Non-urgent `class < 2` jobs are capped to `max_bg_running` concurrent in-flight
    ///   jobs and `bg_cap_bytes` per `SOFT_BG_WINDOW` (`50 ms`), returning `Some(wait_dur)`
    ///   when queued work is held back only by the active `50 ms` window so workers wake
    ///   promptly on window rollover without spinning.
    #[cfg_attr(not(test), allow(dead_code))]
    fn start_for_soft(
        &mut self,
        allow_hdd_miss: bool,
        now: std::time::Instant,
        max_bg_running: usize,
        bg_cap_bytes: u64,
    ) -> (Option<Job>, Option<std::time::Duration>) {
        let policy = if allow_hdd_miss {
            HddMissPolicy::Any
        } else {
            HddMissPolicy::None
        };
        self.start_for_soft_with_policy(policy, now, max_bg_running, bg_cap_bytes)
    }

    /// Soft priority selection with worker `HddMissPolicy` (`Any` / `UrgentOnly` / `None`),
    /// O(1) `lane.class_counts` skip + full-queue scan for matching `class` (eliminating
    /// `FAST_SCAN_WINDOW = 64` HoL trapping inside 4,095-entry RAGE 9 batches), and
    /// `#1549` `MAX_HOL_BYPASS` fairness against staging starvation.
    fn start_for_soft_with_policy(
        &mut self,
        hdd_policy: HddMissPolicy,
        now: std::time::Instant,
        max_bg_running: usize,
        bg_cap_bytes: u64,
    ) -> (Option<Job>, Option<std::time::Duration>) {
        if let Some(ws) = self.soft_bg_window_start
            && now.saturating_duration_since(ws) >= SOFT_BG_WINDOW
        {
            self.soft_bg_window_start = Some(now);
            self.soft_bg_window_bytes = 0;
            self.soft_c0_window_bytes = 0;
        }
        self.clear_stale_blocked();
        let running_bg = self.running_bg;
        let running_c0 = self.running_c0;
        let staged = self.staged;
        let staging_limit = self.staging;
        let fits = |bytes: u64| staged == 0 || staged.saturating_add(bytes) <= staging_limit;

        let mut saw_staging_blocked = false;
        let mut first_blocked: Option<(u64, u64)> = None;
        let mut retry_after: Option<std::time::Duration> = None;
        let mut class_lanes: Vec<(u64, u64, u64, usize)> = Vec::new();

        for class in [2usize, 1, 0] {
            class_lanes.clear();
            for (&id, lane) in &self.lanes {
                if lane.class_counts[class] == 0 {
                    continue;
                }
                if let Some((first_idx, &(front_seq, _))) = lane
                    .reads
                    .iter()
                    .enumerate()
                    .find(|(_, (_, r))| {
                        r.effective_class.map_or(lane.class, usize::from).min(2) == class
                    })
                {
                    class_lanes.push((lane.clock, front_seq, id, first_idx));
                }
            }
            if class_lanes.is_empty() {
                continue;
            }
            if class == 1 {
                // `class == 0` (`audio.rpf` / background media) must never starve `class == 1`
                // gameplay (`ttdb`, `anim`, packs) out of concurrency slots or its 50 ms budget,
                // so a large background read cannot block gameplay from preempting on `HDD_ARBITER`.
                let c1_running = running_bg.saturating_sub(running_c0);
                if c1_running >= max_bg_running {
                    self.starved = true;
                    break;
                }
                if self.soft_bg_window_bytes >= bg_cap_bytes {
                    let ws = *self.soft_bg_window_start.get_or_insert(now);
                    let elapsed = now.saturating_duration_since(ws);
                    retry_after = Some(
                        SOFT_BG_WINDOW
                            .saturating_sub(elapsed)
                            .max(std::time::Duration::from_millis(1)),
                    );
                    break;
                }
            } else if class == 0 {
                // Cap background media (`audio.rpf`, `movies.rpf`) to at most 1 concurrent job
                // and obey overall `max_bg_running` + its own 50 ms window cap.
                if running_bg >= max_bg_running || running_c0 >= 1 {
                    self.starved = true;
                    break;
                }
                if self.soft_c0_window_bytes >= bg_cap_bytes {
                    let ws = *self.soft_bg_window_start.get_or_insert(now);
                    let elapsed = now.saturating_duration_since(ws);
                    retry_after = Some(
                        SOFT_BG_WINDOW
                            .saturating_sub(elapsed)
                            .max(std::time::Duration::from_millis(1)),
                    );
                    break;
                }
            }
            class_lanes.sort_unstable();

            let allow_miss = match hdd_policy {
                HddMissPolicy::Any => true,
                HddMissPolicy::UrgentOnly => class == 2,
                HddMissPolicy::None => false,
            };

            let admit = |this: &mut Self,
                         id: u64,
                         idx: usize,
                         seq: u64,
                         staging: u64,
                         bypassed: Option<(u64, u64)>|
             -> Option<Job> {
                if let Some((b_lane, b_seq)) = bypassed {
                    let bypasses = this.blocked.map_or(0, |b| b.bypasses);
                    if this
                        .blocked
                        .is_none_or(|b| b.lane != b_lane || b.seq != b_seq)
                    {
                        this.blocked = Some(BlockedWinner {
                            lane: b_lane,
                            seq: b_seq,
                            bypasses,
                        });
                    }
                    if bypasses >= MAX_HOL_BYPASS {
                        this.starved = true;
                        this.refused += 1;
                        if victory_gpu::trace_log::enabled() {
                            TRACE_STAGING_REFUSED.fetch_add(1, Ordering::Relaxed);
                        }
                        return None;
                    }
                    if let Some(blocked) = &mut this.blocked {
                        blocked.bypasses += 1;
                    }
                } else if staging > 0
                    && this.staged > 0
                    && this.blocked.is_some_and(|b| {
                        b.bypasses >= MAX_HOL_BYPASS && (b.lane != id || b.seq != seq)
                    })
                {
                    this.starved = true;
                    this.refused += 1;
                    if victory_gpu::trace_log::enabled() {
                        TRACE_STAGING_REFUSED.fetch_add(1, Ordering::Relaxed);
                    }
                    return None;
                } else if this
                    .blocked
                    .is_some_and(|b| b.lane == id && b.seq == seq)
                {
                    this.blocked = None;
                }
                let job = this.pop_job_at(id, class, idx, staging)?;
                if class < 2 {
                    if this.soft_bg_window_start.is_none() {
                        this.soft_bg_window_start = Some(now);
                    }
                    let req_bytes = u64::from(
                        job.request
                            .destination_size
                            .max(job.request.source_size),
                    )
                    .max(1);
                    if class == 0 {
                        this.soft_c0_window_bytes =
                            this.soft_c0_window_bytes.saturating_add(req_bytes);
                    } else {
                        this.soft_bg_window_bytes =
                            this.soft_bg_window_bytes.saturating_add(req_bytes);
                    }
                }
                Some(job)
            };

            if allow_miss {
                for &(_, _, id, start_idx) in &class_lanes {
                    let Some(lane) = self.lanes.get(&id) else {
                        continue;
                    };
                    let mut picked: Option<(usize, u64, u64)> = None;
                    let mut scanned = 0usize;
                    for (idx, (seq, read)) in lane.reads.iter().enumerate().skip(start_idx) {
                        if read.effective_class.map_or(lane.class, usize::from).min(2) != class {
                            continue;
                        }
                        scanned += 1;
                        if scanned > FAST_SCAN_WINDOW {
                            break;
                        }
                        if request_is_fast_no_hdd(&read.request) {
                            continue;
                        }
                        let staging = staging_bytes(&read.request);
                        if !fits(staging) {
                            saw_staging_blocked = true;
                            first_blocked.get_or_insert((id, *seq));
                            continue;
                        }
                        picked = Some((idx, *seq, staging));
                        break;
                    }
                    if let Some((idx, seq, staging)) = picked {
                        return (admit(self, id, idx, seq, staging, first_blocked), None);
                    }
                }
                for &(_, _, id, start_idx) in &class_lanes {
                    let Some(lane) = self.lanes.get(&id) else {
                        continue;
                    };
                    let mut picked: Option<(usize, u64, u64)> = None;
                    let mut scanned = 0usize;
                    for (idx, (seq, read)) in lane.reads.iter().enumerate().skip(start_idx) {
                        if read.effective_class.map_or(lane.class, usize::from).min(2) != class {
                            continue;
                        }
                        scanned += 1;
                        if scanned > FAST_SCAN_WINDOW {
                            break;
                        }
                        let staging = staging_bytes(&read.request);
                        if !fits(staging) {
                            saw_staging_blocked = true;
                            first_blocked.get_or_insert((id, *seq));
                            continue;
                        }
                        picked = Some((idx, *seq, staging));
                        break;
                    }
                    if let Some((idx, seq, staging)) = picked {
                        return (admit(self, id, idx, seq, staging, first_blocked), None);
                    }
                }
                break;
            } else {
                for &(_, _, id, start_idx) in &class_lanes {
                    let Some(lane) = self.lanes.get(&id) else {
                        continue;
                    };
                    let mut picked: Option<(usize, u64, u64)> = None;
                    let mut scanned = 0usize;
                    for (idx, (seq, read)) in lane.reads.iter().enumerate().skip(start_idx) {
                        if read.effective_class.map_or(lane.class, usize::from).min(2) != class {
                            continue;
                        }
                        scanned += 1;
                        if scanned > FAST_SCAN_WINDOW {
                            break;
                        }
                        if !request_is_fast_no_hdd(&read.request) {
                            continue;
                        }
                        let staging = staging_bytes(&read.request);
                        if !fits(staging) {
                            saw_staging_blocked = true;
                            first_blocked.get_or_insert((id, *seq));
                            continue;
                        }
                        picked = Some((idx, *seq, staging));
                        break;
                    }
                    if let Some((idx, seq, staging)) = picked {
                        return (admit(self, id, idx, seq, staging, first_blocked), None);
                    }
                }
                if saw_staging_blocked {
                    break;
                }
            }
        }

        if saw_staging_blocked {
            if let Some((b_lane, b_seq)) = first_blocked {
                let bypasses = self.blocked.map_or(0, |b| b.bypasses);
                if self
                    .blocked
                    .is_none_or(|b| b.lane != b_lane || b.seq != b_seq)
                {
                    self.blocked = Some(BlockedWinner {
                        lane: b_lane,
                        seq: b_seq,
                        bypasses,
                    });
                }
            }
            self.starved = true;
            self.refused += 1;
            if victory_gpu::trace_log::enabled() {
                TRACE_STAGING_REFUSED.fetch_add(1, Ordering::Relaxed);
            }
        }
        (None, retry_after)
    }

    #[cfg_attr(not(any(windows, test)), allow(dead_code))]
    fn release_staging(&mut self, job: &mut Job) {
        self.staged = self.staged.saturating_sub(std::mem::take(&mut job.staging));
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.running_since.remove(&(job.lane, job.seq));
        self.staged = self.staged.saturating_sub(job.staging);
        if job.class < 2 {
            self.running_bg = self.running_bg.saturating_sub(1);
            if job.class == 0 {
                self.running_c0 = self.running_c0.saturating_sub(1);
            }
        }
        self.queued_reqs = self.queued_reqs.saturating_sub(1);
        self.queued_bytes = self
            .queued_bytes
            .saturating_sub(u64::from(job.request.destination_size));
        victory_gpu::set_streaming_queue(self.queued_reqs, self.queued_bytes);
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            if let Some(dest) = lane.running.remove(&job.seq) {
                self.destinations.remove(dest);
            }
            if let Err(hr) = result {
                lane.failures.insert(job.seq, hr);
                lane.failed(job, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers; `early` when the
    /// title has not asked for it ([`queue`]).
    fn submit(&mut self, id: u64, early: bool) {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let prefetch_on = victory_gpu::stream_prefetch_enabled();
        let classify_on = prefetch_on || prio_hdd_mode().is_on();
        let (cam_speed, pending_all) = if classify_on {
            let pending: u64 = self
                .lanes
                .values()
                .map(|l| (l.unsubmitted.len() + l.reads.len() + l.running.len()) as u64)
                .sum();
            let speed = if prefetch_on {
                victory_gpu::camera_speed_mps()
            } else {
                0.0
            };
            (speed, pending)
        } else {
            (0.0, 0)
        };
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        trace_batch(id, &lane.unsubmitted, early);
        lane.unsubmitted_reads = 0;
        lane.unsubmitted_marks = 0;
        for command in std::mem::take(&mut lane.unsubmitted) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(mut read) => {
                    read.note.submitted(&read.request, early);
                    if classify_on && read.effective_class.is_none() {
                        let req_size = read
                            .request
                            .destination_size
                            .max(read.request.source_size);
                        let fast = request_is_fast_no_hdd(&read.request);
                        let decision = classify_request_decision(
                            source_path(&read.request),
                            req_size,
                            fast,
                            cam_speed,
                            pending_all,
                            coll_prio_enabled(),
                            veh_ped_prio_enabled(),
                        );
                        record_prio_class_decision(decision);
                        read.effective_class = Some(decision.class);
                    }
                    let eff_class = read.effective_class.map_or(lane.class, usize::from).min(2);
                    lane.class_counts[eff_class] += 1;
                    lane.reads.push_back((seq, read));
                }
                Command::Status(status) => lane.statuses.push_back((seq, Mark::Status(status))),
                Command::Signal(signal) => lane.statuses.push_back((seq, Mark::Signal(signal))),
                Command::Event(event) => lane.statuses.push_back((seq, Mark::Event(event))),
            }
        }
        lane.flush();
        if classify_on {
            maybe_log_prio_class_stats();
        }
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            unsubmitted_reads: 0,
            unsubmitted_marks: 0,
            reads: VecDeque::new(),
            class_counts: [0; 3],
            statuses: VecDeque::new(),
            running: BTreeMap::new(),
            failures: BTreeMap::new(),
            error_event: 0,
            errors: (0, None),
            closed: false,
            auto_submit: false,
        }
    }

    fn push_unsubmitted(&mut self, command: Command) {
        if command.is_mark() {
            self.unsubmitted_marks += 1;
        } else {
            self.unsubmitted_reads += 1;
        }
        self.unsubmitted.push(command);
    }

    /// Counts a failed request for the error record, keeps it if it was
    /// enqueued before the first one kept, and sets the error event.
    /// Nothing is cancelled here (`cancel_with_tag`), so no cancelled
    /// request is counted.
    fn failed(&mut self, job: &Job, hresult: HRESULT) {
        let (count, first) = &mut self.errors;
        *count = count.saturating_add(1);
        if first.as_ref().is_none_or(|(seq, _)| job.seq < *seq) {
            *first = Some((job.seq, Box::new(ErrorRecord::of(&job.request, hresult))));
        }
        if self.error_event != 0 {
            // SAFETY: the queue's event, open while its lane is.
            unsafe { SetEvent(self.error_event as HANDLE) };
        }
    }

    /// Read requests held, submitted or not. Synchronization marks (`Status`,
    /// `Signal`, `Event`) live in a non-blocking overflow tail above `capacity`
    /// and never consume read slots.
    fn read_entries(&self) -> usize {
        self.unsubmitted_reads + self.reads.len() + self.running.len()
    }

    /// Synchronization marks (`Status`, `Signal`, `Event`) held, submitted or not.
    fn mark_entries(&self) -> usize {
        self.unsubmitted_marks + self.statuses.len()
    }

    /// Requests and status/signal/event marks held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Reaches the marks whose earlier reads have all finished: writes
    /// status entries, signals fences, sets events.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.keys().next().copied()).any(|s| s < seq) {
                return;
            }
            let Some((_, mark)) = self.statuses.pop_front() else {
                return;
            };
            let status = match mark {
                Mark::Status(status) => status,
                Mark::Signal(signal) => {
                    signal_later(signal);
                    continue;
                }
                Mark::Event(event) => {
                    // SAFETY: an event handle the title passed and keeps open.
                    unsafe { SetEvent(event as HANDLE) };
                    continue;
                }
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            if stream_log::on() {
                let at = stream_log::now();
                stream_log::line(format_args!("S\t{:x}\t{seq}\t{}\t{at}", status.array as usize, status.enqueued));
                status.written().store(at, Ordering::Relaxed);
            }
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
        }
    }
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Raw reads go straight to their
/// destination, memory sources need none (as on the console).
fn staging_bytes(request: &Request) -> u64 {
    let buffered = request.options & (ZLIB | BCPACK | PAGE_DESTINATION) != 0;
    if buffered && request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    }
}

/// Notifies `victory_gpu::mips` that an unrun read's transient mip buffer failed
/// so its buffer and open mip-change counter are released. Must be called
/// without holding the scheduler lock (`larp-main` v1.2.1 `#1549`).
#[cfg(windows)]
fn drop_unrun(command: Command) {
    if let Command::Read(Read { into: Some(into), .. }) = command {
        victory_gpu::mips::landed(into, false);
    }
}

#[cfg(not(windows))]
fn drop_unrun(_: Command) {}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    #[cfg(windows)]
    let mut dropped = Vec::new();
    let mut lanes = scheduler.lock();
    let Lanes {
        lanes: queues,
        destinations,
        queued_reqs,
        queued_bytes,
        ..
    } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    lane.unsubmitted_reads = 0;
    lane.unsubmitted_marks = 0;
    for command in lane.unsubmitted.drain(..) {
        if let Command::Read(r) = command {
            destinations.remove(r.request.address_destination());
            *queued_reqs = queued_reqs.saturating_sub(1);
            *queued_bytes = queued_bytes.saturating_sub(u64::from(r.request.destination_size));
            #[cfg(windows)]
            if let Some(into) = r.into {
                dropped.push(into);
            }
        }
    }
    for (_, r) in lane.reads.drain(..) {
        destinations.remove(r.request.address_destination());
        *queued_reqs = queued_reqs.saturating_sub(1);
        *queued_bytes = queued_bytes.saturating_sub(u64::from(r.request.destination_size));
        #[cfg(windows)]
        if let Some(into) = r.into {
            dropped.push(into);
        }
    }
    lane.class_counts = [0; 3];
    victory_gpu::set_streaming_queue(*queued_reqs, *queued_bytes);
    lane.statuses.clear(); // releases their arrays and fences
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    if lanes.blocked.is_some_and(|b| b.lane == id) {
        lanes.blocked = None;
    }
    scheduler.finished.notify_all();
    drop(lanes);
    #[cfg(windows)]
    for into in dropped {
        victory_gpu::mips::landed(into, false);
    }
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers.
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

impl Request {
    /// The range of title memory the read writes, if it names it by address
    /// (not with `PAGE_DESTINATION`).
    fn address_destination(&self) -> Option<(usize, usize)> {
        (self.options & PAGE_DESTINATION == 0)
            .then_some((self.destination as usize, self.destination_size as usize))
    }
}

/// Whether a read the layer serves, enqueued and not finished or dropped,
/// writes title memory in `[at, at + len)` by address: the streaming
/// allocator's question before it hands a released block out again
/// (`victory_gpu::pager::install`).
pub fn destination_in_flight(at: usize, len: usize) -> bool {
    let Some(scheduler) = scheduler() else {
        return false;
    };
    scheduler.lock().destinations.meets(at, len)
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

const PAGE: usize = 64 * 1024;

enum Command {
    Read(Read),
    Status(Status),
    Signal(Signal),
    /// `EnqueueSetEvent`: an event handle, as an integer.
    Event(usize),
}

impl Command {
    #[inline]
    fn is_mark(&self) -> bool {
        matches!(
            self,
            Command::Status(_) | Command::Signal(_) | Command::Event(_)
        )
    }
}

/// What a queue does once every read enqueued before it has finished.
enum Mark {
    Status(Status),
    Signal(Signal),
    Event(usize),
}

/// `EnqueueSignal`: a fence (`ID3D12Fence`) to set to a value, held with a
/// reference until then.
struct Signal {
    fence: *mut c_void,
    value: u64,
}

impl Signal {
    /// `ID3D12Fence` slots: `AddRef`, `Release`, `Signal`.
    const ADD_REF: usize = 0x08;
    const RELEASE: usize = 0x10;
    const SIGNAL: usize = 0x50;

    /// The method at `offset` in the fence's table.
    fn method(&self, offset: usize) -> *const () {
        // SAFETY: a COM object the title passed, its table first.
        unsafe { *(*self.fence.cast::<*const *const ()>()).byte_add(offset) }
    }

    fn new(fence: *mut c_void, value: u64) -> Signal {
        let signal = Signal { fence, value };
        // SAFETY: `AddRef` has this signature.
        let add_ref: extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(signal.method(Self::ADD_REF)) };
        add_ref(fence);
        signal
    }

    fn fire(&self) {
        // SAFETY: `Signal` has this signature.
        let signal: extern "system" fn(*mut c_void, u64) -> HRESULT =
            unsafe { std::mem::transmute(self.method(Self::SIGNAL)) };
        let hr = signal(self.fence, self.value);
        if hr < 0 {
            tracing::warn!(hr = format_args!("{:#010x}", hr as u32), "dstorage: a fence signal failed");
        }
    }
}

// SAFETY: the fence is a COM object, which D3D12 lets any thread call.
unsafe impl Send for Signal {}

/// Fences are signalled on a thread of ours, in the order their turns come,
/// not under the scheduler's lock: a signal runs what GPU queues held behind
/// the fence.
fn signal_later(signal: Signal) {
    static LINE: OnceLock<std::sync::mpsc::Sender<Signal>> = OnceLock::new();
    let line = LINE.get_or_init(|| {
        let (line, signals) = std::sync::mpsc::channel::<Signal>();
        let _ = std::thread::Builder::new().name("dstorage signals".into()).spawn(move || {
            for signal in signals {
                // The reference goes with `signal`, once it has fired.
                signal.fire();
            }
        });
        line
    });
    // Without the thread the signal is dropped, and its reference with it.
    let _ = line.send(signal);
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: `Release` has this signature; ours since `new`.
        let release: extern "system" fn(*mut c_void) -> u32 =
            unsafe { std::mem::transmute(self.method(Self::RELEASE)) };
        release(self.fence);
    }
}

/// An enqueued request, and what the trace knows of it.
struct Read {
    request: Request,
    note: Note,
    /// Per-request effective priority class (`0..=2`) when `VICTORY_STREAM_PREFETCH=1`
    /// classifies requests inside `priority = 2` queues; `None` falls back to `lane.class`.
    effective_class: Option<u8>,
    /// S5 (`mips`): destination classification captured at `enqueue_request`.
    #[cfg(windows)]
    into: Option<victory_gpu::mips::Destination>,
}

/// The streaming trace (`VICTORY_DSTORAGE_TRACE`): 0 or unset: off; 1: a
/// line for every batch, and for every request whose page list, or whose
/// pages' mapping, changed when it should not have, or whose bytes another
/// running request writes too; 2: a line for every request.
fn trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_TRACE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

/// When a request was enqueued and submitted, and what its page list held
/// then (a hash; 0 without a list). Only filled in for the trace, but for
/// `early`.
#[derive(Clone, Copy, Default)]
struct Note {
    enqueued: Option<std::time::Instant>,
    at_enqueue: u64,
    submitted: Option<std::time::Instant>,
    at_submit: u64,
    /// Started before the title's submit.
    early: bool,
}

impl Note {
    fn enqueued(request: &Request) -> Note {
        match trace() {
            0 if stream_log::on() || stuck::on() || victory_gpu::trace_log::enabled() => Note {
                enqueued: Some(std::time::Instant::now()),
                ..Note::default()
            },
            0 => Note::default(),
            _ => Note {
                enqueued: Some(std::time::Instant::now()),
                at_enqueue: list_hash(request),
                ..Note::default()
            },
        }
    }

    fn submitted(&mut self, request: &Request, early: bool) {
        self.early = early;
        if trace() > 0 || stream_log::on() || stuck::on() || victory_gpu::trace_log::enabled() {
            self.submitted = Some(std::time::Instant::now());
        }
        if trace() > 0 {
            self.at_submit = list_hash(request);
        }
    }
}

/// A hash of the page numbers a request's list holds now; 0 without one.
fn list_hash(request: &Request) -> u64 {
    list_of(request).map_or(0, |pages| {
        // FNV-1a; never 0.
        pages.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &p| (h ^ p as u64).wrapping_mul(0x100_0000_01b3)) | 1
    })
}

/// The page numbers a request's list holds now.
fn list_of(request: &Request) -> Option<Vec<usize>> {
    (request.options & PAGE_DESTINATION != 0 && !request.destination.is_null()).then(|| {
        let (offset, len) = Traced::bytes(request);
        read_list(request.destination.cast(), offset, len)
    })
}

/// The trace's line for a batch: how much of it goes to pages, and how many
/// of those lists the title filled in since it enqueued them (its protocol:
/// most of them; a batch started `early` runs on what they held before).
fn trace_batch(queue: u64, commands: &[Command], early: bool) {
    if trace() == 0 {
        return;
    }
    let reads = || {
        commands.iter().filter_map(|c| match c {
            Command::Read(read) => Some(read),
            Command::Status(_) | Command::Signal(_) | Command::Event(_) => None,
        })
    };
    let (mut to_pages, mut filled, mut empty) = (0, 0, 0);
    for read in reads().filter(|r| r.request.options & PAGE_DESTINATION != 0) {
        to_pages += 1;
        filled += usize::from(list_hash(&read.request) != read.note.at_enqueue);
        empty += usize::from(list_of(&read.request).is_some_and(|l| l.contains(&0)));
    }
    tracing::info!(
        queue,
        early,
        commands = commands.len(),
        to_pages,
        lists_filled_since_enqueued = filled,
        lists_not_filled = empty,
        oldest_ms = reads().next().and_then(|r| r.note.enqueued).map_or(0, |t| t.elapsed().as_millis() as u64),
        "dstorage trace: a batch"
    );
}

/// The bytes of pages that running requests write, for the trace: by page
/// number, the request and its bytes in the page.
type Writers = HashMap<usize, Vec<(u64, usize, usize)>>;
static WRITERS: Mutex<Option<Writers>> = Mutex::new(None);

/// A running request in the trace.
struct Traced {
    pages: Vec<usize>,
    at_start: u64,
    shown: Vec<(usize, usize)>,
}

impl Traced {
    fn start(job: &Job) -> Option<Traced> {
        if trace() == 0 {
            return None;
        }
        let at_start = list_hash(&job.request);
        let pages = list_of(&job.request).unwrap_or_default();
        let (offset, len) = Traced::bytes(&job.request);
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for (i, &page) in pages.iter().enumerate().filter(|(_, p)| **p != 0) {
                let from = offset.max(i * PAGE) - i * PAGE;
                let to = (offset + len).min((i + 1) * PAGE) - i * PAGE;
                let others = writers.entry(page).or_default();
                for &(other, a, b) in others.iter().filter(|&&(_, a, b)| a < to && from < b) {
                    tracing::warn!(
                        page,
                        from,
                        to,
                        seq = job.seq,
                        other,
                        other_from = a,
                        other_to = b,
                        "dstorage trace: two running requests write the same bytes of a page"
                    );
                }
                others.push((job.seq, from, to));
            }
        }
        let shown = super::xmem::pages_shown(&pages, offset, len);
        Some(Traced { pages, at_start, shown })
    }

    /// Where in its first page a request's destination starts, and its size.
    fn bytes(request: &Request) -> (usize, usize) {
        ((request.page_offset & 0xffff) as usize, request.destination_size as usize)
    }

    fn end(self, job: &Job, result: &Result<(), HRESULT>) {
        let (offset, len) = Traced::bytes(&job.request);
        let at_end = list_hash(&job.request);
        let moved = super::xmem::pages_shown(&self.pages, offset, len) != self.shown;
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for page in &self.pages {
                if let Some(others) = writers.get_mut(page) {
                    others.retain(|w| w.0 != job.seq);
                    if others.is_empty() {
                        writers.remove(page);
                    }
                }
            }
        }
        let note = &job.note;
        // A request of the title's submit: its list is filled in by then,
        // and stays.
        let late = note.at_submit != self.at_start || self.at_start != at_end;
        if trace() < 2 && !late && !moved && !note.early && result.is_ok() {
            return;
        }
        let since = |t: Option<std::time::Instant>| t.map_or(0, |t| t.elapsed().as_millis() as u64);
        tracing::info!(
            seq = job.seq,
            queue = job.lane,
            early = note.early,
            list = format_args!("{:p}", job.request.destination),
            page_offset = job.request.page_offset,
            size = len,
            enqueued_ms_ago = since(note.enqueued),
            submitted_ms_ago = since(note.submitted),
            at_enqueue = format_args!("{:016x}", note.at_enqueue),
            at_submit = format_args!("{:016x}", note.at_submit),
            at_start = format_args!("{:016x}", self.at_start),
            at_end = format_args!("{at_end:016x}"),
            list_changed_late = late,
            mapping_changed = moved,
            first_page = self.pages.first().copied().unwrap_or(0),
            ok = result.is_ok(),
            "dstorage trace: a request"
        );
    }
}

/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// For the log.
    enqueued: u64,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }

    fn written(&self) -> &AtomicU64 {
        // SAFETY: as above.
        &unsafe { &*self.array }.state.written[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let note = Note::enqueued(&request);
    #[cfg(windows)]
    let into = request
        .address_destination()
        .map(|(at, len)| victory_gpu::mips::destination(at, len));
    queue(this, Command::Read(Read { request, note, effective_class: None, #[cfg(windows)] into }));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    let enqueued = stream_log::now();
    queue(this, Command::Status(Status { array, index, enqueued }));
}

/// Whether a queue submits itself once half of it is enqueued
/// (`VICTORY_DSTORAGE_HALF=1`), as DirectStorage for the PC does and as ours
/// did. The title's batches (up to 4,095 requests, in queues of 4,159) hold
/// more than half now and then, and it maps the pages they go to and fills
/// in their page lists in its own submit, after it has enqueued them all
/// (image +0xe88f0: the batch's mapping list first, at +0xf2c470, which
/// writes the page lists at +0x55aa6a0; then the status entry; then our
/// submit). So 2,079 requests, three or four times a load, ran on lists of
/// page 0, or, worse, of the pages the addresses had shown before: their
/// data went into whatever those pages belonged to by then, and the pages it
/// was for stayed as they were.
fn half_submits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_HALF").is_some_and(|v| v == "1"))
}

/// Adds a command to the queue.
///
/// - `Read` commands wait while the lane's read slots are full (`read_entries() + 1 >= capacity.max(2)`),
///   measuring both scheduler mutex wait (`dsq_lock_us`) and full-queue wait (`dsq_wait_us`,
///   `DSQ_FULL_WAITS`, always-on >= 10 ms warnings). A queue full of unsubmitted commands
///   submits itself since nothing else could make room.
/// - Tiny synchronization marks (`Signal`, `Event`, `Status`) NEVER block on read `capacity`:
///   they are accepted immediately above `capacity` into an ordered overflow tail (bounded only
///   by `MARK_OVERFLOW_CEILING = 65_536` against unbounded OOM) so RAGE 9's D3D12 Submission
///   Thread never stalls waiting for HDD reads to drain.
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        drop_unrun(command);
        return;
    };
    let is_mark = command.is_mark();
    let t_lock = std::time::Instant::now();
    let mut lanes = scheduler.lock();
    let lock_us = t_lock.elapsed().as_micros() as u64;
    if lock_us > 0 {
        victory_core::larp_bus::spike_attr::add_dsq_lock_us(lock_us);
    }
    let mut wait_start: Option<std::time::Instant> = None;
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            if let Some(started) = wait_start {
                record_dsq_full_wait(
                    id,
                    started.elapsed().as_micros() as u64,
                    is_mark,
                    0,
                    0,
                    0,
                );
            }
            drop(lanes);
            drop_unrun(command);
            return; // closed: dropped (a status releases its array; mip reads land failed)
        };
        if is_mark {
            // Tiny synchronization marks (`Signal` / `Event` / `Status`) are accepted above
            // read capacity as an ordered overflow tail; only an extreme OOM ceiling backpressures.
            if lane.mark_entries() < MARK_OVERFLOW_CEILING {
                if lane.entries() + 1 >= lane.capacity.max(2) {
                    DSQ_MARK_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
                }
                break;
            }
        } else {
            // One slot stays free for reads, as the console's count of empty slots says.
            // Overflow marks never consume read slots.
            if lane.read_entries() + 1 < lane.capacity.max(2) {
                break;
            }
        }
        if !lane.unsubmitted.is_empty() && lane.reads.is_empty() && lane.running.is_empty() {
            tracing::warn!(
                queue = id,
                commands = lane.unsubmitted.len(),
                "dstorage: a queue full of commands that are not submitted submits itself"
            );
            lanes.submit(id, true);
            scheduler.work.notify_all();
            continue;
        }
        wait_start.get_or_insert_with(std::time::Instant::now);
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    if let Some(started) = wait_start {
        let (read_entries, mark_entries, capacity) = lanes
            .lanes
            .get(&id)
            .map_or((0, 0, 0), |l| (l.read_entries(), l.mark_entries(), l.capacity));
        record_dsq_full_wait(
            id,
            started.elapsed().as_micros() as u64,
            is_mark,
            read_entries,
            mark_entries,
            capacity,
        );
    }
    let Lanes {
        lanes: queues,
        destinations,
        queued_reqs,
        queued_bytes,
        ..
    } = &mut *lanes;
    let Some(lane) = queues.get_mut(&id) else {
        drop(lanes);
        drop_unrun(command);
        return;
    };
    if let Command::Read(r) = &command {
        destinations.add(r.request.address_destination());
        *queued_reqs = queued_reqs.saturating_add(1);
        *queued_bytes = queued_bytes.saturating_add(u64::from(r.request.destination_size));
        victory_gpu::set_streaming_queue(*queued_reqs, *queued_bytes);
    }
    lane.push_unsubmitted(command);
    let auto = half_submits() || lane.auto_submit;
    let should_submit = auto && lane.unsubmitted.len() >= (lane.capacity / 2).max(1);
    if should_submit {
        lanes.submit(id, true);
        scheduler.work.notify_all();
    }
}

/// The title's submit, where its page lists become valid ([`half_submits`]):
/// the pages are mapped just before, also those under addresses without a
/// list (memory only the CPU sees).
extern "system" fn submit(this: QueueRef) {
    let _called = victory_gpu::timeline::span("the title's DirectStorage Submit");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let t_lock = std::time::Instant::now();
    let mut lanes = scheduler.lock();
    let lock_us = t_lock.elapsed().as_micros() as u64;
    if lock_us > 0 {
        victory_core::larp_bus::spike_attr::add_dsq_lock_us(lock_us);
    }
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::debug!(commands = pending, "dstorage: submit");
    lanes.submit(id, false);
    scheduler.work.notify_all();
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// `EnqueueSignal`: sets the fence to `value` once every read enqueued
/// before has finished.
extern "system" fn enqueue_signal(this: QueueRef, fence: *mut c_void, value: u64) {
    if fence.is_null() {
        return;
    }
    queue(this, Command::Signal(Signal::new(fence, value)));
}

/// `EnqueueSetEvent`: sets the event once every read enqueued before has
/// finished.
extern "system" fn enqueue_set_event(this: QueueRef, event: HANDLE) {
    if event.is_null() {
        return;
    }
    queue(this, Command::Event(event as usize));
}

/// `CancelRequestsWithTag`.
// shortcut: nothing is cancelled; the requests run and complete as usual,
// which the console allows for requests already started. Drop the matching
// unstarted reads (failing them with E_ABORT) if a title waits on a cancel.
extern "system" fn cancel_with_tag(_: QueueRef, mask: u64, value: u64) {
    tracing::warn!(
        mask = format_args!("{mask:#x}"),
        value = format_args!("{value:#x}"),
        "dstorage: cancel by tag (the requests run to completion)"
    );
}

/// `GetErrorEvent`: the queue's event, set when one of its requests fails
/// ([`Lane::failed`]). Whether it resets itself is not known;
/// ours stays set until the record is retrieved, so a title that waits on
/// it and then retrieves, or polls it, sees each failure once.
extern "system" fn error_event(this: QueueRef) -> HANDLE {
    // SAFETY: a queue we created and the title still holds.
    unsafe { &*this }.state.error_event as HANDLE
}

/// `RetrieveErrorRecord`: the failures since the last call, how many and
/// the first in enqueue order, then none again (the event reset).
extern "system" fn error_record(this: QueueRef, out: *mut ErrorRecord) {
    if out.is_null() {
        return;
    }
    // SAFETY: as above.
    let queue = &unsafe { &*this }.state;
    let (count, first) = scheduler()
        .and_then(|s| {
            let mut lanes = s.lock();
            let lane = lanes.lanes.get_mut(&queue.id)?;
            if lane.error_event != 0 {
                // SAFETY: the queue's own event; under the lock, so a failure
                // now sets it again.
                unsafe { ResetEvent(lane.error_event as HANDLE) };
            }
            Some(std::mem::take(&mut lane.errors))
        })
        .unwrap_or_default();
    let mut record = first.map_or_else(ErrorRecord::none, |(_, r)| *r);
    record.failure_count = count;
    if count > 0 {
        tracing::warn!(
            count,
            hr = format_args!("{:#010x}", record.hresult as u32),
            "dstorage: the title retrieves its queue's failures"
        );
    }
    // SAFETY: checked non-null; the title passes room for the record.
    unsafe { out.write_unaligned(record) };
}

/// The queue's description and room, as `Query`/`Query1` report them:
/// the empty slots (one stays free) and the entries until it submits itself
/// (when full, if its options turned that off).
fn queue_info(this: QueueRef) -> (QueueDesc, u16, u16) {
    // SAFETY: a queue we created and the title still holds.
    let queue = &unsafe { &*this }.state;
    let (mut empty, mut until) = (0, 0);
    if let Some(scheduler) = scheduler()
        && let Some(lane) = scheduler.lock().lanes.get(&queue.id)
    {
        // Overflow marks (`Signal`/`Event`/`Status`) live above read capacity and never
        // steal read slots; `saturating_sub` guarantees `EmptySlots` never underflows.
        empty = lane.capacity.max(2).saturating_sub(lane.read_entries() + 1);
        until = if lane.auto_submit || half_submits() {
            (lane.capacity / 2).max(1).saturating_sub(lane.unsubmitted.len())
        } else {
            empty + 1
        };
    }
    let clamp = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    (queue.desc, clamp(empty), clamp(until))
}

/// `Query`: `DSTORAGE_QUEUE_INFO` (a `DSTORAGE_QUEUE_DESC`, then the two
/// counts at 0x18 and 0x1a).
extern "system" fn query(this: QueueRef, out: *mut u8) {
    if out.is_null() {
        return;
    }
    let (desc, empty, until) = queue_info(this);
    // SAFETY: the title passes room for the 0x20-byte structure.
    unsafe {
        out.cast::<u64>().write(desc.source_type);
        out.add(8).cast::<u16>().write(desc.capacity);
        out.add(10).cast::<i8>().write(desc.priority);
        out.add(16).cast::<*const c_char>().write(desc.name);
        out.add(0x18).cast::<u16>().write(empty);
        out.add(0x1a).cast::<u16>().write(until);
    }
}

/// `Query1`: `DSTORAGE_QUEUE_INFO1` (a `DSTORAGE_QUEUE_DESC1`, then the two
/// counts at 0x20 and 0x22).
extern "system" fn query1(this: QueueRef, out: *mut u8) {
    if out.is_null() {
        return;
    }
    let (desc, empty, until) = queue_info(this);
    // SAFETY: the title passes room for the 0x28-byte structure.
    unsafe {
        out.cast::<QueueDesc>().write_unaligned(desc);
        out.add(0x20).cast::<u16>().write(empty);
        out.add(0x22).cast::<u16>().write(until);
    }
}

/// Reads, inflates and/or unpacks, and writes one request.
fn execute(request: &Request) -> Result<(), HRESULT> {
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| {
        tracing::warn!(
            options = format_args!("{options:#x}"),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name),
            path = source_path(request),
            hr = format_args!("{:#010x}", hr as u32),
            "dstorage: request failed: {why}"
        );
        hr
    };
    if options & !(ZLIB | BCPACK | PAGE_DESTINATION | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        if prio_hdd_mode().raw_cache_on() {
            return execute_raw_with_cache(
                request,
                size,
                super::bcpack_cache::BcpackCache::global(),
            )
            .map_err(|hr| fail(hr, "copying"));
        }
        return into_destination(request, size, |out| read_into(request, out).map(|()| size))
            .map_err(|hr| fail(hr, "copying"));
    }
    let cache = (options & MEMORY_SOURCE == 0)
        .then(super::bcpack_cache::BcpackCache::global)
        .flatten();
    let cache_key = cache.and_then(|_| {
        // SAFETY: a file object we created; the title keeps it open.
        let files = &unsafe { &*request.source.cast::<Instance<File>>() }.state.files;
        request_cache_key(files, request, false)
    });
    let trace_on = victory_gpu::trace_log::enabled();
    if let (Some(cache), Some(key)) = (cache, cache_key)
        && let Some(entry) = cache.lookup(&key)
    {
        let mut cache_missed = false;
        let hit_res = into_destination(request, size, |out| {
            if let Some(n) = cache.try_read_entry(&key, entry, out) {
                Ok(n)
            } else {
                cache_missed = true;
                Err(E_PENDING)
            }
        });
        if !cache_missed {
            hit_res?;
            if trace_on {
                TRACE_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            }
            tracing::trace!(
                options = format_args!("{options:#x}"),
                offset = request.offset,
                size,
                "dstorage: request served from SSD stream cache"
            );
            return Ok(());
        }
    }
    if trace_on && options & MEMORY_SOURCE == 0 {
        TRACE_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    }
    let tables = if bc != 0 { Some(bcpack_tables()?) } else { None };
    let source = read_source(request).map_err(|hr| fail(hr, "reading the source"))?;
    // The console's order: zlib first, then BCPack.
    let source = if bc != 0 && options & ZLIB != 0 {
        let mut packed = Scratch::zeroed(request.intermediate_size as usize);
        let t_dec = trace_on.then(std::time::Instant::now);
        let n_res = inflate(&source, &mut packed);
        if let Some(t0) = t_dec {
            TRACE_DECOMP_US.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        let n = n_res.map_err(|hr| fail(hr, "zlib"))?;
        packed.truncate(n);
        Held::Scratch(packed)
    } else {
        source
    };
    let mut cache_enqueued = false;
    into_destination(request, size, |out| {
        let t_dec = trace_on.then(std::time::Instant::now);
        let n_res = match tables {
            Some(tables) => bcpack::decode(bc, &source, out, tables)
                .map(|()| out.len())
                .map_err(|e| fail(INVALID_DATA, &e.to_string())),
            None => inflate(&source, out).map_err(|hr| fail(hr, "zlib")),
        };
        if let Some(t0) = t_dec {
            TRACE_DECOMP_US.fetch_add(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        let n = n_res?;
        if !cache_enqueued
            && let (Some(cache), Some(key)) = (cache, cache_key)
        {
            cache.enqueue_write(key, &out[..n]);
            cache_enqueued = true;
        }
        Ok(n)
    })?;
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(())
}

/// Executes an uncompressed (`options & (ZLIB | BCPACK) == 0`) request under
/// `VICTORY_DSTORAGE_PRIO_HDD=1`: serves small (`<= 256 KiB`) HDD reads from
/// `BcpackCache` on hit and populates `BcpackCache` in the background on miss.
fn execute_raw_with_cache(
    request: &Request,
    size: usize,
    ssd_cache: Option<&super::bcpack_cache::BcpackCache>,
) -> Result<(), HRESULT> {
    let trace_on = victory_gpu::trace_log::enabled();
    let raw_cache = if request.options & MEMORY_SOURCE == 0 && !request.source.is_null() {
        // SAFETY: a file object we created; the title keeps it open until completion.
        let files = &unsafe { &*request.source.cast::<Instance<File>>() }.state.files;
        ssd_cache.zip(request_cache_key(files, request, true))
    } else {
        None
    };

    if let Some((cache, key)) = raw_cache
        && let Some(entry) = cache.lookup(&key)
    {
        let mut cache_missed = false;
        let hit_res = into_destination(request, size, |out| {
            if let Some(n) = cache.try_read_entry(&key, entry, out)
                && n == size
            {
                Ok(n)
            } else {
                cache_missed = true;
                Err(E_PENDING)
            }
        });
        if !cache_missed {
            hit_res?;
            if trace_on {
                TRACE_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            }
            tracing::trace!(
                options = format_args!("{:#x}", request.options),
                offset = request.offset,
                size,
                "dstorage: raw HDD request served from SSD stream cache"
            );
            return Ok(());
        }
    }

    if trace_on && raw_cache.is_some() {
        TRACE_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    }

    let mut cache_enqueued = false;
    into_destination(request, size, |out| {
        read_into(request, out)?;
        if !cache_enqueued
            && let Some((cache, key)) = raw_cache
        {
            cache.enqueue_write(key, &out[..size]);
            cache_enqueued = true;
        }
        Ok(size)
    })
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request fails: one warning, then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            tracing::warn!("dstorage: BCPack requests fail: {why} (more at debug)");
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::debug!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// The tables VIctory ships with.
#[cfg(not(test))]
fn load_bcpack_tables() -> Result<Tables, String> {
    Tables::builtin().map_err(|e| format!("the built-in BCPack tables: {e}"))
}

/// Tests decode streams made against tables of their own, from this folder.
#[cfg(test)]
static BCPACK_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

#[cfg(test)]
fn use_bcpack_tables(dir: std::path::PathBuf) {
    let _ = BCPACK_DIR.set(dir);
}

#[cfg(test)]
fn load_bcpack_tables() -> Result<Tables, String> {
    let dir = BCPACK_DIR.get().ok_or("no folder set for the test tables")?;
    let bytes = std::fs::read(dir.join("tables.bin")).map_err(|e| e.to_string())?;
    Tables::parse(&bytes).map_err(|e| e.to_string())
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
fn read_source(request: &Request) -> Result<Held, HRESULT> {
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Held::Borrowed(bytes));
    }
    let mut bytes = Scratch::zeroed(size);
    read_into(request, &mut bytes)?;
    Ok(Held::Scratch(bytes))
}

/// A request's source bytes: the title's own memory, or a buffer.
enum Held {
    Borrowed(&'static [u8]),
    Scratch(Scratch),
}

impl std::ops::Deref for Held {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Held::Borrowed(bytes) => bytes,
            Held::Scratch(bytes) => bytes,
        }
    }
}

/// Buffers a worker keeps between requests (`VICTORY_DSTORAGE_BUFFERS`, on
/// unless `0`). A request's source, its zlib intermediate and the buffer of a
/// write to scattered pages were each `vec![0; size]`: a new allocation of
/// the size of the read, which for megabytes Windows takes as fresh pages and
/// gives back at the end, so that every request faulted in all its pages
/// again. A buffer kept is already in the working set. It is zeroed again
/// before it is used, as `vec![0; size]` was, so what a request sees is the
/// same. Per thread, at most `SPARE_COUNT` buffers of at most `SPARE_MAX`
/// bytes; larger reads allocate as before and keep nothing (the budget is below).
struct Scratch {
    bytes: Vec<u8>,
    keep: bool,
}

const SPARE_COUNT: usize = 3;
const SPARE_MAX: usize = 32 << 20;

/// The bytes all workers together keep in spare buffers
/// (`VICTORY_DSTORAGE_BUFFER_BUDGET`: megabytes, 256 unless set; `0`: no
/// bound). A worker per core (16 on a PC of 31 GB) keeping three buffers of
/// up to 32 MB is 1.5 GB held for the run, in a process the PC has little
/// memory left for; reuse past a few hundred megabytes between them saves
/// little (a request's buffer is faulted in again, as every buffer was before
/// the spare ones). A buffer that does not fit is freed at the end of its
/// request, as a larger read's is. What a request sees is the same: a buffer
/// is zeroed before it is used either way.
fn spare_budget() -> u64 {
    static MB: OnceLock<u64> = OnceLock::new();
    *MB.get_or_init(|| {
        let mb = std::env::var("VICTORY_DSTORAGE_BUFFER_BUDGET").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256);
        tracing::info!(mb, "dstorage: spare buffers kept by the workers, all together, at most (VICTORY_DSTORAGE_BUFFER_BUDGET; 0: no bound)");
        mb
    }) << 20
}

/// The bytes of spare buffers the workers keep now, and the buffers a
/// request made that were let go for the budget (for the log).
static KEPT: AtomicU64 = AtomicU64::new(0);
static LET_GO: AtomicU64 = AtomicU64::new(0);

/// Whether `more` bytes fit under `budget` beside `kept` (0: no bound).
fn within(kept: u64, more: u64, budget: u64) -> bool {
    budget == 0 || kept.saturating_add(more) <= budget
}

/// A spare buffer of `capacity` bytes may be kept if that leaves at most
/// `budget` bytes kept in all (0: no bound). True: it is counted as kept and
/// the caller keeps it; [`scratch_left`] is called when it leaves the spare
/// ones.
fn scratch_keep(kept: &AtomicU64, capacity: u64, budget: u64) -> bool {
    let mut now = kept.load(Ordering::Relaxed);
    loop {
        if !within(now, capacity, budget) {
            return false;
        }
        match kept.compare_exchange_weak(now, now + capacity, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return true,
            Err(seen) => now = seen,
        }
    }
}

/// A spare buffer of `capacity` bytes that [`scratch_keep`] counted is not
/// kept any more (taken for a request, or dropped with its thread).
fn scratch_left(kept: &AtomicU64, capacity: u64) {
    kept.fetch_sub(capacity, Ordering::Relaxed);
}

/// A worker's spare buffers; those it still holds when its thread ends are
/// let go of in the count of the bytes kept.
struct Spares(Vec<Vec<u8>>);

impl Drop for Spares {
    fn drop(&mut self) {
        for b in &self.0 {
            scratch_left(&KEPT, b.capacity() as u64);
        }
    }
}

thread_local! {
    static SPARE: std::cell::RefCell<Spares> = const { std::cell::RefCell::new(Spares(Vec::new())) };
}

fn buffers_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_BUFFERS").is_none_or(|v| v != "0"))
}

impl Scratch {
    /// `len` zero bytes.
    fn zeroed(len: usize) -> Scratch {
        if !buffers_on() || len > SPARE_MAX {
            return Scratch { bytes: vec![0; len], keep: false };
        }
        let spare = SPARE.with_borrow_mut(|spare| {
            let spare = &mut spare.0;
            let best = (0..spare.len()).filter(|&i| spare[i].capacity() >= len).min_by_key(|&i| spare[i].capacity());
            best.map(|i| spare.swap_remove(i))
        });
        if let Some(bytes) = &spare {
            scratch_left(&KEPT, bytes.capacity() as u64);
        }
        let mut bytes = if let Some(mut bytes) = spare {
            bytes.clear();
            bytes
        } else {
            // Room for the next larger request too.
            Vec::with_capacity(len.next_power_of_two().clamp(64 << 10, SPARE_MAX))
        };
        bytes.resize(len, 0);
        Scratch { bytes, keep: true }
    }

    fn truncate(&mut self, len: usize) {
        self.bytes.truncate(len);
    }
}

impl std::ops::Deref for Scratch {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl std::ops::DerefMut for Scratch {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.keep {
            let bytes = std::mem::take(&mut self.bytes);
            // A thread that is ending has nowhere to keep it: dropped.
            let _ = SPARE.try_with(|spare| {
                let mut spare = spare.borrow_mut();
                if spare.0.len() < SPARE_COUNT && scratch_keep(&KEPT, bytes.capacity() as u64, spare_budget()) {
                    spare.0.push(bytes);
                } else if spare.0.len() < SPARE_COUNT {
                    let n = LET_GO.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_power_of_two() {
                        tracing::info!(
                            let_go = n,
                            kept_mb = KEPT.load(Ordering::Relaxed) >> 20,
                            "dstorage: a spare buffer was let go: the workers' spare buffers are at their budget (VICTORY_DSTORAGE_BUFFER_BUDGET)"
                        );
                    }
                }
            });
        }
    }
}

/// Nanoseconds workers spent reading files, for the debug summary.
static READING: AtomicU64 = AtomicU64::new(0);

/// How often a read the host refuses is tried again (about 0.25 s in all).
const READ_RETRIES: u32 = 8;

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    // SAFETY: a file object we created; the title keeps it open.
    let files = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .files;
    let started = std::time::Instant::now();
    let (mut done, mut tries) = (0, 0);
    let result = loop {
        if done == out.len() {
            break Ok(());
        }
        let error = match files.read_at(&mut out[done..], request.offset + done as u64) {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => {
                done += n;
                continue;
            }
            Err(error) => error,
        };
        // Title memory the GPU side guards again in the moment between our
        // opening it and the kernel's write fails the read (and a busy host
        // can refuse one): opened again and tried again, since the title
        // never learns of a failed read.
        tracing::warn!(
            %error,
            offset = request.offset,
            size = out.len(),
            done,
            tries,
            "dstorage: a read of the file failed"
        );
        if tries == READ_RETRIES {
            break Err(from_win32(&error));
        }
        std::thread::sleep(std::time::Duration::from_millis(1 << tries));
        tries += 1;
        victory_gpu::kernel_will_write(out.as_ptr() as usize + done, out.len() - done);
    };
    READING.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    result
}

#[cfg(windows)]
thread_local! {
    static IN_MIPS_BUFFER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(windows)]
struct MipsBufferGuard(bool);

#[cfg(windows)]
impl MipsBufferGuard {
    fn enter() -> Self {
        let prev = IN_MIPS_BUFFER.with(|c| c.replace(true));
        Self(prev)
    }
}

#[cfg(windows)]
impl Drop for MipsBufferGuard {
    fn drop(&mut self) {
        IN_MIPS_BUFFER.with(|c| c.set(self.0));
    }
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so an address is written in place;
/// physical pages are too when they are consecutive pages of one
/// allocation, and otherwise go through a buffer.
fn into_destination(
    request: &Request,
    len: usize,
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    if request.options & PAGE_DESTINATION == 0 {
        #[cfg(windows)]
        if IN_MIPS_BUFFER.with(|c| c.get()) {
            // S5 (`mips::read_into`): destination is the layer's transient mip
            // buffer, held alive by `job.into`; write directly with no guard/notice.
            // SAFETY: `mips::destination` verified `[destination, +len)` lies inside the held buffer.
            let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
            return fill(out).map(drop);
        }
        // Raw reads land through the kernel, which does not fault into the
        // GPU side's guard on title buffers; open them first, and until the
        // bytes are there.
        let writing = victory_gpu::kernel_writing(request.destination as usize, len);
        // SAFETY: the title's destination holds `destination_size` bytes, at
        // least `len`, and nothing else writes it until completion.
        let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
        let filled = fill(out).map(drop);
        drop(writing);
        // Again now that the bytes are there: a texture looked at in between
        // was uploaded without them (`xmem::pages_written`).
        if super::xmem::stream_notice() {
            victory_gpu::kernel_will_write(request.destination as usize, len);
            if victory_gpu::stream_prefetch_enabled() {
                victory_gpu::title_memory_written(request.destination as usize, len, false);
            }
        } else {
            victory_gpu::title_memory_written(request.destination as usize, len, false);
        }
        return filled;
    }
    let offset = (request.page_offset & 0xffff) as usize;
    let list = request.destination.cast();
    let mut pages = page_list(list, offset, len);
    // The title sees its destination through the pages its list names: if
    // it names others by the time the data is written, they get it as well.
    // (Said aloud: by the title's protocol a submitted request's list stays
    // as it is.)
    for _ in 0..3 {
        into_pages(&pages, offset, len, &mut fill)?;
        let now = read_list(list, offset, len);
        if now == pages || !super::xmem::pages_known(&now, offset, len) {
            break;
        }
        tracing::warn!(
            list = format_args!("{list:p}"),
            offset,
            len,
            first = pages.first(),
            first_now = now.first(),
            "dstorage: a destination's page list changed during the write; written to its new pages too"
        );
        pages = now;
    }
    Ok(())
}

/// Runs `fill` on `len` bytes of `pages`, from `offset` into the first.
fn into_pages(
    pages: &[usize],
    offset: usize,
    len: usize,
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    // Consecutive pages of one allocation (the usual case): written in
    // place through one view.
    if let Some(mut window) = super::xmem::page_window(pages, offset, len) {
        let filled = fill(window.bytes()).map(drop);
        super::xmem::pages_written(pages, offset, len);
        return filled;
    }
    let mut data = Scratch::zeroed(len);
    let n = fill(&mut data)?;
    // A page the title has just made, or a view the host refuses for a moment (commit
    // or address space short while a load maps many at once), can come right a little
    // later: tried again before the request fails (`VICTORY_DSTORAGE_RETRIES`, default 12,
    // about 1.5 s in all).
    static RETRIES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let retries = *RETRIES.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_RETRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(12)
    });
    let mut written = super::xmem::write_physical(pages, offset, &data[..n]);
    let mut tries = 0;
    while !written && tries < retries {
        std::thread::sleep(std::time::Duration::from_millis((2u64 << tries.min(6)).min(128)));
        tries += 1;
        written = super::xmem::write_physical(pages, offset, &data[..n]);
    }
    if written {
        super::xmem::pages_written(pages, offset, n);
        if tries > 0 {
            tracing::info!(offset, len, tries, "dstorage: a destination's physical pages written after a retry");
        }
        Ok(())
    } else {
        let known = super::xmem::pages_known(pages, offset, len);
        tracing::warn!(known, last_error = std::io::Error::last_os_error().raw_os_error(), "dstorage: retries used up");
        // Said aloud: the title never reads a request's result
        // (it only polls for completion), so a destination left unwritten
        // is a model or texture that silently holds whatever its pages
        // held before.
        tracing::warn!(
            offset,
            len,
            pages = pages.len(),
            "dstorage: a destination's physical pages could not be written (unknown page or a host failure); its request fails"
        );
        Err(E_INVALIDARG)
    }
}

/// The page numbers `list` holds now, one per 64 KiB of destination.
fn read_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    (0..(offset + len).div_ceil(PAGE))
        // SAFETY: the title passes a page number per 64 KiB of
        // destination, which holds at least `len` bytes from `offset`;
        // it may be writing them.
        .map(|i| unsafe { list.add(i).read_volatile() })
        .collect()
}

/// The request's page numbers. A list is the part of the title's own page
/// table (one number per 64 KiB of its address range) that describes the
/// destination, filled in when the title submits the batch, so it is valid
/// here. It is only ever overwritten: an address the title unmapped keeps
/// the number of the page it had, which the title maps elsewhere soon after,
/// so a number the title owns says nothing about whether it is the right
/// one ([`half_submits`]). Page 0 does (an address never mapped yet): a list
/// with a page the title does not own is read again for a while, up to
/// 1.5 s; what it holds then is used as it is.
fn page_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    let mut pages = read_list(list, offset, len);
    if super::xmem::pages_known(&pages, offset, len) {
        return pages;
    }
    // Timed from here: what took long before was the lock on the page table
    // (which the title's mapping calls hold), not the list.
    let started = std::time::Instant::now();
    let mut known = false;
    while !known && started.elapsed().as_millis() < 1500 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        pages = read_list(list, offset, len);
        known = super::xmem::pages_known(&pages, offset, len);
    }
    tracing::warn!(
        ms = started.elapsed().as_millis() as u64,
        known,
        "dstorage: a destination's page list was not filled in yet"
    );
    pages
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
/// `IDStorageQueueX`, then `X1` (`EnqueueSetEvent`) and `X2` (`Query1`):
/// one object answers for all three, whatever id the queue was asked for.
/// Padded as `FILE_VTABLE`.
static QUEUE_VTABLE: Methods<16> = Methods([
    query_instance::<Queue> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (),   // 0x18
    enqueue_status as *const (),    // 0x20
    enqueue_signal as *const (),    // 0x28
    submit as *const (),            // 0x30
    cancel_with_tag as *const (),   // 0x38
    close as *const (),             // 0x40
    error_event as *const (),       // 0x48
    error_record as *const (),      // 0x50
    query as *const (),             // 0x58
    enqueue_set_event as *const (), // 0x60
    query1 as *const (),            // 0x68
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::modules::xgameruntime::method;

    fn call<F: Copy>(object: *mut c_void, slot: usize) -> F {
        // SAFETY: every object here starts with the runtime header.
        method(unsafe { &*object.cast::<Object>() }, slot)
    }

    fn factory() -> *mut c_void {
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        factory
    }

    fn open(path: &std::path::Path) -> *mut c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let open: extern "system" fn(*mut c_void, *const u16, *const Guid, Out) -> HRESULT =
            call(factory(), 0x20);
        let mut file = std::ptr::null_mut();
        assert_eq!(
            open(factory(), wide.as_ptr(), std::ptr::null(), &mut file),
            S_OK
        );
        file
    }

    fn status_array(capacity: u32) -> *mut c_void {
        let create: extern "system" fn(
            *mut c_void,
            u32,
            *const c_char,
            *const Guid,
            Out,
        ) -> HRESULT = call(factory(), 0x28);
        let mut array = std::ptr::null_mut();
        let name = c"test".as_ptr();
        assert_eq!(
            create(factory(), capacity, name, std::ptr::null(), &mut array),
            S_OK
        );
        array
    }

    fn new_queue(source_type: u64) -> *mut c_void {
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type,
            capacity: 0x80,
            priority: 0,
            name: c"test".as_ptr(),
            options: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        queue
    }

    fn request(
        options: u64,
        destination: *mut c_void,
        destination_size: usize,
        source: *const c_void,
        offset: u64,
        source_size: usize,
    ) -> Request {
        Request {
            options,
            destination,
            page_offset: 0,
            destination_size: destination_size as u32,
            source,
            offset,
            source_size: source_size as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn enqueue(queue: *mut c_void, request: &Request) {
        let f: extern "system" fn(*mut c_void, *const Request) = call(queue, 0x18);
        f(queue, request);
    }

    fn enqueue_status(queue: *mut c_void, array: *mut c_void, index: u32) {
        let f: extern "system" fn(*mut c_void, *mut c_void, u32) = call(queue, 0x20);
        f(queue, array, index);
    }

    fn void(object: *mut c_void, slot: usize) {
        let f: extern "system" fn(*mut c_void) = call(object, slot);
        f(object);
    }

    fn result(array: *mut c_void, index: u32) -> HRESULT {
        let f: extern "system" fn(*mut c_void, u32) -> HRESULT = call(array, 0x20);
        f(array, index)
    }

    /// Polls as the title does, then returns the entry's result.
    fn wait(array: *mut c_void, index: u32) -> HRESULT {
        let done: extern "system" fn(*mut c_void, u32) -> bool = call(array, 0x18);
        let start = Instant::now();
        while !done(array, index) {
            assert!(start.elapsed() < Duration::from_secs(10), "never completed");
            std::thread::sleep(Duration::from_millis(1));
        }
        result(array, index)
    }

    fn file_with(bytes: &[u8]) -> (tempfile::TempDir, *mut c_void) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, bytes).unwrap();
        let file = open(&path);
        (dir, file)
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn request_layout_is_the_titles() {
        assert_eq!(size_of::<Request>(), 0x48);
        assert_eq!(std::mem::offset_of!(Request, destination_size), 0x18);
        assert_eq!(std::mem::offset_of!(Request, source), 0x20);
        assert_eq!(std::mem::offset_of!(Request, source_size), 0x30);
        assert_eq!(std::mem::offset_of!(Request, name), 0x40);
        assert_eq!(std::mem::offset_of!(QueueDesc, options), 0x18);
    }

    fn compress_zlib(plain: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(plain.len())];
        let (packed, rc) =
            zlib_rs::compress_slice(&mut buf, plain, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        packed.to_vec()
    }

    #[test]
    fn raw_and_zlib_reads_from_a_file() {
        let plain = pattern(300_000);
        let packed = compress_zlib(&plain);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));

        let mut raw = vec![0u8; 1000];
        let mut inflated = vec![0u8; plain.len()];
        let at = |b: &mut Vec<u8>| b.as_mut_ptr().cast();
        enqueue(queue, &request(0, at(&mut raw), 1000, file, 5000, 1000));
        let offset = plain.len() as u64;
        let zlib = request(
            ZLIB,
            at(&mut inflated),
            plain.len(),
            file,
            offset,
            packed.len(),
        );
        enqueue(queue, &zlib);
        enqueue_status(queue, array, 0);
        assert_eq!(result(array, 0), E_PENDING, "pending until done");
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(raw, plain[5000..6000]);
        assert_eq!(inflated, plain);
        void(queue, 0x40);
    }

    /// A request names the file it reads, for its failure's warning; one
    /// whose bytes are no zlib stream fails as bad data; a memory source
    /// names no file.
    #[test]
    fn a_request_names_the_file_it_reads() {
        let (dir, file) = file_with(b"these bytes are no zlib stream");
        let mut out = vec![0u8; 64];
        let r = request(ZLIB, out.as_mut_ptr().cast(), out.len(), file, 0, 30);
        assert_eq!(source_path(&r), dir.path().join("data.bin").to_string_lossy());
        assert_eq!(execute(&r), Err(INVALID_DATA));
        let source = [0u8; 4];
        let memory = request(ZLIB | MEMORY_SOURCE, out.as_mut_ptr().cast(), out.len(), source.as_ptr().cast(), 0, 4);
        assert_eq!(source_path(&memory), "");
    }

    #[test]
    fn memory_sources_inflate_too() {
        let plain = pattern(70_000);
        let packed = compress_zlib(&plain);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut out = vec![0u8; plain.len()];
        let options = ZLIB | MEMORY_SOURCE;
        let r = request(
            options,
            out.as_mut_ptr().cast(),
            out.len(),
            packed.as_ptr().cast(),
            0,
            packed.len(),
        );
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, plain);
    }

    #[test]
    fn statuses_complete_in_order_with_the_first_failure() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(3));
        // Requests in flight together run in any order, so none of them
        // shares a destination (failed ones leave theirs undefined).
        let mut buffers = [[0u8; 16]; 5];
        let [failed, failed_too, out, other, bcpack] = buffers.each_mut().map(|b| b.as_mut_ptr().cast());

        // Segment 0: a read past the end, then a bad stream; the first wins.
        enqueue(queue, &request(0, failed, 16, file, 4090, 16));
        enqueue(queue, &request(ZLIB, failed_too, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        // Segment 1: two reads.
        enqueue(queue, &request(0, other, 16, file, 0, 16));
        enqueue(queue, &request(0, out, 16, file, 100, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        // Segment 2: a BCPack request (BC7) whose stream is empty fails.
        with_test_tables();
        enqueue(queue, &request(7 << 1, bcpack, 16, file, 0, 0));
        enqueue_status(queue, array, 2);
        void(queue, 0x30);

        assert_eq!(wait(array, 2), INVALID_DATA);
        assert_eq!(result(array, 0), END_OF_FILE);
        assert_eq!(result(array, 1), S_OK);
        assert_eq!(buffers[2], contents[100..116]);
        assert_eq!(buffers[3], contents[..16]);
    }

    fn error_event(queue: *mut c_void) -> HANDLE {
        let f: extern "system" fn(*mut c_void) -> HANDLE = call(queue, 0x48);
        let event = f(queue);
        assert!(!event.is_null());
        event
    }

    fn signaled(event: HANDLE) -> bool {
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: the queue's event, open while the queue is.
        unsafe { WaitForSingleObject(event, 0) == 0 }
    }

    /// `RetrieveErrorRecord` into a record filled with garbage first.
    fn retrieve(queue: *mut c_void) -> (u32, ErrorRecord) {
        let f: extern "system" fn(*mut c_void, *mut ErrorRecord) = call(queue, 0x50);
        let mut bytes = [0xa5u8; size_of::<ErrorRecord>()];
        let record = bytes.as_mut_ptr().cast::<ErrorRecord>();
        f(queue, record);
        // SAFETY: written whole above.
        let record = unsafe { record.read_unaligned() };
        (record.failure_count, record)
    }

    /// A failed request sets the queue's error event; the record counts
    /// the failures since the last retrieval and names the first enqueued,
    /// then is empty again.
    #[test]
    fn a_failed_request_is_in_the_error_record() {
        let contents = pattern(4096);
        let (dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(2));
        let event = error_event(queue);
        let mut buffers = [[0u8; 16]; 3];
        let [past_end, bad_stream, fine] = buffers.each_mut().map(|b| b.as_mut_ptr().cast());
        let mut past = request(0, past_end, 16, file, 4090, 16);
        past.tag = 0x1234;
        past.name = c"past the end".as_ptr();
        enqueue(queue, &request(0, fine, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert!(!signaled(event), "nothing failed yet");

        enqueue(queue, &past);
        enqueue(queue, &request(ZLIB, bad_stream, 16, file, 0, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        assert_eq!(wait(array, 1), END_OF_FILE);
        assert!(signaled(event));
        let (count, record) = retrieve(queue);
        assert_eq!(count, 2);
        let failure = (record.hresult, record.command_type);
        assert_eq!(failure, (END_OF_FILE, COMMAND_REQUEST));
        assert_eq!(record.options, 0);
        assert_eq!(record.destination, past_end);
        assert_eq!((record.destination_size, record.source_size), (16, 16));
        assert_eq!((record.file_offset, record.tag), (4090, 0x1234));
        assert!(record.source.is_null());
        let len = record.filename.iter().position(|&c| c == 0).unwrap();
        let path = String::from_utf16(&record.filename[..len]).unwrap();
        assert_eq!(std::path::Path::new(&path), dir.path().join("data.bin"));
        let name = CStr::from_bytes_until_nul(&record.name).unwrap();
        assert_eq!(name, c"past the end");

        // Retrieved: no failures, the event reset.
        assert!(!signaled(event));
        let (count, record) = retrieve(queue);
        let none = (count, record.command_type, record.hresult);
        assert_eq!(none, (0, COMMAND_NONE, 0));
        void(queue, 0x40);
    }

    #[test]
    fn half_a_queue_waits_for_the_submit() {
        use crate::modules::xmem;
        // Two pages the title owns: the one its list still names from
        // earlier, and the one it maps for this batch when it submits.
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let [stale, right] = pages;
        let plain = pattern(64);
        let mut list = [stale];
        let (queue, array) = (new_queue(1), status_array(1));
        // More than half of the queue's 128.
        for i in 0..100 {
            let mut r = request(
                PAGE_DESTINATION | MEMORY_SOURCE,
                list.as_mut_ptr().cast(),
                plain.len(),
                plain.as_ptr().cast(),
                0,
                plain.len(),
            );
            r.page_offset = i * 64;
            enqueue(queue, &r);
        }
        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: our own list, which a worker may be reading.
        unsafe { std::ptr::write_volatile(list.as_mut_ptr(), right) };
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        let bytes = |page: usize| -> Vec<u8> {
            xmem::page_window(&[page], 0, 6400).unwrap().bytes().to_vec()
        };
        assert!(bytes(stale) == [0; 6400], "written to the page the list named before");
        assert!(bytes(right) == plain.repeat(100), "not written to the page the list names");
    }

    #[test]
    fn a_full_queue_submits_itself() {
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4,
            priority: 1,
            name: c"small".as_ptr(),
            options: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut outs = [[0u8; 16]; 4];
        for out in &mut outs[..2] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        enqueue_status(queue, array, 0);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(result(array, 0), E_PENDING, "three of four: not submitted");
        // One more than fits: would wait for good.
        for out in &mut outs[2..] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        assert_eq!(wait(array, 0), S_OK);
        void(queue, 0x40);
        assert!(outs[..2].iter().all(|out| out[..] == pattern(64)[8..24]));
    }

    /// A stand-in `ID3D12Fence`: its references and the value signalled.
    #[repr(C)]
    struct TestFence {
        vtable: *const Methods<11>,
        refs: AtomicU32,
        value: AtomicU64,
    }

    extern "system" fn fence_add_ref(this: *const TestFence) -> u32 {
        // SAFETY: the test's fence.
        unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
    }
    extern "system" fn fence_release(this: *const TestFence) -> u32 {
        // SAFETY: as above.
        unsafe { &*this }.refs.fetch_sub(1, Ordering::Relaxed) - 1
    }
    extern "system" fn fence_signal(this: *const TestFence, value: u64) -> HRESULT {
        // SAFETY: as above.
        unsafe { &*this }.value.store(value, Ordering::Release);
        S_OK
    }

    static TEST_FENCE_TABLE: Methods<11> = Methods({
        let mut table = [std::ptr::null::<()>(); 11];
        table[1] = fence_add_ref as *const ();
        table[2] = fence_release as *const ();
        table[10] = fence_signal as *const ();
        table
    });

    #[test]
    fn signals_and_events_come_after_the_reads_before_them() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        let (_dir, file) = file_with(&pattern(64));
        let queue = new_queue(0);
        let fence = TestFence {
            vtable: &TEST_FENCE_TABLE,
            refs: AtomicU32::new(1),
            value: AtomicU64::new(0),
        };
        let fence_ptr = (&raw const fence).cast_mut().cast::<c_void>();
        // SAFETY: an unnamed manual-reset event.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        let signal: extern "system" fn(*mut c_void, *mut c_void, u64) = call(queue, 0x28);
        signal(queue, fence_ptr, 5);
        let set_event: extern "system" fn(*mut c_void, HANDLE) = call(queue, 0x60);
        set_event(queue, event);
        assert_eq!(fence.refs.load(Ordering::Relaxed), 2, "held while queued");
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(fence.value.load(Ordering::Acquire), 0, "signalled before the submit");
        void(queue, 0x30);
        // SAFETY: our event.
        assert_eq!(unsafe { WaitForSingleObject(event, 10_000) }, WAIT_OBJECT_0);
        // The fence is signalled on the signal thread, so it may come a little after.
        let start = std::time::Instant::now();
        while fence.refs.load(Ordering::Acquire) != 1 {
            assert!(start.elapsed() < Duration::from_secs(10), "never signalled");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(fence.value.load(Ordering::Acquire), 5);
        assert_eq!(out[..], pattern(64)[8..24], "the event came before the read finished");
        void(queue, 0x40);
        // SAFETY: our event.
        unsafe { CloseHandle(event) };
    }

    #[test]
    fn older_factory_ids_and_file_handles() {
        for iid in [FACTORY_X, FACTORY_X1] {
            let mut f = std::ptr::null_mut();
            assert_eq!(DStorageGetFactory(&iid, &mut f), S_OK, "{iid}");
            assert_eq!(f, factory());
        }
        let (_dir, file) = file_with(&pattern(1234));
        let get: extern "system" fn(*mut c_void) -> HANDLE = call(file, 0x20);
        let handle = get(file);
        assert!(!handle.is_null());
        let mut size = 0i64;
        // SAFETY: the handle we were given, ours to close.
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::Storage::FileSystem::GetFileSizeEx;
            assert_ne!(GetFileSizeEx(handle, &mut size), 0);
            assert_ne!(CloseHandle(handle), 0);
        }
        assert_eq!(size, 1234);
        // Close, then the last reference.
        void(file, 0x18);
        void(file, 0x10);
    }

    #[test]
    fn a_queue_without_options_submits_itself_at_half() {
        /// `DSTORAGE_QUEUE_DESC`: no options.
        #[repr(C)]
        struct Desc {
            source_type: u64,
            capacity: u16,
            priority: i8,
            name: *const c_char,
        }
        assert_eq!(size_of::<Desc>(), 0x18);
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const Desc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x18);
        let desc = Desc {
            source_type: 0,
            capacity: 4,
            priority: 0,
            name: c"auto".as_ptr(),
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        enqueue_status(queue, array, 0);
        // Two of four: submitted without the title's submit.
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out[..], pattern(64)[8..24]);
        void(queue, 0x40);
    }

    #[test]
    fn query_reports_the_description_and_room() {
        let queue = new_queue(1);
        let mut info1 = [0u8; 0x28];
        let query1: extern "system" fn(*mut c_void, *mut u8) = call(queue, 0x68);
        query1(queue, info1.as_mut_ptr());
        let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
        assert_eq!(info1[0], 1, "source type");
        assert_eq!(u16_at(&info1, 8), 0x80, "capacity");
        assert_eq!(info1[0x18], 1, "options: auto-submit disabled");
        assert_eq!(u16_at(&info1, 0x20), 0x7f, "empty slots, one kept free");
        let mut info = [0u8; 0x20];
        let query: extern "system" fn(*mut c_void, *mut u8) = call(queue, 0x58);
        query(queue, info.as_mut_ptr());
        assert_eq!(u16_at(&info, 8), 0x80);
        assert_eq!(u16_at(&info, 0x18), 0x7f);
        let (count, _) = retrieve(queue);
        assert_eq!(count, 0, "no failures");
        assert!(!signaled(error_event(queue)));
        void(queue, 0x40);
    }

    #[test]
    fn a_list_that_changes_during_the_write_has_its_new_pages_written() {
        use crate::modules::xmem;
        let mut pages = [0usize; 4];
        let mut n = 4;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        // In place (consecutive pages) and through a buffer.
        for old in [[pages[0], pages[1]], [pages[1], pages[0]]] {
            let new = [pages[3], pages[2]];
            let mut list = old;
            let at = list.as_mut_ptr();
            let len = PAGE + 100;
            let r = request(PAGE_DESTINATION, at.cast(), len, std::ptr::null(), 0, len);
            let mut runs = 0;
            let written = into_destination(&r, len, |out| {
                runs += 1;
                out.fill(0xa5);
                // SAFETY: our own list.
                unsafe { at.cast::<[usize; 2]>().write_volatile(new) };
                Ok(out.len())
            });
            assert_eq!((written, runs), (Ok(()), 2));
            assert!(xmem::page_window(&new[..1], 0, PAGE).unwrap().bytes().iter().all(|&b| b == 0xa5));
            assert!(xmem::page_window(&new[1..], 0, 100).unwrap().bytes().iter().all(|&b| b == 0xa5));
            for page in new {
                xmem::page_window(&[page], 0, PAGE).unwrap().bytes().fill(0);
            }
        }
    }

    #[test]
    fn a_read_into_memory_guarded_for_a_moment_is_tried_again() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, PAGE_READONLY, VirtualAlloc, VirtualProtect,
        };
        let plain = pattern(3 * 4096);
        let (_dir, file) = file_with(&plain);
        // SAFETY: a fresh allocation; its middle page is read-only until the
        // thread opens it, as a guard of the GPU side's would be.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), plain.len(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert_ne!(at, 0);
        let protect = move |to| {
            let mut old = 0;
            // SAFETY: as above.
            unsafe { VirtualProtect((at + 4096) as *const _, 4096, to, &mut old) }
        };
        assert_ne!(protect(PAGE_READONLY), 0);
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            protect(PAGE_READWRITE)
        });
        let r = request(0, at as *mut c_void, plain.len(), file, 0, plain.len());
        assert_eq!(execute(&r), Ok(()));
        assert_ne!(opener.join().unwrap(), 0);
        // SAFETY: as above, all of it readable.
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, plain.len()) }, plain);
    }

    /// What ways of reading a file give, at `VICTORY_BENCH_FILE` (a file of
    /// the title's, only read): 24 threads, requests of 48 KiB at random,
    /// first from places nobody read lately, then the same once more.
    /// `VICTORY_BENCH_FILE=... cargo test --release -p victory-hle --lib
    /// read_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn read_bench() {
        const THREADS: usize = 24;
        const SIZE: usize = 48 << 10;
        const READS: usize = 12_000;
        let path = std::env::var("VICTORY_BENCH_FILE").expect("VICTORY_BENCH_FILE");
        let len = std::fs::metadata(&path).unwrap().len();
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 | 1;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..2 {
            for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct] {
                let file = Files::open_for_test(&path, mode);
                let at: Vec<u64> = (0..READS).map(|_| (random() % (len - SIZE as u64)) & !15).collect();
                for pass in ["cold", "again"] {
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let busy = AtomicU64::new(0);
                    let start = Instant::now();
                    std::thread::scope(|s| {
                        for _ in 0..THREADS {
                            s.spawn(|| {
                                let mut out = vec![0u8; SIZE];
                                while let Some(&at) = at.get(next.fetch_add(1, Ordering::Relaxed)) {
                                    let began = Instant::now();
                                    let mut done = 0;
                                    while done < SIZE {
                                        done += file.read_at(&mut out[done..], at + done as u64).unwrap();
                                    }
                                    busy.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                                }
                            });
                        }
                    });
                    let took = start.elapsed().as_secs_f64();
                    println!(
                        "{round} {mode:?} {pass}: {:.0} MB/s, {:.2} ms a read",
                        (READS * SIZE) as f64 / took / 1e6,
                        busy.load(Ordering::Relaxed) as f64 / READS as f64 / 1e3
                    );
                }
            }
        }
    }

    /// Inflate and BCPack speed on one worker, over chunks taken from a
    /// title's packs: `VICTORY_BENCH_CHUNKS` names a folder with
    /// `chunks.bin` and `chunks.tsv` (kind, offset, packed size, size; kind
    /// 32 zlib, else BCPack with the BC number in kind >> 2).
    /// `cargo test -p victory-hle --release decode_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn decode_bench() {
        let dir = std::path::PathBuf::from(std::env::var("VICTORY_BENCH_CHUNKS").expect("VICTORY_BENCH_CHUNKS"));
        let blob = std::fs::read(dir.join("chunks.bin")).unwrap();
        let index = std::fs::read_to_string(dir.join("chunks.tsv")).unwrap();
        let tables = Tables::builtin().unwrap();
        let mut kinds: BTreeMap<u32, Vec<(usize, usize, usize)>> = BTreeMap::new();
        for line in index.lines() {
            let v: Vec<usize> = line.split('\t').map(|f| f.parse().unwrap()).collect();
            kinds.entry(v[0] as u32).or_default().push((v[1], v[2], v[3]));
        }
        let mut out = Vec::new();
        for (kind, chunks) in &kinds {
            let (mut failed, mut bytes, mut packed) = (0, 0, 0);
            let start = Instant::now();
            for &(at, len, size) in chunks {
                out.resize(size, 0);
                let source = &blob[at..at + len];
                let ok = if *kind == 32 {
                    inflate(source, &mut out).is_ok()
                } else {
                    bcpack::decode((kind >> 2) as u8, source, &mut out, &tables).is_ok()
                };
                failed += usize::from(!ok);
                (bytes, packed) = (bytes + size, packed + len);
            }
            let took = start.elapsed().as_secs_f64();
            println!(
                "kind {kind}: {} chunks, {} failed, {:.1} MB packed, {:.1} MB out, {:.0} MB/s out, {:.1} us a chunk",
                chunks.len(),
                failed,
                packed as f64 / 1e6,
                bytes as f64 / 1e6,
                bytes as f64 / took / 1e6,
                took * 1e6 / chunks.len() as f64
            );
        }
    }

    /// Every way of reading a file gives its bytes, also past its end.
    #[test]
    fn every_way_of_reading_gives_the_same_bytes() {
        let plain = pattern(300_001);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, &plain).unwrap();
        for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct] {
            let file = Files::open_for_test(path.to_str().unwrap(), mode);
            for (at, len) in [(0, 4096), (1, 100), (4095, 2), (8192, 200_000), (12_345, 250_000), (299_990, 11), (300_000, 1)] {
                let mut out = vec![0u8; len];
                let mut done = 0;
                while done < len {
                    let n = file.read_at(&mut out[done..], (at + done) as u64).unwrap();
                    assert_ne!(n, 0, "{mode:?} {at} {len}");
                    done += n;
                }
                assert!(out == plain[at..at + len], "{mode:?} {at} {len}");
            }
            let mut out = [0u8; 16];
            assert_eq!(file.read_at(&mut out, 299_999).unwrap(), 2, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 300_001).unwrap(), 0, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 400_000).unwrap(), 0, "{mode:?}");
        }
    }

    /// Lanes without workers: what `start` picks, and when statuses land.
    fn lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            blocked: None,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            done: Default::default(),
            refused: 0,
            bcpack: Default::default(),
            since: None,
            running_since: HashMap::new(),
            soft_bg_window_start: None,
            soft_bg_window_bytes: 0,
            soft_c0_window_bytes: 0,
            running_bg: 0,
            running_c0: 0,
            destinations: Default::default(),
            queued_reqs: 0,
            queued_bytes: 0,
        }
    }

    fn read(lanes: &mut Lanes, id: u64, options: u64, size: u32) {
        let mut r = request(options, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
        (r.destination_size, r.source_size) = (size, size);
        let lane = lanes.lanes.get_mut(&id).unwrap();
        let note = Note::default();
        lane.unsubmitted.push(Command::Read(Read { request: r, note, effective_class: None, #[cfg(windows)] into: None }));
    }

    #[test]
    fn priorities_share_by_bytes_about_tenfold() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 4096));
        l.lanes.insert(1, Lane::new(1, 4096));
        l.lanes.insert(2, Lane::new(2, 4096)); // real-time: as high
        for _ in 0..400 {
            for id in 0..3 {
                read(&mut l, id, 0, 4096);
            }
        }
        (0..3).for_each(|id| l.submit(id, false));
        let mut started = [0u32; 3];
        for _ in 0..330 {
            let job = l.start().unwrap();
            started[job.lane as usize] += 1;
            l.finish(&job, Ok(()));
        }
        // Normal gets about a tenth of what high and real-time get together.
        assert_eq!(started[1] + started[2], 300, "{started:?}");
        assert_eq!(started[0], 30, "{started:?}");
        assert!(started[1].abs_diff(started[2]) <= 1, "{started:?}");
    }

    #[test]
    fn staging_bounds_compressed_bytes_in_flight() {
        let mut l = lanes(100);
        l.lanes.insert(0, Lane::new(0, 64));
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, 0, 1000); // raw: straight to its destination
        l.submit(0, false);
        let first = l.start().unwrap();
        assert!(l.start().is_none(), "60 + 60 > 100");
        l.finish(&first, Ok(()));
        let second = l.start().unwrap();
        let raw = l.start().unwrap();
        assert_eq!((second.staging, raw.staging), (60, 0));
        // Alone, a request larger than the buffer still runs.
        read(&mut l, 0, ZLIB, 500);
        l.submit(0, false);
        assert!(l.start().is_none());
        l.finish(&second, Ok(()));
        assert!(l.start().is_some());
    }

    #[test]
    fn a_status_waits_for_every_earlier_read() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        let status = |index| {
            add_ref_instance(array);
            Command::Status(Status { array, index, enqueued: 0 })
        };
        read(&mut l, 0, 0, 16);
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(0));
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(1));
        // SAFETY: an array we created.
        for entry in unsafe { &(*array).state.entries }.iter() {
            entry.store(E_PENDING, Ordering::Release);
        }
        l.submit(0, false);
        let jobs: Vec<Job> = (0..3).map(|_| l.start().unwrap()).collect();
        // The last read and the first finish; the second then fails.
        l.finish(&jobs[2], Ok(()));
        l.finish(&jobs[0], Ok(()));
        let results = || (result(array.cast(), 0), result(array.cast(), 1));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(&jobs[1], Err(INVALID_DATA));
        assert_eq!(results(), (INVALID_DATA, S_OK));
    }

    #[test]
    fn zlib_then_bcpack() {
        with_test_tables();
        let packed = compress_zlib(&BC4_STREAM);
        let (_dir, file) = file_with(&packed);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        let options = ZLIB | 4 << 1;
        let mut r = request(options, out.as_mut_ptr().cast(), 16, file, 0, packed.len());
        r.intermediate_size = BC4_STREAM.len() as u32;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    /// BCPack tables we made (uniform models; BC4 index pairs: low 3 bits,
    /// next 3 bits), in a folder kept for the test process.
    fn with_test_tables() {
        static DIR: OnceLock<()> = OnceLock::new();
        DIR.get_or_init(|| {
            let mut t = Vec::new();
            for m in 0..128 {
                let g = m / 16;
                for b in 0..9 {
                    let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                    t.extend_from_slice(&f.to_le_bytes());
                }
            }
            t.extend([0; 256 + 64 + 256]);
            t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4));
            t.resize(bcpack::TABLES_SIZE, 0);
            let dir = tempfile::tempdir().unwrap().keep();
            std::fs::write(dir.join("tables.bin"), t).unwrap();
            use_bcpack_tables(dir);
        });
    }

    /// Two BC4 blocks from the format's test encoder: endpoints 10, -3 with
    /// indices p -> p & 7, then the same block plus 1 everywhere.
    const BC4_STREAM: [u8; 88] = [
        0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 4, 4, 4, 4, 1, 1, 1, 1, 0x10, 0x10, 0x10, 0x10, 2, 1,
        0, 0, 0, 0, 0, 0, 0, 0, 0x14, 5, 0x20, 0x68, 0xb0, 0xf8, 3, 3, 2, 2, 0x24, 0x24, 0x24,
        0x24, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 0x10, 0x10, 0x10, 0x10, 0, 0, 0, 0,
        0x20, 0x68, 0xb0, 0xf8, 0x24, 0x24, 0x24, 0x24, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    /// What `BC4_STREAM` unpacks to.
    fn bc4_blocks() -> [u8; 16] {
        let code = [0u64, 2, 3, 4, 5, 6, 7, 1];
        let block = |e0: u64, e1: u64, add: usize| {
            let bits = (0..16).fold(0, |a, p| a | code[(p + add) & 7] << (16 + 3 * p));
            (e0 | e1 << 8 | bits).to_le_bytes()
        };
        let mut out = [0; 16];
        out[..8].copy_from_slice(&block(138, 125, 0));
        out[8..].copy_from_slice(&block(139, 126, 1));
        out
    }

    #[test]
    fn bcpack_requests_unpack_into_the_destination() {
        with_test_tables();
        let mut contents = pattern(100);
        contents.extend_from_slice(&BC4_STREAM);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(4 << 1, out.as_mut_ptr().cast(), 16, file, 100, 88));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn a_closed_queue_completes_nothing() {
        let (_dir, file) = file_with(&pattern(64));
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x40);
        void(queue, 0x30);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(result(array, 0), E_PENDING);
        assert_eq!(out, [0; 16]);
    }

    #[test]
    fn physical_page_destinations() {
        use crate::modules::xmem;
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(
            xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()),
            1
        );
        // Where the title would see them: a reservation of 64 KiB pages.
        let mapped = xmem::XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            0x2000 | 0x2040_0000, // reserve, 64 KiB pages
            0,
            0x04,
        );
        assert!(!mapped.is_null());
        assert_eq!(
            xmem::XMemMapPhysicalPages(mapped, 2, pages.as_ptr()),
            mapped
        );

        let plain = pattern(100);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            pages.as_mut_ptr().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        r.page_offset = (PAGE - 40) as u64; // across the page boundary
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        // SAFETY: both pages are mapped read-write.
        let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>().add(PAGE - 40), 100) };
        assert_eq!(seen, plain);
    }
    #[test]
    fn zlib_into_pages_in_place_and_across_allocations() {
        use crate::modules::xmem;
        let allocate = |n: usize| {
            let (mut pages, mut given) = (vec![0usize; n], n);
            assert_eq!(
                xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
                1
            );
            pages
        };
        let (a, b) = (allocate(3), allocate(1));
        let plain = pattern(2 * PAGE + 100);
        let packed = compress_zlib(&plain);
        // One allocation's pages in order (one window), then pages of two
        // (through a buffer), both from 50 bytes into the first.
        let mut destinations = [a.clone(), vec![a[0], a[1], b[0]]];
        let (queue, array) = (new_queue(1), status_array(1));
        for pages in &mut destinations {
            let mut r = request(
                ZLIB | PAGE_DESTINATION | MEMORY_SOURCE,
                pages.as_mut_ptr().cast(),
                plain.len(),
                packed.as_ptr().cast(),
                0,
                packed.len(),
            );
            r.page_offset = 50;
            enqueue(queue, &r);
        }
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        for pages in &destinations {
            let mapped = xmem::XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                0x2000 | 0x2040_0000, // reserve, 64 KiB pages
                0,
                0x04,
            );
            assert!(!mapped.is_null());
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, pages.as_ptr()),
                mapped
            );
            // SAFETY: all three pages are mapped read-write.
            let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), 3 * PAGE) };
            assert!(seen[..50].iter().all(|&b| b == 0));
            assert_eq!(seen[50..50 + plain.len()], plain);
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, std::ptr::null()),
                mapped
            );
        }
        assert_eq!(xmem::XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(xmem::XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn zlib_inflate_handles_short_exact_empty_and_bad_streams() {
        let plain = pattern(65_537);
        let packed = compress_zlib(&plain);

        // Exact fit.
        let mut exact = vec![0u8; plain.len()];
        assert_eq!(inflate(&packed, &mut exact), Ok(plain.len()));
        assert_eq!(exact, plain);

        // Short stream into a larger buffer passes and returns bytes written;
        // guard bytes outside the slice passed to `inflate` stay untouched.
        let mut larger = vec![0xAA; plain.len() + 64];
        assert_eq!(
            inflate(&packed, &mut larger[..plain.len() + 32]),
            Ok(plain.len())
        );
        assert_eq!(&larger[..plain.len()], &plain[..]);
        assert!(larger[plain.len() + 32..].iter().all(|&b| b == 0xAA));

        // Empty valid stream passes for empty or non-empty destinations.
        let empty = compress_zlib(&[]);
        assert_eq!(inflate(&empty, &mut []), Ok(0));
        let mut scratch = [0x55u8; 4];
        assert_eq!(inflate(&empty, &mut scratch), Ok(0));

        // Oversized stream (destination too small, including empty) fails.
        let mut small = vec![0u8; plain.len() - 1];
        assert_eq!(inflate(&packed, &mut small), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut []), Err(INVALID_DATA));

        // Truncated stream (missing trailer or payload bytes) fails.
        let mut out = vec![0u8; plain.len()];
        assert_eq!(
            inflate(&packed[..packed.len() - 1], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(
            inflate(&packed[..packed.len() / 2], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(inflate(&[], &mut out), Err(INVALID_DATA));

        // Corrupt Adler-32 trailer fails.
        let mut bad_adler = packed.clone();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert_eq!(inflate(&bad_adler, &mut out), Err(INVALID_DATA));

        // Corrupt header/payload fails, and subsequent valid inflate on the
        // same thread still succeeds (verifies thread-local state reset).
        let mut bad_body = packed.clone();
        bad_body[2] ^= 0xFF;
        assert_eq!(inflate(&bad_body, &mut out), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut out), Ok(plain.len()));
        assert_eq!(out, plain);
    }

    /// The legacy CreateQueue (factory 0x18) takes the description without
    /// options; QueryInterface answers for IUnknown and nulls `*out`
    /// otherwise, and so does DStorageGetFactory for an unknown id.
    #[test]
    fn the_legacy_queue_creation_and_query_interface() {
        let data = pattern(64);
        let (_dir, file) = file_with(&data);
        let create: extern "system" fn(*mut c_void, *const u8, *const Guid, Out) -> HRESULT = call(factory(), 0x18);
        // DSTORAGE_QUEUE_DESC: source type, capacity, priority, name.
        let mut desc = [0u8; 0x18];
        desc[8..10].copy_from_slice(&64u16.to_le_bytes());
        desc[16..].copy_from_slice(&(c"old".as_ptr() as usize).to_le_bytes());
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), desc.as_ptr(), std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, data[..16]);

        type Query = extern "system" fn(*mut c_void, *const Guid, Out) -> HRESULT;
        let other = Guid::new(1, 2, 3, [4; 8]);
        for object in [factory(), queue, array] {
            let mut found = std::ptr::null_mut();
            assert_eq!(call::<Query>(object, 0)(object, &IUNKNOWN, &mut found), S_OK);
            assert_eq!(found, object);
            let mut found = object;
            assert_eq!(call::<Query>(object, 0)(object, &other, &mut found), E_NOINTERFACE);
            assert!(found.is_null());
        }
        let mut found = factory();
        assert_eq!(call::<Query>(found, 0)(found, &FACTORY, &mut found), S_OK);
        assert_eq!(found, factory());
        let mut f = factory();
        assert_eq!(DStorageGetFactory(&other, &mut f), E_NOINTERFACE);
        assert!(f.is_null());
        void(queue, 0x40);
        void(queue, 0x10); // the reference QueryInterface took
    }

    /// Spare buffers are kept while the bytes kept
    /// stay within the budget, counted again when one leaves, and not bounded
    /// at all with none.
    #[test]
    fn spare_buffers_are_kept_within_the_budget() {
        assert!(within(0, 100, 0), "no budget: no bound");
        assert!(within(900, 100, 1000));
        assert!(!within(901, 100, 1000));
        assert!(!within(u64::MAX, 100, 1000), "no wraparound");
        let kept = AtomicU64::new(10);
        let budget = 260;
        assert!(scratch_keep(&kept, 100, budget));
        assert!(scratch_keep(&kept, 100, budget));
        assert!(!scratch_keep(&kept, 100, budget), "a third does not fit");
        assert_eq!(kept.load(Ordering::Relaxed), 210, "and is not counted");
        scratch_left(&kept, 100);
        assert!(scratch_keep(&kept, 100, budget), "room again");
        assert!(scratch_keep(&kept, 1 << 40, 0), "no budget, no bound");
        scratch_left(&kept, 1 << 40);
        scratch_left(&kept, 200);
        assert_eq!(kept.load(Ordering::Relaxed), 10);
    }

    /// A buffer a request is done with is the next request's (the pages are
    /// already in the working set), zeroed again as `vec![0; len]` was; one
    /// larger than the spare ones is made, and one past the most a worker
    /// keeps is not kept.
    #[test]
    fn a_spare_buffer_is_reused_zeroed_and_counted_while_kept() {
        let spare = || SPARE.with_borrow(|s| s.0.len());
        // On a thread of its own: the spare buffers are the thread's. (The
        // total kept is shared with the other tests' workers, so it is only
        // bounded from below here.)
        std::thread::spawn(move || {
            let mut first = Scratch::zeroed(100_000);
            first.fill(0xAB);
            let at = first.as_ptr();
            let capacity = first.bytes.capacity();
            drop(first);
            assert_eq!(spare(), 1, "kept");
            assert!(KEPT.load(Ordering::Relaxed) >= capacity as u64, "and counted");
            let second = Scratch::zeroed(90_000);
            assert_eq!(second.as_ptr(), at, "the same memory");
            assert_eq!(second.len(), 90_000);
            assert!(second.iter().all(|&b| b == 0), "zeroed again");
            assert_eq!(spare(), 0, "in use, not spare");
            drop(second);
            // Larger than any spare one: another buffer, and both are kept.
            let big = Scratch::zeroed(capacity + 1);
            assert!(big.iter().all(|&b| b == 0));
            drop(big);
            assert_eq!(spare(), 2);
            // Past the most a worker keeps: made and let go, never kept.
            let huge = Scratch::zeroed(SPARE_MAX + 1);
            assert!(!huge.keep);
            drop(huge);
            assert_eq!(spare(), 2);
        })
        .join()
        .expect("the worker");
    }

    /// A worker keeps three spare buffers at most; the rest are let go at the
    /// end of their requests (the budget's own rules are tested above).
    #[test]
    fn a_worker_keeps_three_spare_buffers_at_most() {
        std::thread::spawn(|| {
            let held: Vec<Scratch> = (0..SPARE_COUNT + 2).map(|_| Scratch::zeroed(70_000)).collect();
            drop(held);
            assert_eq!(SPARE.with_borrow(|s| s.0.len()), SPARE_COUNT);
        })
        .join()
        .expect("the worker");
    }

    #[test]
    fn dstorage_staging_mb_and_priority_switches_respect_defaults_and_bounds() {
        // `0`, unset, or invalid preserves existing 256 MiB floor default.
        assert_eq!(dstorage_staging_override_mb_from(None), None);
        assert_eq!(dstorage_staging_override_mb_from(Some("0")), None);
        assert_eq!(dstorage_staging_override_mb_from(Some(" 0 ")), None);
        assert_eq!(dstorage_staging_override_mb_from(Some("bad")), None);
        assert_eq!(dstorage_staging_floor_bytes_from(None), 256 << 20);
        assert_eq!(dstorage_staging_floor_bytes_from(Some("0")), 256 << 20);

        // Positive overrides clamp safely to `32..=2048` MiB.
        assert_eq!(dstorage_staging_override_mb_from(Some("512")), Some(512));
        assert_eq!(dstorage_staging_floor_bytes_from(Some("512")), 512 << 20);
        assert_eq!(dstorage_staging_override_mb_from(Some("8")), Some(32));
        assert_eq!(dstorage_staging_override_mb_from(Some("8192")), Some(2048));

        // Priority: unset defaults to `-1` (`BELOW_NORMAL`), `0` sets `NORMAL` (`0`), clamped `-2..=2`.
        assert_eq!(dstorage_worker_priority_from(None), -1);
        assert_eq!(dstorage_worker_priority_from(Some("bad")), -1);
        assert_eq!(dstorage_worker_priority_from(Some("0")), 0);
        assert_eq!(dstorage_worker_priority_from(Some(" 0 ")), 0);
        assert_eq!(dstorage_worker_priority_from(Some("1")), 1);
        assert_eq!(dstorage_worker_priority_from(Some("-9")), -2);
        assert_eq!(dstorage_worker_priority_from(Some("9")), 2);

        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, GetThreadPriority, SetThreadPriority,
                THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
            };
            let handle = std::thread::spawn(|| {
                // Start at `-1` (`BELOW_NORMAL`), then apply `VICTORY_DSTORAGE_PRIORITY=0`.
                // SAFETY: sets and queries this test thread's own priority.
                unsafe {
                    let me = GetCurrentThread();
                    assert_ne!(SetThreadPriority(me, THREAD_PRIORITY_BELOW_NORMAL), 0);
                    let p0 = dstorage_worker_priority_from(Some("0"));
                    assert_ne!(SetThreadPriority(me, p0), 0);
                    assert_eq!(GetThreadPriority(me), THREAD_PRIORITY_NORMAL);
                }
            });
            assert!(handle.join().is_ok());
        }
    }

    #[test]
    fn hdd_arbiter_grants_high_priority_first_and_clook_orders_offsets() {
        let arbiter = HddArbiter::new();
        let order: Mutex<Vec<(&'static str, u8, u64)>> = Mutex::new(Vec::new());

        std::thread::scope(|s| {
            let hold = arbiter.acquire(2, 0xCAFE, 10_000);
            let specs = [
                ("low_near", 0u8, 0xCAFEu64, 10_100u64),
                ("normal_near", 1u8, 0xCAFEu64, 10_200u64),
                ("high_wrap", 2u8, 0xCAFEu64, 2_000u64),
                ("high_far", 2u8, 0xCAFEu64, 30_000u64),
                ("high_near", 2u8, 0xCAFEu64, 15_000u64),
            ];
            for (label, class, fid, off) in specs {
                let arb = &arbiter;
                let ord = &order;
                s.spawn(move || {
                    let _guard = arb.acquire(class, fid, off);
                    ord.lock().unwrap().push((label, class, off));
                    arb.advance_head(fid, off + 64);
                });
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            while arbiter.state.lock().unwrap().waiters.len() < specs.len() {
                assert!(Instant::now() < deadline, "waiters did not enqueue in time");
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(hold);
        });

        let got = order.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                ("high_near", 2, 15_000),
                ("high_far", 2, 30_000),
                ("high_wrap", 2, 2_000),
                ("normal_near", 1, 10_200),
                ("low_near", 0, 10_100),
            ]
        );
    }

    #[test]
    fn hdd_readahead_serves_adjacent_subreads_and_eof_boundaries() {
        let plain = pattern(300_001);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("levels.rpf");
        std::fs::write(&path, &plain).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let raw_reads = std::cell::Cell::new(0usize);
        let mut ra = HddReadAhead::new();

        let mut read_via_ra = |cid: u64, off: u64, buf: &mut [u8]| -> usize {
            ra.read_through(cid, off, buf, |dst, at| {
                raw_reads.set(raw_reads.get() + 1);
                file.seek_read(dst, at)
            })
            .unwrap()
        };

        // 16 adjacent 16 KiB sub-reads across `[0..262_144)` trigger only 1 OS read.
        for chunk_idx in 0..16usize {
            let at = chunk_idx * 16 * 1024;
            let mut out = vec![0u8; 16 * 1024];
            let n = read_via_ra(0xBEEF, at as u64, &mut out);
            assert_eq!(n, out.len());
            assert_eq!(&out[..], &plain[at..at + out.len()]);
            assert_eq!(raw_reads.get(), 1, "chunk {chunk_idx} should hit RAM read-ahead");
        }

        // Straddling the 256 KiB boundary fills `[249_856..300_001)` and marks `eof = true`.
        let mut cross = vec![0u8; 20_000];
        let n = read_via_ra(0xBEEF, 250_000, &mut cross);
        assert_eq!(n, 20_000);
        assert_eq!(&cross[..], &plain[250_000..270_000]);
        let after_cross_reads = raw_reads.get();
        assert!(after_cross_reads >= 2);

        // Subsequent adjacent, partial-EOF, exact-EOF, and past-EOF reads require 0 extra disk reads.
        let mut adj = vec![0u8; 10_000];
        assert_eq!(read_via_ra(0xBEEF, 270_000, &mut adj), 10_000);
        assert_eq!(&adj[..], &plain[270_000..280_000]);

        let mut tail = [0xAAu8; 32];
        assert_eq!(read_via_ra(0xBEEF, 299_995, &mut tail), 6);
        assert_eq!(&tail[..6], &plain[299_995..300_001]);

        let mut eof_buf = [0u8; 16];
        assert_eq!(read_via_ra(0xBEEF, 300_001, &mut eof_buf), 0);
        assert_eq!(read_via_ra(0xBEEF, 400_000, &mut eof_buf), 0);
        assert_eq!(raw_reads.get(), after_cross_reads);
    }

    #[test]
    fn lanes_start_for_skips_hdd_misses_and_caches_small_raw_hdd_reads() {
        let plain = pattern(32_768);
        let (_hdd_dir, hdd_file) = file_with(&plain);
        let (_ssd_dir, ssd_file) = file_with(&plain);
        // SAFETY: test-owned `Instance<File>` objects mutated before queueing work.
        unsafe {
            (*hdd_file.cast::<Instance<File>>()).state.files.is_hdd = true;
            (*ssd_file.cast::<Instance<File>>()).state.files.is_hdd = false;
        }

        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(-1, 64)); // class = 0 (Low)
        l.lanes.insert(1, Lane::new(1, 64)); // class = 2 (High)

        let push_req = |lanes: &mut Lanes, id: u64, req: Request| {
            lanes
                .lanes
                .get_mut(&id)
                .unwrap()
                .unsubmitted
                .push(Command::Read(Read {
                    request: req,
                    note: Note::default(),
                    effective_class: None,
                    #[cfg(windows)]
                    into: None,
                }));
        };

        let mem_src = [0x5Au8; 128];
        let mut out_low = [0u8; 64];
        let mut out_hdd = [0u8; 4096];
        let mut out_ssd = [0u8; 4096];
        let mut out_mem = [0u8; 128];

        // seq 0 on Low lane: fast memory request.
        push_req(
            &mut l,
            0,
            request(
                MEMORY_SOURCE,
                out_low.as_mut_ptr().cast(),
                out_low.len(),
                mem_src.as_ptr().cast(),
                0,
                out_low.len(),
            ),
        );
        // seq 1 on High lane: HDD-miss file request.
        push_req(
            &mut l,
            1,
            request(0, out_hdd.as_mut_ptr().cast(), 4096, hdd_file, 0, 4096),
        );
        // seq 2 on High lane: fast SSD file request.
        push_req(
            &mut l,
            1,
            request(0, out_ssd.as_mut_ptr().cast(), 4096, ssd_file, 4096, 4096),
        );
        // seq 3 on High lane: fast memory request.
        push_req(
            &mut l,
            1,
            request(
                MEMORY_SOURCE,
                out_mem.as_mut_ptr().cast(),
                128,
                mem_src.as_ptr().cast(),
                0,
                128,
            ),
        );

        let array = status_array(1).cast::<Instance<StatusArray>>();
        add_ref_instance(array);
        l.lanes
            .get_mut(&1)
            .unwrap()
            .unsubmitted
            .push(Command::Status(Status {
                array,
                index: 0,
                enqueued: 0,
            }));
        // SAFETY: status array created above.
        unsafe { &(*array).state.entries[0] }.store(E_PENDING, Ordering::Release);

        l.submit(0, false);
        l.submit(1, false);

        // Fast worker (`allow_hdd_miss = false`) skips seq 1 (HDD miss) and runs High fast jobs first.
        let j_ssd = l.start_for(false).expect("fast SSD job on High lane");
        assert_eq!((j_ssd.lane, j_ssd.seq, j_ssd.class), (1, 2, 2));
        let j_mem = l.start_for(false).expect("fast MEM job on High lane");
        assert_eq!((j_mem.lane, j_mem.seq, j_mem.class), (1, 3, 2));
        l.finish(&j_ssd, Ok(()));
        l.finish(&j_mem, Ok(()));
        assert_eq!(
            result(array.cast(), 0),
            E_PENDING,
            "status must wait for unstarted HDD-miss seq 1"
        );

        // Next fast pick drains Low lane's fast job, then returns None rather than blocking on HDD.
        let j_low = l.start_for(false).expect("fast MEM job on Low lane");
        assert_eq!((j_low.lane, j_low.seq, j_low.class), (0, 0, 0));
        l.finish(&j_low, Ok(()));
        assert!(l.start_for(false).is_none());
        assert_eq!(result(array.cast(), 0), E_PENDING);

        // HDD worker (`allow_hdd_miss = true`) picks seq 1, and finishing it flushes status 0.
        let j_hdd = l.start_for(true).expect("HDD-miss job on High lane");
        assert_eq!((j_hdd.lane, j_hdd.seq, j_hdd.class), (1, 1, 2));
        assert_eq!(result(array.cast(), 0), E_PENDING);
        l.finish(&j_hdd, Ok(()));
        assert_eq!(result(array.cast(), 0), S_OK);

        // Verify small (`<= 256 KiB`) raw HDD reads populate and hit `BcpackCache`.
        let cache_dir = tempfile::tempdir().unwrap();
        let cache =
            crate::modules::bcpack_cache::BcpackCache::open(cache_dir.path(), 1 << 20, false)
                .unwrap();
        let mut raw_dst = vec![0u8; 4096];
        let raw_hdd_req = request(0, raw_dst.as_mut_ptr().cast(), 4096, hdd_file, 8192, 4096);
        assert!(!request_is_fast_no_hdd_with_cache(&raw_hdd_req, Some(&cache)));
        assert_eq!(
            execute_raw_with_cache(&raw_hdd_req, 4096, Some(&cache)),
            Ok(())
        );
        assert_eq!(&raw_dst[..], &plain[8192..12_288]);

        let deadline = Instant::now() + Duration::from_secs(3);
        while !request_is_fast_no_hdd_with_cache(&raw_hdd_req, Some(&cache))
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            request_is_fast_no_hdd_with_cache(&raw_hdd_req, Some(&cache)),
            "raw <= 256 KiB HDD read must become an O(1) SSD cache hit"
        );
        raw_dst.fill(0);
        assert_eq!(
            execute_raw_with_cache(&raw_hdd_req, 4096, Some(&cache)),
            Ok(())
        );
        assert_eq!(&raw_dst[..], &plain[8192..12_288]);

        void(hdd_file, 0x10);
        void(ssd_file, 0x10);
        void(array.cast(), 0x10);
    }

    #[test]
    fn soft_mode_prioritizes_urgent_and_caps_background_window() {
        let mut l = lanes(64 << 20);
        l.lanes.insert(0, Lane::new(0, 16)); // Low
        l.lanes.insert(1, Lane::new(2, 16)); // High

        read(&mut l, 0, MEMORY_SOURCE, 5 << 20);
        read(&mut l, 0, MEMORY_SOURCE, 5 << 20);
        read(&mut l, 0, MEMORY_SOURCE, 5 << 20);
        l.submit(0, false);

        let t0 = Instant::now();
        // Cap = 8 MiB/50 ms, max_bg_running = 1:
        // First 5 MiB background job starts (`5 MiB < 8 MiB`, `running_bg = 0 < 1`).
        let (j1, w1) = l.start_for_soft(false, t0, 1, 8 << 20);
        let j1 = j1.expect("first Low job starts");
        assert!(w1.is_none());

        // Second Low job is held back by `max_bg_running == 1`, setting `starved = true`.
        let (j_blocked_conc, _) = l.start_for_soft(false, t0, 1, 8 << 20);
        assert!(j_blocked_conc.is_none());
        assert!(l.starved);

        // Urgent High (`class == 2`) job bypasses background caps completely!
        read(&mut l, 1, MEMORY_SOURCE, 16 << 20);
        l.submit(1, false);
        let (j_hi, w_hi) = l.start_for_soft(false, t0, 1, 8 << 20);
        let j_hi = j_hi.expect("urgent High job bypasses background cap");
        assert_eq!(j_hi.class, 2);
        assert!(w_hi.is_none());
        l.finish(&j_hi, Ok(()));

        // Finish first Low job -> second 5 MiB Low job starts (`5 < 8`, then `5 + 5 = 10 >= 8`).
        l.finish(&j1, Ok(()));
        let (j2, _) = l.start_for_soft(false, t0, 1, 8 << 20);
        let j2 = j2.expect("second Low job starts");
        l.finish(&j2, Ok(()));

        // Third Low job is now throttled by the 50 ms window (`10 MiB >= 8 MiB`) and returns `retry_after`.
        let (j_throttled, retry) = l.start_for_soft(false, t0 + Duration::from_millis(10), 1, 8 << 20);
        assert!(j_throttled.is_none());
        assert!(retry.is_some_and(|d| d >= Duration::from_millis(39) && d <= Duration::from_millis(41)));

        // Once the 50 ms window advances, the third Low job starts cleanly.
        let (j3, w3) = l.start_for_soft(false, t0 + Duration::from_millis(51), 1, 8 << 20);
        assert!(j3.is_some());
        assert!(w3.is_none());
    }

    #[test]
    fn stream_prefetch_classifies_files_and_preempts_inside_priority2_queues() {
        // Urgent world/collision archives always classify as class 2.
        assert_eq!(classify_request_class(r"D:\game\levels.rpf", 2 << 20, false, 0.0, 0), 2);
        assert_eq!(classify_request_class(r"D:\game\navmeshes.rpf", 512 << 10, false, 25.0, 10), 2);
        // Background audio/movies ALWAYS classify as class 0 (even at 0 m/s and low queue depth)
        // so gameplay (`ttdb`, `levels`, `anim`, `packs`, `collision`) always preempts them on HDD.
        assert_eq!(classify_request_class(r"D:\game\audio.rpf", 4 << 20, false, 0.0, 0), 0);
        assert_eq!(classify_request_class(r"D:\game\audio.rpf", 4 << 20, false, 15.0, 4), 0);
        assert_eq!(classify_request_class(r"D:\game\movies.rpf", 4 << 20, false, 0.0, 0), 0);
        assert_eq!(classify_request_class(r"D:\game\movies.rpf", 4 << 20, false, 0.0, 100), 0);
        // `anim.rpf` is gameplay (`class 1`), never demoted to background `class 0`.
        assert_eq!(classify_request_class(r"D:\game\anim.rpf", 1 << 20, false, 0.0, 5), 1);
        assert_eq!(classify_request_class(r"D:\game\anim.rpf", 1 << 20, false, 25.0, 100), 1);
        // `.ttpf` texture tile reads stay class 1 even when <= 256 KiB and driving fast
        // (prevents flooding urgent class 2 ahead of real collision/bounds/core-world reads).
        assert_eq!(classify_request_class(r"D:\game\ttdb_graphics.ttpf", 128 << 10, false, 20.0, 10), 1);
        assert_eq!(classify_request_class(r"D:\game\ttdb_graphics.ttpf", 128 << 10, true, 20.0, 10), 1);
        assert_eq!(classify_request_class(r"D:\game\ttdb_graphics.ttpf", 2 << 20, false, 20.0, 10), 1);

        // HDD chunk sizing: unchunked when OFF, capped to 512 KiB when ON.
        assert_eq!(hdd_chunk_len(4 << 20, false), 4 << 20);
        assert_eq!(hdd_chunk_len(4 << 20, true), HDD_PREEMPT_CHUNK_BYTES);
        assert_eq!(hdd_chunk_len(128 << 10, true), 128 << 10);

        // Verify per-request prioritization inside a SINGLE priority=2 queue (the RAGE 9 blind spot!):
        let mut l = lanes(64 << 20);
        l.lanes.insert(0, Lane::new(2, 16)); // Stock RAGE 9 queue: lane.class == 2!
        let push_cls = |lanes: &mut Lanes, size: u32, cls: u8| {
            let mut r = request(MEMORY_SOURCE, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
            (r.destination_size, r.source_size) = (size, size);
            lanes.lanes.get_mut(&0).unwrap().unsubmitted.push(Command::Read(Read {
                request: r,
                note: Note::default(),
                effective_class: Some(cls),
                #[cfg(windows)]
                into: None,
            }));
        };
        // Enqueue 2 background audio reads (class 0) BEFORE 1 urgent levels.rpf read (class 2).
        push_cls(&mut l, 5 << 20, 0);
        push_cls(&mut l, 5 << 20, 0);
        push_cls(&mut l, 1 << 20, 2);
        l.submit(0, false);

        let t0 = Instant::now();
        // Urgent class 2 read must preempt both earlier class 0 reads inside the same lane!
        let (j_urg, _) = l.start_for_soft(false, t0, 1, 8 << 20);
        let j_urg = j_urg.expect("urgent class 2 preempts earlier bg reads");
        assert_eq!(j_urg.class, 2);
        assert_eq!(j_urg.request.destination_size, 1 << 20);
        l.finish(&j_urg, Ok(()));

        // First bg read starts and increments `running_bg`, throttling the second bg read even though lane.class == 2!
        let (j_bg1, _) = l.start_for_soft(false, t0, 1, 8 << 20);
        let j_bg1 = j_bg1.expect("first bg read starts");
        assert_eq!(j_bg1.class, 0);
        assert_eq!(l.running_bg, 1);
        let (j_bg_blocked, _) = l.start_for_soft(false, t0, 1, 8 << 20);
        assert!(j_bg_blocked.is_none(), "second bg read must be throttled by running_bg == max_bg_running");
        l.finish(&j_bg1, Ok(()));
        assert_eq!(l.running_bg, 0);
    }

    #[test]
    fn cancelling_a_queue_leaves_an_overlapping_running_read_protected() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 8));
        l.lanes.insert(1, Lane::new(0, 8));
        let mut bytes = [0u8; 96];
        let source = [1u8; 32];
        let at = bytes.as_ptr() as usize;
        let r0 = request(
            MEMORY_SOURCE,
            bytes.as_mut_ptr().cast(),
            32,
            source.as_ptr().cast(),
            0,
            32,
        );
        let r1 = Request {
            destination: bytes[64..].as_mut_ptr().cast(),
            ..r0
        };
        for &(id, req) in &[(0u64, r0), (1u64, r0), (1u64, r1)] {
            l.destinations.add(req.address_destination());
            l.lanes.get_mut(&id).unwrap().unsubmitted.push(Command::Read(Read {
                request: req,
                note: Note::default(),
                effective_class: None,
                #[cfg(windows)]
                into: None,
            }));
        }
        assert!(l.destinations.meets(at + 64, 32));
        l.submit(0, false);
        assert!(l.destinations.meets(at, 32));
        let job = l.start().expect("submitted read on lane 0");
        assert_eq!(job.lane, 0);
        // Simulate closing lane 1: unsubmitted reads on lane 1 are drained and removed.
        {
            let Lanes { lanes: queues, destinations, .. } = &mut l;
            let lane = queues.get_mut(&1).unwrap();
            for cmd in lane.unsubmitted.drain(..) {
                if let Command::Read(r) = cmd {
                    destinations.remove(r.request.address_destination());
                }
            }
        }
        assert!(!l.destinations.meets(at + 64, 32));
        assert!(l.destinations.meets(at + 31, 1));
        l.finish(&job, Err(E_INVALIDARG));
        assert!(!l.destinations.meets(at, 32));
    }

    #[test]
    fn dstorage_preserves_bcpack_cache_and_stream_prefetch_classifier() {
        // Guardrail: S4 destinations port must never replace BcpackCache or VICTORY_STREAM_PREFETCH!
        let _cache = super::super::bcpack_cache::BcpackCache::global();
        assert_eq!(HDD_PREEMPT_CHUNK_BYTES, 512 * 1024);
        assert_eq!(classify_request_class("x64\\levels.rpf", 64 << 10, false, 15.0, 20), 2);
        assert_eq!(classify_request_class("x64\\audio.rpf", 2 << 20, false, 15.0, 20), 0);
    }

    #[test]
    fn coll_prio_promotes_pack_world_collision_roads_and_preserves_audio_demotion() {
        // Env toggle defaults ON unless explicitly 0 / off / false.
        assert!(parse_coll_prio_env(None));
        assert!(parse_coll_prio_env(Some("1")));
        assert!(parse_coll_prio_env(Some("true")));
        assert!(parse_coll_prio_env(Some("on")));
        assert!(!parse_coll_prio_env(Some("0")));
        assert!(!parse_coll_prio_env(Some("off")));
        assert!(!parse_coll_prio_env(Some("false")));
        assert!(!parse_coll_prio_env(Some(" FALSE ")));

        // Broad world/story/BVH4/pack archives stay class 1 even when `coll_prio=true`
        // so urgent class 2 stays <= 20-30% and genuinely preempts on HDD.
        for broad_pack in [
            r"pack\core_restofworld\core_restofworld.rpf",
            r"pack\core_restofworld001\core_restofworld001.rpf",
            r"pack\story000\story000.rpf",
            r"pack\story000_restofworld\story000_restofworld.rpf",
            r"pack\core_bvh4\core_bvh4.rpf",
            r"pack\shared_minigame000\shared_minigame000.rpf",
            r"D:\game\pack\sector01\world.rpf",
            "D:/game/pack/sector01/world.rpf",
            r"D:\game\ui_color.ttpf",
            r"D:\game\asset_collection.rpf",
        ] {
            assert_eq!(
                classify_request_class_with_flags(broad_pack, 2 << 20, false, 20.0, 10, true, false),
                1,
                "broad pack {broad_pack} must stay class 1"
            );
            assert_eq!(
                classify_request_class_with_flags(broad_pack, 128 << 10, true, 20.0, 10, true, false),
                1,
                "small read from broad pack {broad_pack} must stay class 1"
            );
        }

        // Explicit collision/bounds/physics/roads and RAGE 9 collision resource extensions
        // promote to class 2 when `coll_prio=true` and drop back to class 1 when `false`.
        for path in [
            r"D:\game\collision_city.rpf",
            r"D:\game\city_bounds.rpf",
            r"D:\game\vice_roads.rpf",
            r"D:\game\physics.rpf",
            r"D:\game\map_col.rpf",
            r"D:\game\map_col_01.rpf",
            r"D:\game\col_downtown.rpf",
            r"D:\game\bounds\sector01.ybn",
            r"D:\game\collision\static.ybd",
            r"D:\game\roads\highway.ynd",
            r"D:\game\sector01.ynv",
        ] {
            assert_eq!(
                classify_request_class_with(path, 2 << 20, false, 20.0, 10, true),
                2,
                "expected class 2 for {path} with coll_prio=true"
            );
            assert_eq!(
                classify_request_class_with(path, 2 << 20, false, 20.0, 10, false),
                1,
                "expected class 1 for {path} with coll_prio=false"
            );
        }

        // Audio/movies/sfx/speech/radio/cutscene ALWAYS stay class 0 (even at 0 m/s) and
        // NEVER promote to class 2; `anim` is gameplay (`class 1`, not background `class 0`).
        assert_eq!(
            classify_request_class_with_flags(r"pack\core_restofworld\audio_stream.rpf", 2 << 20, false, 20.0, 10, true, true),
            0
        );
        assert_eq!(
            classify_request_class_with_flags(r"pack\core_restofworld\audio_stream.rpf", 2 << 20, false, 0.0, 5, true, true),
            0
        );
        assert_eq!(
            classify_request_class_with_flags(r"G:\anim.rpf", 2 << 20, false, 20.0, 100, true, false),
            1
        );
        for bg_path in [
            r"D:\game\pack\core_restofworld\audio_stream.rpf",
            r"pack\core_restofworld\movies_intro.rpf",
            r"pack\core_restofworld\sfx_cars.rpf",
            r"pack\core_restofworld\speech_npc.rpf",
            r"pack\core_restofworld\radio_vc.rpf",
            r"pack\core_restofworld\cutscene_01.rpf",
            r"D:\game\collision\audio_collision.rpf",
        ] {
            assert_eq!(
                classify_request_class_with_flags(bg_path, 2 << 20, false, 15.0, 10, true, true),
                0,
                "expected class 0 for {bg_path} even with coll_prio=true"
            );
        }
    }

    #[test]
    fn dstorage_workers_are_capped_by_installed_memory() {
        assert_eq!(dstorage_workers_for(Some(15), 16), 4);
        assert_eq!(dstorage_workers_for(Some(16), 16), 4);
        assert_eq!(dstorage_workers_for(Some(17), 16), 6);
        assert_eq!(dstorage_workers_for(Some(23), 16), 6);
        assert_eq!(dstorage_workers_for(Some(24), 16), 6);
        assert_eq!(dstorage_workers_for(Some(25), 16), 12);
        assert_eq!(dstorage_workers_for(Some(31), 24), 12);
        assert_eq!(dstorage_workers_for(Some(32), 16), 12);
        assert_eq!(dstorage_workers_for(Some(33), 32), 16);
        assert_eq!(dstorage_workers_for(Some(63), 32), 16);
        assert_eq!(dstorage_workers_for(Some(64), 32), 16);
        assert_eq!(dstorage_workers_for(Some(65), 32), 24);
        assert_eq!(dstorage_workers_for(Some(128), 32), 24);
        assert_eq!(dstorage_workers_for(None, 12), 8);
        assert_eq!(dstorage_workers_for(Some(32), 4), 4);
        assert_eq!(dstorage_workers_for(Some(16), 0), 1);
    }

    #[test]
    fn start_bypasses_head_of_line_blocking_across_lanes_and_allows_first_large_request() {
        let mut l = lanes(16 << 20);
        l.lanes.insert(1, Lane::new(1, 8));
        l.lanes.insert(2, Lane::new(0, 8));

        let push_zlib = |lanes: &mut Lanes, id: u64, size: u32| {
            read(lanes, id, ZLIB, size);
            lanes.submit(id, false);
        };

        // First large request (> staging) is still allowed when staged == 0,
        // and `release_staging` frees staging before `finish` without double-subtracting.
        push_zlib(&mut l, 1, 20 << 20);
        let mut large = l.start().expect("first large request allowed");
        assert_eq!(large.lane, 1);
        assert_eq!(l.staged, 20 << 20);
        l.release_staging(&mut large);
        assert_eq!(l.staged, 0);
        assert_eq!(large.staging, 0);
        l.finish(&large, Ok(()));
        assert_eq!(l.staged, 0);

        // Hold 10 MiB in flight; high-priority lane 1 wants 12 MiB (doesn't fit),
        // normal-priority lane 2 wants 4 MiB (fits) -> lane 2 starts instead of HoL blocking.
        push_zlib(&mut l, 2, 10 << 20);
        let hold = l.start().expect("10 MiB request fits");
        assert_eq!(l.staged, 10 << 20);

        push_zlib(&mut l, 1, 12 << 20);
        push_zlib(&mut l, 2, 4 << 20);

        let small = l.start().expect("smaller lane 2 request bypasses HoL");
        assert_eq!(small.lane, 2);
        assert_eq!(l.staged, 14 << 20);
        assert!(!l.starved);

        // Only lane 1's 12 MiB remains and doesn't fit -> starved.
        assert!(l.start().is_none());
        assert!(l.starved);

        l.finish(&hold, Ok(()));
        l.finish(&small, Ok(()));
        assert_eq!(l.staged, 0);
        let now_fits = l.start().expect("lane 1 fits once staging freed");
        assert_eq!(now_fits.lane, 1);
        l.finish(&now_fits, Ok(()));
    }

    #[test]
    fn start_prevents_hol_starvation_under_sustained_small_requests() {
        let push_zlib = |lanes: &mut Lanes, id: u64, size: u32| {
            read(lanes, id, ZLIB, size);
            lanes.submit(id, false);
        };

        // 1. Sustained stream of small requests while a holding job keeps staging > 0.
        let mut l = lanes(16 << 20);
        l.lanes.insert(1, Lane::new(1, 32));
        l.lanes.insert(2, Lane::new(0, 64));

        push_zlib(&mut l, 2, 10 << 20);
        let hold = l.start().expect("10 MiB hold starts");
        assert_eq!(l.staged, 10 << 20);

        push_zlib(&mut l, 1, 12 << 20);
        for _ in 0..8 {
            push_zlib(&mut l, 2, 2 << 20);
        }

        let mut bypasses = 0usize;
        for _ in 0..(MAX_HOL_BYPASS + 4) {
            if let Some(job) = l.start() {
                assert_eq!(job.lane, 2, "only small fitting requests may bypass hold");
                bypasses += 1;
                l.finish(&job, Ok(()));
                push_zlib(&mut l, 2, 2 << 20);
            } else {
                assert!(l.starved);
                break;
            }
        }
        assert_eq!(bypasses, MAX_HOL_BYPASS);

        l.finish(&hold, Ok(()));
        assert_eq!(l.staged, 0);
        let large = l
            .start()
            .expect("blocked large winner starts immediately after drain");
        assert_eq!(large.lane, 1);
        assert_eq!(large.staging, 12 << 20);
        l.finish(&large, Ok(()));

        // 2. Partial drain where hold finishes while a 6 MiB bypass stays in flight.
        let mut l = lanes(16 << 20);
        l.lanes.insert(1, Lane::new(1, 32));
        l.lanes.insert(2, Lane::new(0, 64));

        push_zlib(&mut l, 2, 8 << 20);
        let hold = l.start().expect("8 MiB hold starts");
        push_zlib(&mut l, 1, 12 << 20);
        push_zlib(&mut l, 2, 6 << 20);
        push_zlib(&mut l, 2, 6 << 20);

        let mut in_flight = l.start().expect("first 6 MiB bypasses hold");
        assert_eq!(in_flight.lane, 2);
        l.finish(&hold, Ok(()));
        assert_eq!(l.staged, 6 << 20);

        let mut total_bypasses = 1usize;
        for _ in 0..MAX_HOL_BYPASS {
            push_zlib(&mut l, 2, 6 << 20);
            if let Some(next) = l.start() {
                assert_eq!(next.lane, 2);
                total_bypasses += 1;
                l.finish(&in_flight, Ok(()));
                in_flight = next;
            } else {
                assert!(l.starved);
                break;
            }
        }
        assert_eq!(total_bypasses, MAX_HOL_BYPASS);
        assert!(l.start().is_none());
        assert!(l.starved);

        l.finish(&in_flight, Ok(()));
        assert_eq!(l.staged, 0);
        let large = l
            .start()
            .expect("12 MiB winner starts once remaining bypass drains");
        assert_eq!(large.lane, 1);
        l.finish(&large, Ok(()));

        // 3. Oversized winner (> staging) still starts at staged == 0 even with small stream.
        let mut l = lanes(16 << 20);
        l.lanes.insert(1, Lane::new(1, 32));
        l.lanes.insert(2, Lane::new(0, 64));

        push_zlib(&mut l, 2, 10 << 20);
        let hold = l.start().expect("10 MiB hold starts");
        push_zlib(&mut l, 1, 20 << 20);
        for _ in 0..8 {
            push_zlib(&mut l, 2, 2 << 20);
        }

        for _ in 0..MAX_HOL_BYPASS {
            let job = l.start().expect("bypass within budget");
            assert_eq!(job.lane, 2);
            l.finish(&job, Ok(()));
            push_zlib(&mut l, 2, 2 << 20);
        }
        assert!(l.start().is_none());
        assert!(l.starved);

        l.finish(&hold, Ok(()));
        assert_eq!(l.staged, 0);
        let oversized = l
            .start()
            .expect("oversized request starts when staged == 0");
        assert_eq!(oversized.lane, 1);
        assert_eq!(l.staged, 20 << 20);
        l.finish(&oversized, Ok(()));

        let resumed = l
            .start()
            .expect("small stream resumes once oversized finishes");
        assert_eq!(resumed.lane, 2);
        l.finish(&resumed, Ok(()));
    }

    #[test]
    fn soft_mode_scans_past_fast_window_and_enables_urgent_only_hdd_preemption() {
        let t0 = Instant::now();

        // 1. An urgent class=2 read placed past `FAST_SCAN_WINDOW` (index 100) in a single
        //    priority=2 queue MUST preempt all earlier class=0 reads without HoL trapping.
        let mut l = lanes(64 << 20);
        l.lanes.insert(0, Lane::new(2, 256));
        let push_cls = |lanes: &mut Lanes, req: Request, cls: u8| {
            lanes.lanes.get_mut(&0).unwrap().unsubmitted.push(Command::Read(Read {
                request: req,
                note: Note::default(),
                effective_class: Some(cls),
                #[cfg(windows)]
                into: None,
            }));
        };
        for _ in 0..(FAST_SCAN_WINDOW + 36) {
            let mut r = request(MEMORY_SOURCE, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
            (r.destination_size, r.source_size) = (2 << 20, 2 << 20);
            push_cls(&mut l, r, 0);
        }
        let mut urgent = request(MEMORY_SOURCE, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
        (urgent.destination_size, urgent.source_size) = (512 << 10, 512 << 10);
        push_cls(&mut l, urgent, 2);
        l.submit(0, false);

        assert_eq!(l.lanes[&0].class_counts, [FAST_SCAN_WINDOW + 36, 0, 1]);
        let (j_urg, _) = l.start_for_soft_with_policy(HddMissPolicy::None, t0, 1, 8 << 20);
        let j_urg = j_urg.expect("urgent class=2 past FAST_SCAN_WINDOW must preempt class=0");
        assert_eq!(j_urg.class, 2);
        assert_eq!(j_urg.request.destination_size, 512 << 10);
        assert_eq!(l.lanes[&0].class_counts[2], 0);
        l.finish(&j_urg, Ok(()));

        // 2. `HddMissPolicy::UrgentOnly` skips class 0/1 HDD misses, picks class 2 HDD misses
        //    (enabling `HDD_ARBITER` 512 KiB preemption in Soft mode), and still drains fast jobs.
        let plain = pattern(16_384);
        let (_hdd_dir, hdd_file) = file_with(&plain);
        let (_ssd_dir, ssd_file) = file_with(&plain);
        // SAFETY: test-owned `Instance<File>` objects mutated before queueing work.
        unsafe {
            (*hdd_file.cast::<Instance<File>>()).state.files.is_hdd = true;
            (*ssd_file.cast::<Instance<File>>()).state.files.is_hdd = false;
        }
        let mut out = [0u8; 4096];
        let mut l = lanes(64 << 20);
        l.lanes.insert(0, Lane::new(2, 64));
        push_cls(
            &mut l,
            request(0, out.as_mut_ptr().cast(), 4096, hdd_file, 0, 4096),
            0,
        );
        push_cls(
            &mut l,
            request(0, out.as_mut_ptr().cast(), 4096, hdd_file, 4096, 4096),
            1,
        );
        l.submit(0, false);

        assert!(
            l.start_for_soft_with_policy(HddMissPolicy::UrgentOnly, t0, 2, 8 << 20)
                .0
                .is_none(),
            "UrgentOnly worker must never block on class 0/1 HDD misses"
        );

        push_cls(
            &mut l,
            request(0, out.as_mut_ptr().cast(), 4096, hdd_file, 8192, 4096),
            2,
        );
        l.submit(0, false);
        assert!(
            l.start_for_soft_with_policy(HddMissPolicy::None, t0, 2, 8 << 20)
                .0
                .is_none(),
            "pure fast worker must still skip HDD misses"
        );
        let (j_c2_hdd, _) = l.start_for_soft_with_policy(HddMissPolicy::UrgentOnly, t0, 2, 8 << 20);
        let j_c2_hdd = j_c2_hdd.expect("UrgentOnly worker must pick urgent class=2 HDD miss");
        assert_eq!(j_c2_hdd.class, 2);
        assert_eq!(j_c2_hdd.request.offset, 8192);
        l.finish(&j_c2_hdd, Ok(()));

        push_cls(
            &mut l,
            request(0, out.as_mut_ptr().cast(), 4096, ssd_file, 0, 4096),
            1,
        );
        l.submit(0, false);
        let (j_c1_ssd, _) = l.start_for_soft_with_policy(HddMissPolicy::UrgentOnly, t0, 2, 8 << 20);
        let j_c1_ssd = j_c1_ssd.expect("UrgentOnly worker helps drain fast class=1 SSD jobs");
        assert_eq!(j_c1_ssd.class, 1);
        l.finish(&j_c1_ssd, Ok(()));

        void(hdd_file, 0x10);
        void(ssd_file, 0x10);

        // 3. Soft-mode `MAX_HOL_BYPASS` prevents starving a large class=2 request under small ones.
        let mut l = lanes(16 << 20);
        l.lanes.insert(0, Lane::new(2, 64));
        read(&mut l, 0, ZLIB, 10 << 20);
        l.submit(0, false);
        let (hold, _) = l.start_for_soft_with_policy(HddMissPolicy::Any, t0, 2, 8 << 20);
        let hold = hold.expect("10 MiB hold starts");
        assert_eq!(l.staged, 10 << 20);

        read(&mut l, 0, ZLIB, 12 << 20);
        for _ in 0..8 {
            read(&mut l, 0, ZLIB, 2 << 20);
        }
        l.submit(0, false);

        let mut bypasses = 0usize;
        for _ in 0..(MAX_HOL_BYPASS + 4) {
            if let Some(j) = l
                .start_for_soft_with_policy(HddMissPolicy::Any, t0, 2, 8 << 20)
                .0
            {
                assert_eq!(j.staging, 2 << 20);
                bypasses += 1;
                l.finish(&j, Ok(()));
            } else {
                assert!(l.starved);
                break;
            }
        }
        assert_eq!(bypasses, MAX_HOL_BYPASS);
        l.finish(&hold, Ok(()));
        assert_eq!(l.staged, 0);
        let (big, _) = l.start_for_soft_with_policy(HddMissPolicy::Any, t0, 2, 8 << 20);
        let big = big.expect("blocked 12 MiB class=2 request starts immediately after drain");
        assert_eq!(big.staging, 12 << 20);
        l.finish(&big, Ok(()));
    }

    #[test]
    fn coll_prio_covers_real_wave2_world_prop_map_terrain_bvh4_archives() {
        // All 79 real GTA VI archive paths observed in Wave 2 / Wave 4 logs.
        const REAL_C0: &[&str] = &[
            r"G:\audio.rpf",
            r"G:\movies.rpf",
        ];
        const REAL_C2_CORE: &[&str] = &[
            r"G:\common.rpf",
            r"G:\data.rpf",
            r"G:\levels.rpf",
            r"G:\navmeshes.rpf",
            r"G:\pack\story000\story000_script.rpf",
            r"G:\packs.rpf",
            r"G:\script.rpf",
        ];
        const REAL_C1: &[&str] = &[
            r"G:\anim.rpf",
            r"G:\.\data\ttdb\graphics\ttdb_graphics.ttpf",
            r"G:\.\data\ttdb\interiors\ttdb_interiors_0_3.ttpf",
            r"G:\.\data\ttdb\interiors\ttdb_interiors_1_3.ttpf",
            r"G:\.\data\ttdb\interiors\ttdb_interiors_2_3.ttpf",
            r"G:\.\data\ttdb\interiors\ttdb_interiors_3_3.ttpf",
            r"G:\.\data\ttdb\lighting\lighting.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_0_7.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_1_7.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_2_7.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_3_7.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_4_7.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_5_7.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_6_7.ttpf",
            r"G:\.\data\ttdb\maps\ttdb_maps_7_7.ttpf",
            r"G:\.\data\ttdb\peds\decorations_0_3.ttpf",
            r"G:\.\data\ttdb\peds\decorations_1_3.ttpf",
            r"G:\.\data\ttdb\peds\decorations_2_3.ttpf",
            r"G:\.\data\ttdb\peds\decorations_3_3.ttpf",
            r"G:\.\data\ttdb\peds\peds_loose.ttpf",
            r"G:\.\data\ttdb\peds\ttdb_peds_0_3.ttpf",
            r"G:\.\data\ttdb\peds\ttdb_peds_1_3.ttpf",
            r"G:\.\data\ttdb\peds\ttdb_peds_2_3.ttpf",
            r"G:\.\data\ttdb\peds\ttdb_peds_3_3.ttpf",
            r"G:\.\data\ttdb\props\octa_imposters.ttpf",
            r"G:\.\data\ttdb\props\ttdb_props_0_3.ttpf",
            r"G:\.\data\ttdb\props\ttdb_props_1_3.ttpf",
            r"G:\.\data\ttdb\props\ttdb_props_2_3.ttpf",
            r"G:\.\data\ttdb\props\ttdb_props_3_3.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_0_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_1_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_2_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_3_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_4_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_5_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_6_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_7_7.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_image_based_0_1.ttpf",
            r"G:\.\data\ttdb\terrain\ttdb_terrain_image_based_1_1.ttpf",
            r"G:\.\data\ttdb\ui\platform.ttpf",
            r"G:\.\data\ttdb\ui\ttdb_ui.ttpf",
            r"G:\.\data\ttdb\vehicles\ttdb_vehicles.ttpf",
            r"G:\.\data\ttdb\vehicles\ttdb_vehicles_loose_0_1.ttpf",
            r"G:\.\data\ttdb\vehicles\ttdb_vehicles_loose_1_1.ttpf",
            r"G:\.\data\ttdb\vfx\ttdb_vfx.ttpf",
            r"G:\.\data\ttdb\weapons\ttdb_weapons.ttpf",
            r"G:\.\data\ttdb\weapons\weapon_liveries.ttpf",
            r"G:\appdata0.rpf",
            r"G:\pack\core_bvh4\core_bvh4.rpf",
            r"G:\pack\core_licenses\core_licenses_data.rpf",
            r"G:\pack\core_restofworld\core_restofworld.rpf",
            r"G:\pack\core_restofworld\data\ttdb\peds\ttdb_peds.ttpf",
            r"G:\pack\core_restofworld\data\ttdb\props\ttdb_props.ttpf",
            r"G:\pack\core_restofworld\data\ttdb\textures_loose.ttpf",
            r"G:\pack\core_restofworld\data\ttdb\ui\ttdb_ui.ttpf",
            r"G:\pack\core_restofworld\data\ttdb\vfx\ttdb_vfx.ttpf",
            r"G:\pack\core_restofworld001\core_restofworld001.rpf",
            r"G:\pack\core_restofworld001\data\ttdb\ui\ttdb_ui.ttpf",
            r"G:\pack\shared_minigame000\data\ttdb\maps\ttdb_maps.ttpf",
            r"G:\pack\shared_minigame000\data\ttdb\terrain\ttdb_terrain_image_based.ttpf",
            r"G:\pack\shared_minigame000\shared_minigame000.rpf",
            r"G:\pack\shared_minigame000_bvh4\shared_minigame000_bvh4.rpf",
            r"G:\pack\story000\data\ttdb\maps\ttdb_maps.ttpf",
            r"G:\pack\story000\data\ttdb\terrain\ttdb_terrain_image_based.ttpf",
            r"G:\pack\story000\data\ttdb\vfx\ttdb_vfx.ttpf",
            r"G:\pack\story000\story000.rpf",
            r"G:\pack\story000_bvh4\story000_bvh4.rpf",
            r"G:\pack\story000_restofworld\story000_restofworld.rpf",
            r"G:\shaders.rpf",
            r"G:\textures.rpf",
        ];
        assert_eq!(REAL_C0.len() + REAL_C1.len() + REAL_C2_CORE.len(), 79);
        assert!(REAL_C2_CORE.len() * 100 / 79 <= 20);

        for &path in REAL_C0 {
            let d = classify_request_decision(path, 2 << 20, false, 20.0, 10, true, false);
            assert_eq!((d.class, d.origin), (0, RequestPrioOrigin::Default), "{path}");
        }
        for &core_path in REAL_C2_CORE {
            let d = classify_request_decision(core_path, 2 << 20, false, 20.0, 10, false, false);
            assert_eq!(
                (d.class, d.origin),
                (2, RequestPrioOrigin::CoreWorld),
                "core world RPF {core_path} must always be class 2 CoreWorld"
            );
        }
        // All 69 non-core texture/pack/BVH4/vehicle/ped archives stay class 1 under default flags
        // (`coll_prio=true, veh_ped_prio=false`) for BOTH large HDD misses and small <=256 KiB reads.
        for &path in REAL_C1 {
            for &(size, fast) in &[(2 << 20, false), (128 << 10, false), (128 << 10, true)] {
                let d = classify_request_decision(path, size, fast, 20.0, 10, true, false);
                assert_eq!(
                    (d.class, d.origin),
                    (1, RequestPrioOrigin::Default),
                    "expected class 1 Default for {path} (size={size}, fast={fast})"
                );
            }
        }
        // Explicit collision/bounds/physics/roads paths promote under `coll_prio=true`.
        for path in [
            r"G:\physics.rpf",
            r"G:\collision_world.rpf",
            r"G:\city_bounds.rpf",
            r"G:\vice_roads.rpf",
            r"G:\bounds\sector_01.ybn",
        ] {
            let on = classify_request_decision(path, 2 << 20, false, 20.0, 10, true, false);
            assert_eq!((on.class, on.origin), (2, RequestPrioOrigin::CollPromoted), "{path}");
            let off = classify_request_decision(path, 2 << 20, false, 20.0, 10, false, false);
            assert_eq!((off.class, off.origin), (1, RequestPrioOrigin::Default), "{path}");
        }
    }

    #[test]
    fn veh_ped_prio_promotes_real_wave2_archives_preserves_audio_and_tracks_counters() {
        // Env toggle defaults OFF (opt-in via 1 / true / on only) so vehicles/peds stay class 1.
        assert!(!parse_veh_ped_prio_env(None));
        assert!(!parse_veh_ped_prio_env(Some("0")));
        assert!(!parse_veh_ped_prio_env(Some("off")));
        assert!(!parse_veh_ped_prio_env(Some("false")));
        assert!(!parse_veh_ped_prio_env(Some(" OFF ")));
        assert!(parse_veh_ped_prio_env(Some("1")));
        assert!(parse_veh_ped_prio_env(Some("true")));
        assert!(parse_veh_ped_prio_env(Some("on")));
        assert!(parse_veh_ped_prio_env(Some(" TRUE ")));

        // Real Wave 2 vehicle & pedestrian archives stay class 1 by default (`veh_ped_prio=false`),
        // even for <=256 KiB fast/driving reads, and promote only when explicitly opted in.
        for path in [
            r"G:\.\data\ttdb\vehicles\ttdb_vehicles.ttpf",
            r"G:\.\data\ttdb\vehicles\ttdb_vehicles_loose_0_1.ttpf",
            r"G:\.\data\ttdb\vehicles\ttdb_vehicles_loose_1_1.ttpf",
            r"G:\.\data\ttdb\peds\ttdb_peds_0_3.ttpf",
            r"G:\.\data\ttdb\peds\peds_loose.ttpf",
            r"G:\.\data\ttdb\peds\decorations_0_3.ttpf",
            r"G:\pack\core_restofworld\data\ttdb\peds\ttdb_peds.ttpf",
            r"G:\vehicles.rpf",
            r"G:\peds.rpf",
        ] {
            assert_eq!(
                classify_request_class_with_flags(path, 2 << 20, true, 15.0, 10, true, false),
                1,
                "expected class 1 by default (veh_ped_prio=false) for {path}"
            );
            assert_eq!(
                classify_request_class_with_flags(path, 128 << 10, false, 20.0, 10, true, false),
                1,
                "expected class 1 for small read (veh_ped_prio=false) for {path}"
            );
            let on = classify_request_decision(path, 2 << 20, true, 15.0, 10, true, true);
            assert_eq!(
                (on.class, on.origin),
                (2, RequestPrioOrigin::VehPedPromoted),
                "expected VehPedPromoted class 2 when opted in for {path}"
            );
        }

        // Audio / movies / sfx ALWAYS stay class 0 (even at 0 m/s and with both prio flags ON);
        // `anim.rpf` is gameplay (`class 1`).
        for bg_path in [
            r"G:\audio.rpf",
            r"G:\movies.rpf",
            r"G:\.\data\ttdb\peds\audio_peds.ttpf",
            r"G:\.\data\ttdb\vehicles\sfx_vehicles.ttpf",
        ] {
            for &(speed, pending) in &[(0.0f32, 0u64), (20.0, 10)] {
                let d = classify_request_decision(bg_path, 2 << 20, false, speed, pending, true, true);
                assert_eq!(
                    (d.class, d.origin),
                    (0, RequestPrioOrigin::Default),
                    "expected class 0 Default for {bg_path} (speed={speed}, pending={pending})"
                );
            }
        }
        assert_eq!(
            classify_request_decision(r"G:\anim.rpf", 2 << 20, false, 20.0, 100, true, false).class,
            1
        );

        // Verify lock-free atomic counters increment cleanly for all 6 metrics.
        let b_c0 = PRIO_CLASS_C0.load(Ordering::Relaxed);
        let b_c1 = PRIO_CLASS_C1.load(Ordering::Relaxed);
        let b_c2 = PRIO_CLASS_C2.load(Ordering::Relaxed);
        let b_core = PRIO_CORE_WORLD.load(Ordering::Relaxed);
        let b_coll = PRIO_COLL_PROMOTED.load(Ordering::Relaxed);
        let b_vp = PRIO_VEH_PED_PROMOTED.load(Ordering::Relaxed);

        record_prio_class_decision(classify_request_decision(
            r"G:\audio.rpf",
            2 << 20,
            false,
            20.0,
            10,
            true,
            true,
        ));
        record_prio_class_decision(classify_request_decision(
            r"G:\.\data\ttdb\graphics\ttdb_graphics.ttpf",
            128 << 10,
            false,
            20.0,
            10,
            true,
            false,
        ));
        record_prio_class_decision(classify_request_decision(
            r"G:\levels.rpf",
            2 << 20,
            false,
            20.0,
            10,
            true,
            false,
        ));
        record_prio_class_decision(classify_request_decision(
            r"G:\physics.rpf",
            2 << 20,
            false,
            20.0,
            10,
            true,
            false,
        ));
        record_prio_class_decision(classify_request_decision(
            r"G:\.\data\ttdb\vehicles\ttdb_vehicles.ttpf",
            2 << 20,
            true,
            20.0,
            10,
            true,
            true,
        ));

        assert!(PRIO_CLASS_C0.load(Ordering::Relaxed) >= b_c0 + 1);
        assert!(PRIO_CLASS_C1.load(Ordering::Relaxed) >= b_c1 + 1);
        assert!(PRIO_CLASS_C2.load(Ordering::Relaxed) >= b_c2 + 3);
        assert!(PRIO_CORE_WORLD.load(Ordering::Relaxed) >= b_core + 1);
        assert!(PRIO_COLL_PROMOTED.load(Ordering::Relaxed) >= b_coll + 1);
        assert!(PRIO_VEH_PED_PROMOTED.load(Ordering::Relaxed) >= b_vp + 1);
    }

    #[test]
    fn hdd_soft_chunk_preemption_and_readahead_for_ttpf_and_levels() {
        // 1. Soft mode enables 256 KiB read-ahead ONLY for `.ttpf` archives & `levels.rpf`.
        assert!(is_soft_readahead_path(r"G:\.\data\ttdb\props\ttdb_props_0_3.ttpf"));
        assert!(is_soft_readahead_path(r"G:\levels.rpf"));
        assert!(is_soft_readahead_path(r"G:\LEVELS.RPF"));
        assert!(!is_soft_readahead_path(r"G:\audio.rpf"));
        assert!(!is_soft_readahead_path(r"G:\anim.rpf"));
        assert!(!is_soft_readahead_path(r"G:\pack\story000\story000.rpf"));

        assert!(PrioHddMode::Soft.readahead_for(is_soft_readahead_path(r"G:\levels.rpf")));
        assert!(PrioHddMode::Soft.readahead_for(is_soft_readahead_path(r"G:\ttdb_maps_0_7.ttpf")));
        assert!(!PrioHddMode::Soft.readahead_for(is_soft_readahead_path(r"G:\audio.rpf")));
        assert!(PrioHddMode::Full.readahead_for(false));
        assert!(!PrioHddMode::Off.readahead_for(true));

        // 2. 16-slot × 256 KiB read-ahead serves adjacent small reads directly from RAM (`try_read_cached`)
        //    with zero additional raw disk reads.
        assert_eq!(HDD_READAHEAD_SLOTS, 16);
        assert_eq!(HDD_READAHEAD_BLOCK, 256 * 1024);
        let data: Vec<u8> = (0usize..(512 * 1024))
            .map(|i| (i.wrapping_mul(31) & 0xff) as u8)
            .collect();
        let mut ra = HddReadAhead::new();
        let mut raw_calls = 0usize;
        let mut out1 = vec![0u8; 16 * 1024];
        let n1 = ra
            .read_through(0x1234, 4096, &mut out1, |buf, at| {
                raw_calls += 1;
                let off = at as usize;
                let n = buf.len().min(data.len().saturating_sub(off));
                buf[..n].copy_from_slice(&data[off..off + n]);
                Ok(n)
            })
            .unwrap();
        assert_eq!(n1, out1.len());
        assert_eq!(raw_calls, 1);
        assert_eq!(&out1[..], &data[4096..4096 + out1.len()]);

        // Adjacent small read within the 256 KiB block hits `try_read_cached` directly (no HDD arbiter/seek!).
        let mut out2 = vec![0u8; 32 * 1024];
        let hit = ra.try_read_cached(0x1234, 4096 + 64 * 1024, &mut out2);
        assert_eq!(hit, Some(out2.len()));
        assert_eq!(&out2[..], &data[4096 + 64 * 1024..4096 + 96 * 1024]);
        assert_eq!(raw_calls, 1);

        // 3. A large running `class = 0` (`audio.rpf`, 11 MiB) MUST NOT starve `class = 1` gameplay
        //    (`ttdb`, `anim`) out of Soft mode's worker slots or 8 MiB/50 ms window, so gameplay
        //    starts immediately on another worker and preempts `audio.rpf` at the next <=512 KiB chunk.
        let mut l = lanes(64 << 20);
        l.lanes.insert(0, Lane::new(2, 16));
        let push_cls = |lanes: &mut Lanes, size: u32, cls: u8| {
            let mut r = request(MEMORY_SOURCE, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
            (r.destination_size, r.source_size) = (size, size);
            lanes.lanes.get_mut(&0).unwrap().unsubmitted.push(Command::Read(Read {
                request: r,
                note: Note::default(),
                effective_class: Some(cls),
                #[cfg(windows)]
                into: None,
            }));
        };
        let t0 = Instant::now();
        push_cls(&mut l, 11 << 20, 0); // audio.rpf 11 MiB (exceeds 8 MiB window!)
        l.submit(0, false);
        let (j_audio, _) = l.start_for_soft(false, t0, 2, 8 << 20);
        let j_audio = j_audio.expect("idle audio.rpf starts when no gameplay pending");
        assert_eq!(j_audio.class, 0);
        assert_eq!(l.running_bg, 1);
        assert_eq!(l.running_c0, 1);

        // Second `audio.rpf` (`class = 0`) is capped (`running_c0 >= 1`), but `ttdb` / `anim` (`class = 1`)
        // starts IMMEDIATELY despite `audio.rpf` having consumed 11 MiB > 8 MiB!
        push_cls(&mut l, 2 << 20, 0);
        push_cls(&mut l, 32 << 10, 1); // ttdb_props / anim.rpf gameplay read
        l.submit(0, false);
        let (j_game, w_game) = l.start_for_soft(false, t0 + Duration::from_millis(1), 2, 8 << 20);
        let j_game = j_game.expect("gameplay class 1 must not be blocked by audio.rpf class 0 window");
        assert!(w_game.is_none());
        assert_eq!(j_game.class, 1);
        assert_eq!(j_game.request.destination_size, 32 << 10);
        l.finish(&j_game, Ok(()));

        // While first `audio.rpf` is still active, a second `audio.rpf` waits.
        let (j_audio2_blocked, _) = l.start_for_soft(false, t0 + Duration::from_millis(2), 2, 8 << 20);
        assert!(j_audio2_blocked.is_none());
        l.finish(&j_audio, Ok(()));
        assert_eq!(l.running_bg, 0);
        assert_eq!(l.running_c0, 0);

        // 4. `HddArbiter` wakes `class = 1` gameplay (`ttdb`/`anim`) strictly ahead of `class = 0` (`audio.rpf`)
        //    even when `audio.rpf` requests the exact next sequential offset on the same file!
        let mut st = HddArbiterState::new();
        st.last_file_id = 0xAA;
        st.last_offset = 512 * 1024;
        let w_audio_next_chunk = HddWaiter {
            class: 0,
            file_id: 0xAA,
            offset: 512 * 1024,
            waiter_id: 1,
        };
        let w_gameplay_ttdb = HddWaiter {
            class: 1,
            file_id: 0xBB,
            offset: 8192,
            waiter_id: 2,
        };
        let w_urgent_levels = HddWaiter {
            class: 2,
            file_id: 0xCC,
            offset: 4096,
            waiter_id: 3,
        };
        assert!(st.waiter_sort_key(&w_urgent_levels) < st.waiter_sort_key(&w_gameplay_ttdb));
        assert!(st.waiter_sort_key(&w_gameplay_ttdb) < st.waiter_sort_key(&w_audio_next_chunk));
    }

    #[test]
    fn marks_never_block_on_full_queue_and_fire_strictly_after_prior_reads() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4, // 3 usable read slots (1 kept free)
            priority: 1,
            name: c"overflow_tail".as_ptr(),
            options: AUTO_SUBMIT_DISABLED,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        // SAFETY: queue we just created via `CreateQueue1`.
        let lane_id = unsafe { &*queue.cast::<Instance<Queue>>() }.state.id;
        let sched = scheduler().expect("scheduler initialized");

        // Hold all 3 read slots (`capacity - 1 == 3`) as running in-flight reads so the
        // queue is deterministically at 100% read capacity (simulating stalled HDD reads).
        let (s0, s1, s2) = {
            let mut lanes = sched.lock();
            let base = lanes.next_seq;
            lanes.next_seq += 3;
            let lane = lanes.lanes.get_mut(&lane_id).unwrap();
            lane.running.insert(base, None);
            lane.running.insert(base + 1, None);
            lane.running.insert(base + 2, None);
            (base, base + 1, base + 2)
        };

        let fence = TestFence {
            vtable: &TEST_FENCE_TABLE,
            refs: AtomicU32::new(1),
            value: AtomicU64::new(0),
        };
        let fence_ptr = (&raw const fence).cast_mut().cast::<c_void>();
        // SAFETY: unnamed manual-reset Win32 event owned by this test.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        assert!(!event.is_null());
        let array = status_array(1);
        let signal_fn: extern "system" fn(*mut c_void, *mut c_void, u64) = call(queue, 0x28);
        let set_event_fn: extern "system" fn(*mut c_void, HANDLE) = call(queue, 0x60);
        let query1_fn: extern "system" fn(*mut c_void, *mut u8) = call(queue, 0x68);

        let ov_before = DSQ_MARK_OVERFLOWS.load(Ordering::Relaxed);
        // Enqueue Signal, Event, Status while queue is 100% full of running reads -> MUST NOT block!
        signal_fn(queue, fence_ptr, 42);
        set_event_fn(queue, event);
        enqueue_status(queue, array, 0);
        void(queue, 0x30); // Submit

        assert!(
            DSQ_MARK_OVERFLOWS.load(Ordering::Relaxed) >= ov_before + 3,
            "all three marks entered via non-blocking overflow tail above capacity"
        );

        // `Query1().EmptySlots` must cleanly saturate to 0 (never underflow with overflow marks).
        let mut info1 = [0u8; 0x28];
        query1_fn(queue, info1.as_mut_ptr());
        let empty_slots = u16::from_le_bytes([info1[0x20], info1[0x21]]);
        assert_eq!(empty_slots, 0, "EmptySlots must be 0 when read slots are full");

        // None of the marks may fire while any earlier read (`s0`, `s1`, `s2`) is still running.
        assert_eq!(fence.value.load(Ordering::Acquire), 0);
        assert!(!signaled(event));
        assert_eq!(result(array, 0), E_PENDING);

        // An actual `Command::Read` past `capacity` MUST block until a read slot frees and
        // record always-on `DSQ_FULL_WAITS` / `DSQ_FULL_WAIT_US` (+ `spike_attr::add_dsq_wait_us`).
        let waits_before = DSQ_FULL_WAITS.load(Ordering::Relaxed);
        let wait_us_before = DSQ_FULL_WAIT_US.load(Ordering::Relaxed);
        let ready = std::sync::Arc::new(std::sync::Barrier::new(2));
        let ready_worker = std::sync::Arc::clone(&ready);
        let releaser = std::thread::spawn(move || {
            ready_worker.wait();
            std::thread::sleep(Duration::from_millis(25));
            let mut lanes = sched.lock();
            if let Some(lane) = lanes.lanes.get_mut(&lane_id) {
                lane.running.remove(&s0);
                lane.flush();
            }
            sched.finished.notify_all();
        });
        let mut extra_buf = [0u8; 16];
        ready.wait();
        enqueue(queue, &request(0, extra_buf.as_mut_ptr().cast(), 16, file, 0, 16));
        releaser.join().unwrap();

        assert!(
            DSQ_FULL_WAITS.load(Ordering::Relaxed) >= waits_before + 1,
            "full-queue Read wait must increment always-on DSQ_FULL_WAITS"
        );
        assert!(
            DSQ_FULL_WAIT_US.load(Ordering::Relaxed) > wait_us_before,
            "full-queue Read wait must accumulate always-on DSQ_FULL_WAIT_US"
        );
        // Marks MUST still wait while `s1` and `s2` are running!
        assert_eq!(fence.value.load(Ordering::Acquire), 0);
        assert!(!signaled(event));
        assert_eq!(result(array, 0), E_PENDING);

        // Complete the remaining earlier reads (`s1`, `s2`): all 3 overflow marks now fire in order!
        {
            let mut lanes = sched.lock();
            let lane = lanes.lanes.get_mut(&lane_id).unwrap();
            lane.running.remove(&s1);
            lane.running.remove(&s2);
            lane.flush();
            sched.finished.notify_all();
        }
        // SAFETY: test-owned event handle.
        assert_eq!(unsafe { WaitForSingleObject(event, 10_000) }, WAIT_OBJECT_0);
        assert_eq!(wait(array, 0), S_OK);
        let start = Instant::now();
        while fence.refs.load(Ordering::Acquire) != 1 {
            assert!(start.elapsed() < Duration::from_secs(10), "overflow fence never signalled");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(fence.value.load(Ordering::Acquire), 42);

        void(queue, 0x40); // Close (drops unsubmitted extra read cleanly)
        // SAFETY: test-owned event handle.
        unsafe { CloseHandle(event) };
    }
}

/// Sizes and offsets as the console lays them out.
#[cfg(test)]
mod abi {
    use super::*;

    #[test]
    fn layouts_match_the_console() {
        assert_layout!(QueueDesc, 32, {
            source_type: 0, capacity: 8, priority: 10, name: 16, options: 24,
        });
        assert_layout!(Request, 72, {
            options: 0, destination: 8, page_offset: 16, destination_size: 24, source: 32,
            offset: 40, source_size: 48, intermediate_size: 52, tag: 56, name: 64,
        });
        // DSTORAGE_ERROR_RECORD: FirstFailure at 8, its request arm at 16.
        assert_layout!(ErrorRecord, 656, {
            failure_count: 0, hresult: 8, command_type: 12, options: 16, destination: 24,
            destination_size: 32, filename: 36, file_offset: 560, source: 568,
            source_size: 576, tag: 584, name: 592,
        });
    }
}
