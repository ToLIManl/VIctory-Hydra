//! Overrides of shared Windows APIs whose console meaning differs.
//!
//! Only the differences live here; everything else passes through to the
//! host (see `HostPolicy`).
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_char, c_void};

use crate::{HleModule, HostPolicy, hle_export, registry, runtime};

/// `GetModuleHandleW(NULL)` must return the title's image, not our exe;
/// title images and our console modules are found by name.
pub extern "system" fn GetModuleHandleW(name: *const u16) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    match find_module(&wide(name), Ask::Probe) {
        ModuleLookup::Resolved(handle) => handle,
        ModuleLookup::Host(dll) => host::get_system_module_handle(&dll),
    }
}

/// See [`GetModuleHandleW`].
pub extern "system" fn GetModuleHandleA(name: *const u8) -> *mut c_void {
    if name.is_null() {
        return runtime::main_image().unwrap_or(0) as *mut c_void;
    }
    match find_module(&narrow(name), Ask::Probe) {
        ModuleLookup::Resolved(handle) => handle,
        ModuleLookup::Host(dll) => host::get_system_module_handle(&dll),
    }
}

/// `GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS`: the name is an address in the
/// module.
const FROM_ADDRESS: u32 = 4;

/// What [`GetModuleHandleW`] answers, plus a module found by an address in
/// it; `None` leaves it to the host.
fn title_module(flags: u32, name: Option<String>, address: usize) -> Option<*mut c_void> {
    if flags & FROM_ADDRESS != 0 {
        return runtime::image_containing(address).map(|base| base as *mut c_void);
    }
    match name {
        None => runtime::main_image().map(|base| base as *mut c_void),
        Some(name) => match find_module(&name, Ask::Probe) {
            ModuleLookup::Resolved(handle) => Some(handle),
            ModuleLookup::Host(dll) => Some(host::get_system_module_handle(&dll)),
        },
    }
}

fn give_module(out: *mut *mut c_void, module: *mut c_void) -> i32 {
    const ERROR_INVALID_PARAMETER: u32 = 87;
    if out.is_null() {
        host::set_last_error(ERROR_INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: checked non-null; the title passes room for a handle.
    unsafe { out.write(module) };
    1
}

/// See [`GetModuleHandleW`]; title images and our console modules are not
/// counted references (the pin and unchanged-count flags change nothing).
pub extern "system" fn GetModuleHandleExW(
    flags: u32,
    name: *const u16,
    out: *mut *mut c_void,
) -> i32 {
    let text = (flags & FROM_ADDRESS == 0 && !name.is_null()).then(|| wide(name));
    match title_module(flags, text, name as usize) {
        Some(module) => give_module(out, module),
        None => host::get_module_handle_ex_w(flags, name, out),
    }
}

/// See [`GetModuleHandleExW`].
pub extern "system" fn GetModuleHandleExA(
    flags: u32,
    name: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    let text = (flags & FROM_ADDRESS == 0 && !name.is_null()).then(|| narrow(name));
    match title_module(flags, text, name as usize) {
        Some(module) => give_module(out, module),
        None => host::get_module_handle_ex_a(flags, name, out),
    }
}

/// A NUL-terminated string from the title.
fn narrow(text: *const u8) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe { CStr::from_ptr(text.cast()) }
        .to_string_lossy()
        .into_owned()
}

/// See [`narrow`].
fn wide(text: *const u16) -> String {
    // SAFETY: the title passes a NUL-terminated string.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

/// A title image's path is its original file, not our cache copy;
/// `NULL` means the title's exe.
pub extern "system" fn GetModuleFileNameW(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_w(module, out, size);
    };
    let wide: Vec<u16> = path.encode_utf16().collect();
    copy_truncated(&wide, title_buffer(out, size))
}

/// See [`GetModuleFileNameW`].
pub extern "system" fn GetModuleFileNameA(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
    let Some(path) = title_path(module) else {
        return host::get_module_file_name_a(module, out, size);
    };
    copy_truncated(path.as_bytes(), title_buffer(out, size))
}

/// The title's buffer of `size` elements; none for a null pointer (a slice
/// may not start at null, even an empty one, so `(NULL, 0)` would be
/// undefined behaviour).
fn title_buffer<'a, T>(out: *mut T, size: u32) -> &'a mut [T] {
    if out.is_null() {
        return &mut [];
    }
    // SAFETY: the title passes a buffer of `size` elements.
    unsafe { std::slice::from_raw_parts_mut(out, size as usize) }
}

fn title_path(module: *mut c_void) -> Option<String> {
    let base = if module.is_null() {
        runtime::main_image()?
    } else {
        module as usize
    };
    Some(runtime::image_path(base)?.to_string_lossy().into_owned())
}

/// `GetModuleFileName`'s contract: copy with a NUL; if it does not fit,
/// truncate to the buffer, report `ERROR_INSUFFICIENT_BUFFER` and return
/// the buffer size. A name that fits clears the last error, as the host
/// does: titles tell a truncated name from a whole one by it.
fn copy_truncated<T: Copy + Default>(text: &[T], out: &mut [T]) -> u32 {
    let Some(room) = out.len().checked_sub(1) else {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return 0;
    };
    let n = text.len().min(room);
    out[..n].copy_from_slice(&text[..n]);
    out[n] = T::default();
    if n < text.len() {
        host::set_last_error(ERROR_INSUFFICIENT_BUFFER);
        return out.len() as u32;
    }
    host::set_last_error(ERROR_SUCCESS);
    n as u32
}

const ERROR_SUCCESS: u32 = 0;

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;

/// Console-only DLLs we implement load as a pseudo handle (titles load
/// `xgameruntime.dll` this way), the title's DLLs as the images we map
/// (on first use if nothing imports them); allow-listed host DLLs load from
/// System32 only, never from the current folder or an arbitrary path.
pub extern "system" fn LoadLibraryExA(
    name: *const u8,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if name.is_null() {
        return host::load_null_library(file, flags);
    }
    match find_module(&narrow(name), Ask::library(flags)) {
        ModuleLookup::Resolved(handle) => handle,
        ModuleLookup::Host(dll) => host::load_system_library(&dll, file, flags),
    }
}

/// See [`LoadLibraryExA`].
pub extern "system" fn LoadLibraryExW(
    name: *const u16,
    file: *mut c_void,
    flags: u32,
) -> *mut c_void {
    if name.is_null() {
        return host::load_null_library(file, flags);
    }
    match find_module(&wide(name), Ask::library(flags)) {
        ModuleLookup::Resolved(handle) => handle,
        ModuleLookup::Host(dll) => host::load_system_library(&dll, file, flags),
    }
}

/// How a module is asked for by name.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    /// `GetModuleHandle`: only what is loaded.
    Probe,
    /// A load that runs the module's code.
    Load,
    /// A load as data or resources, with the title's `LoadLibraryEx` flags.
    Data(u32),
}

impl Ask {
    /// Loads as data or resources (`DONT_RESOLVE_DLL_REFERENCES`,
    /// `LOAD_LIBRARY_AS_DATAFILE(_EXCLUSIVE)`, `AS_IMAGE_RESOURCE`) run no
    /// code, so a title DLL we have not mapped can go to the host.
    fn library(flags: u32) -> Ask {
        if flags & (0x1 | 0x2 | 0x20 | 0x40) == 0 {
            Ask::Load
        } else {
            Ask::Data(flags)
        }
    }
}

pub extern "system" fn LoadLibraryA(name: *const u8) -> *mut c_void {
    LoadLibraryExA(name, std::ptr::null_mut(), 0)
}

pub extern "system" fn LoadLibraryW(name: *const u16) -> *mut c_void {
    LoadLibraryExW(name, std::ptr::null_mut(), 0)
}

/// Looks up our implementations behind a pseudo handle; real modules go to
/// the host.
pub extern "system" fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void {
    // `NULL` is the process's exe, which for the title is its own image.
    let module = if module.is_null() {
        runtime::main_image().unwrap_or(0) as *mut c_void
    } else {
        module
    };
    let Some(m) = registry().iter().find(|m| handle(m) == module) else {
        if let Some(ours) = host_override(module, name) {
            return ours;
        }
        return title_export(module, name, host::get_proc_address(module, name));
    };
    // Values below 0x10000 are ordinals; we export by name only.
    if (name as usize) < 0x1_0000 {
        tracing::warn!(
            module = m.name,
            ordinal = name as usize,
            "GetProcAddress by ordinal"
        );
        return std::ptr::null_mut();
    }
    // SAFETY: not an ordinal, so the title passes a NUL-terminated name.
    let name = unsafe { CStr::from_ptr(name.cast()) }.to_string_lossy();
    match m.exports.iter().find(|e| e.name == name) {
        Some(e) => e.address as *mut c_void,
        None => {
            tracing::warn!(module = m.name, %name, "GetProcAddress: not implemented");
            std::ptr::null_mut()
        }
    }
}

/// An export of one of the title's own DLLs, looked up by name, as the
/// loader binds an import of it: the Bink wrappers (`VICTORY_SKIP_BINK`)
/// and the FidelityFX interposer (DLSS) see it too, not only imports.
fn title_export(module: *mut c_void, name: *const u8, found: *mut c_void) -> *mut c_void {
    if found.is_null() || (name as usize) < 0x1_0000 {
        return found;
    }
    let Some(dll) = runtime::image_path(module as usize)
        .and_then(|p| p.file_name().map(|f| f.to_string_lossy().into_owned()))
    else {
        return found;
    };
    let symbol = narrow(name);
    let address = super::bink::wrap(&dll, &symbol, found as usize);
    #[cfg(windows)]
    let address = super::fidelityfx::wrap(&dll, &symbol, address);
    address as *mut c_void
}

/// What a host module's `name` (or ordinal) is bound to at import binding
/// when we override it: a title that looks a function up by name must not
/// get past our overrides (the network guard, path rewriting).
fn host_override(module: *mut c_void, name: *const u8) -> Option<*mut c_void> {
    if module.is_null() || runtime::image_path(module as usize).is_some() {
        return None;
    }
    let symbol = if (name as usize) < 0x1_0000 {
        format!("#{}", name as usize)
    } else {
        narrow(name)
    };
    let mut path = [0u16; 260];
    let len = host::get_module_file_name_w(module, path.as_mut_ptr(), path.len() as u32) as usize;
    let path = String::from_utf16_lossy(&path[..len.min(path.len())]);
    let file = path.rsplit('\\').next()?;
    let api_sets = HOST_API_SETS
        .iter()
        .filter(|(host, _)| host.eq_ignore_ascii_case(file))
        .flat_map(|(_, sets)| sets.iter().copied());
    std::iter::once(file)
        .chain(api_sets)
        .find_map(|dll| crate::registry::lookup(dll, &symbol))
        .map(|address| address as *mut c_void)
}

/// API sets the host implements in a DLL whose own name we do not serve,
/// for [`host_override`]: a title that loads the API set by name gets the
/// host DLL's handle. `user32.dll` is not in our modules' lists, since that
/// would also make it a pseudo module the title could load, where it is
/// refused now (the console has no `user32.dll`).
const HOST_API_SETS: &[(&str, &[&str])] = &[(
    "user32.dll",
    &["ext-ms-win-rtcore-ntuser-window-l1-1-0.dll"],
)];

/// Our pseudo modules and the title's images stay loaded: `LoadLibrary`
/// took no reference on them, so the host's count must not drop.
pub extern "system" fn FreeLibrary(module: *mut c_void) -> i32 {
    if registry().iter().any(|m| handle(m) == module)
        || runtime::image_path(module as usize).is_some()
    {
        return 1;
    }
    host::free_library(module)
}

/// Title images hear of thread starts and ends from us, not from the
/// Windows loader (`victory_loader::disable_thread_calls`).
pub extern "system" fn DisableThreadLibraryCalls(module: *mut c_void) -> i32 {
    host::disable_thread_library_calls(module)
}

/// Title debug output goes to our log (no debugger needs to be attached).
pub extern "system" fn OutputDebugStringA(text: *const u8) {
    if !text.is_null() {
        let text = narrow(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// See [`OutputDebugStringA`].
pub extern "system" fn OutputDebugStringW(text: *const u16) {
    if !text.is_null() {
        let text = wide(text);
        host::note_title_output(text.trim());
        tracing::info!(target: "title", "{}", text.trim_end());
    }
}

/// The CRT's `exit`, through which the title's entry point returns: logs
/// the code and the caller, then exits on the host.
pub extern "C" fn exit(code: i32) -> ! {
    tracing::warn!(code, from = %host::callers(), "title exits");
    host::exit(code)
}

/// The title's `ExitProcess`: Windows tells every loaded DLL the process is
/// ending before it goes; title images are mapped by us (prepared copies
/// with no entry point and no TLS callbacks), so the OS loader tells them
/// nothing and only our notices can. The CRT's atexit functions do not run,
/// as Windows does not run them for `ExitProcess`.
pub extern "system" fn ExitProcess(code: u32) -> ! {
    tracing::warn!(code, from = %host::callers(), "title calls ExitProcess");
    #[cfg(windows)]
    victory_loader::exit_notices();
    host::exit_process(code)
}

/// The CRT's `abort` (also reached from `terminate`): logged like [`exit`].
pub extern "C" fn abort() -> ! {
    tracing::error!(from = %host::callers(), "title aborts");
    host::abort()
}

/// The CRT's `terminate` and the STL's invalid-argument exit: logged, then
/// the host's `abort`.
pub extern "C" fn terminate() -> ! {
    tracing::error!(from = %host::callers(), "title calls terminate");
    host::abort()
}

/// See [`terminate`].
pub extern "C" fn _invalid_parameter_noinfo_noreturn() -> ! {
    tracing::error!(from = %host::callers(), "title passed an invalid parameter");
    host::abort()
}

/// The title's unhandled-exception filter. Ours stands in front of it and
/// reports the crash first; the title still gets its own back.
static TITLE_FILTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub extern "system" fn SetUnhandledExceptionFilter(filter: usize) -> usize {
    host::set_unhandled_exception_filter(report_unhandled);
    TITLE_FILTER.swap(filter, std::sync::atomic::Ordering::AcqRel)
}

extern "system" fn report_unhandled(info: *const c_void) -> i32 {
    host::report_unhandled(info);
    match TITLE_FILTER.load(std::sync::atomic::Ordering::Acquire) {
        0 => 0, // EXCEPTION_CONTINUE_SEARCH
        filter => {
            type Filter = extern "system" fn(*const c_void) -> i32;
            // SAFETY: the title registered this filter.
            let filter: Filter = unsafe { std::mem::transmute(filter) };
            filter(info)
        }
    }
}

/// See [`exit`]; only the current process is logged.
pub extern "system" fn TerminateProcess(process: *mut c_void, code: u32) -> i32 {
    if process as isize == -1 {
        tracing::warn!(code, from = %host::callers(), "title terminates the process");
    }
    host::terminate_process(process, code)
}

/// The pseudo handle of one of our modules: its address, never a real image.
fn handle(m: &HleModule) -> *mut c_void {
    m as *const HleModule as *mut c_void
}

enum ModuleLookup {
    /// Handled directly: a title image, a pseudo module, or a refused lookup (`NULL`).
    Resolved(*mut c_void),
    /// An allow-listed host System32 DLL, validated as a bare file name.
    Host(String),
}

/// The host's `System32` directory (lower-case, without trailing `\`), taken
/// from `kernel32.dll`'s own loaded path.
fn system32_dir() -> Option<String> {
    static DIR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let name: Vec<u16> = "kernel32.dll".encode_utf16().chain([0]).collect();
        let module = host::get_module_handle_w(name.as_ptr());
        if module.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let len = host::get_module_file_name_w(module, buf.as_mut_ptr(), buf.len() as u32) as usize;
        if len == 0 || len >= buf.len() {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len]);
        let full = full.strip_prefix(r"\\?\").unwrap_or(&full);
        let (dir, _) = full.rsplit_once('\\')?;
        Some(dir.trim_end_matches('\\').to_ascii_lowercase())
    })
    .clone()
}

/// True if `path` names a host DLL without escaping `System32`: either a bare
/// file name (`kernel32`, `dbghelp.dll`), or a direct child of the host's
/// `System32` directory (optionally prefixed with `\\?\`) with no traversal.
fn is_allowed_host_path(path: &str) -> bool {
    if crate::host::is_bare_dll_name(path) {
        return true;
    }
    let trimmed = path.strip_prefix(r"\\?\").unwrap_or(path);
    if trimmed.starts_with(['\\', '/']) {
        return false;
    }
    let Some((dir, name)) = trimmed.rsplit_once(['\\', '/']) else {
        return false;
    };
    if !crate::host::is_bare_dll_name(name) {
        return false;
    }
    let normalized_dir = dir.replace('/', "\\");
    let normalized_dir = normalized_dir.trim_end_matches('\\');
    if normalized_dir
        .split('\\')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return false;
    }
    system32_dir().is_some_and(|sys32| normalized_dir.eq_ignore_ascii_case(&sys32))
}

/// The title's images and our console modules by name; allow-listed host DLLs
/// return [`ModuleLookup::Host`] with their bare name so callers load them
/// from System32 only (as at import binding); others fail. A load maps a
/// title DLL not mapped yet; a load as data hands it to the host from the
/// title's folder.
fn find_module(path: &str, ask: Ask) -> ModuleLookup {
    let file = dll_file(path);
    match resolve(&file, ask, runtime::title_dir().as_deref()) {
        // An allow-listed name pointed outside System32 is beyond what we guard.
        Found::Host if !is_allowed_host_path(path) => answer(path, Found::Refused),
        found => answer(&file, found),
    }
}

/// The file name a module name means: its last component, and, as the
/// Windows loader reads it, a name without extension is a DLL.
fn dll_file(path: &str) -> String {
    let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
    if file.contains('.') {
        file.to_owned()
    } else {
        format!("{file}.dll")
    }
}

/// What [`resolve`] made of a module name.
#[derive(Debug, PartialEq)]
enum Found {
    /// A title image or one of our pseudo modules (null: mapping failed).
    Module(*mut c_void),
    /// A DLL the host policy passes through: the host's to answer.
    Host,
    /// One of the title's DLLs, in its folder, not mapped (yet): asked
    /// without loading it, as `GetModuleHandle` does.
    NotLoaded,
    /// One of the title's DLLs, not mapped, loaded as data with these
    /// flags: the host maps its file, which runs no code.
    DataFile(std::path::PathBuf, u32),
    /// A host DLL outside the host policy.
    Refused,
}

/// [`find_module`] for the file name `file`, with the title's DLLs in
/// `title_dir`.
fn resolve(file: &str, ask: Ask, title_dir: Option<&std::path::Path>) -> Found {
    let load = ask == Ask::Load;
    // Loads go through the title DLL loader first: it waits for a DLL that
    // another thread is still initialising, as the Windows loader lock does.
    if load {
        match runtime::load_title_dll(file) {
            Ok(Some(base)) => return Found::Module(base as *mut c_void),
            Ok(None) => {}
            // Not the host: it would load the unpatched DLL from the title's folder.
            Err(error) => {
                tracing::error!(dll = file, %error, "mapping a title DLL failed");
                host::set_last_error(ERROR_MOD_NOT_FOUND);
                return Found::Module(std::ptr::null_mut());
            }
        }
    }
    if let Some(base) = runtime::image_named(file) {
        return Found::Module(base as *mut c_void);
    }
    // DLLs the host has too are real host modules, whatever `--strict` says.
    let host_dll = HostPolicy::default().allows(file);
    if !host_dll && let Some(m) = registry().iter().find(|m| m.serves(file)) {
        if load {
            tracing::info!(dll = file, "loaded as a pseudo module");
        }
        return Found::Module(handle(m));
    }
    if host_dll {
        return Found::Host;
    }
    let title_file = title_dir
        .map(|dir| dir.join(file))
        .filter(|path| path.is_file());
    match (ask, title_file) {
        (Ask::Probe, Some(_)) => return Found::NotLoaded,
        (Ask::Data(flags), Some(path)) => return Found::DataFile(path, flags),
        _ => {}
    }
    // Any other host DLL (wininet, urlmon, ...) is beyond what we guard, and
    // the console does not have it. (A host DLL named by a path outside
    // System32 is refused by [`find_module`].)
    Found::Refused
}

/// What the title is given for `found`: [`ModuleLookup::Host`] (the bare
/// name) asks the host's System32; a title DLL loaded as data is the host's
/// load of its file; a title DLL not loaded yet and a refused one are `NULL`
/// with `ERROR_MOD_NOT_FOUND`, as the host answers for a module it does not
/// have.
fn answer(file: &str, found: Found) -> ModuleLookup {
    match found {
        Found::Module(module) => return ModuleLookup::Resolved(module),
        Found::Host => return ModuleLookup::Host(file.to_owned()),
        Found::DataFile(path, flags) => {
            tracing::debug!(dll = file, flags, "a title DLL loaded as data by the host");
            let (path, none) = (wide_path(&path), std::ptr::null_mut());
            return ModuleLookup::Resolved(host::load_library_ex_w(path.as_ptr(), none, flags));
        }
        Found::NotLoaded => tracing::debug!(dll = file, "a title DLL not loaded yet"),
        Found::Refused => refuse(file),
    }
    host::set_last_error(ERROR_MOD_NOT_FOUND);
    ModuleLookup::Resolved(std::ptr::null_mut())
}

/// A NUL-terminated wide path, for the host.
fn wide_path(path: &std::path::Path) -> Vec<u16> {
    path.to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect()
}

/// DLL names the title was refused, each logged once.
static REFUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Logs a DLL name the title is refused, once.
fn refuse(file: &str) {
    let file = file.to_ascii_lowercase();
    let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
    if !refused.contains(&file) {
        tracing::info!(dll = file, "a host DLL outside the host policy: refused");
        refused.push(file);
    }
}

const ERROR_MOD_NOT_FOUND: u32 = 126;

/// The title's argument list: the program, then what was given after `--`.
/// The host's own would be ours (`victory run <exe> ...`), and the title
/// looks at fixed places in it (`-skipToIIS` only as the first argument).
struct TitleArgv {
    count: std::cell::UnsafeCell<i32>,
    list: std::cell::UnsafeCell<*mut *mut c_char>,
}

// SAFETY: never written here after it was made; the title's C runtime start
// reads it once, on one thread.
unsafe impl Send for TitleArgv {}
// SAFETY: as above.
unsafe impl Sync for TitleArgv {}

/// Kept for the whole run: the title holds on to the pointers.
fn title_argv(program: &str, args: &[String]) -> TitleArgv {
    let list: Vec<*mut c_char> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .filter_map(|a| std::ffi::CString::new(a).ok())
        .map(std::ffi::CString::into_raw)
        .collect();
    let count = list.len() as i32;
    // `argv[argc]` is null.
    let list: Box<[*mut c_char]> = list.into_iter().chain(Some(std::ptr::null_mut())).collect();
    TitleArgv {
        count: count.into(),
        list: Box::leak(list).as_mut_ptr().into(),
    }
}

fn argv() -> &'static TitleArgv {
    static ARGV: std::sync::OnceLock<TitleArgv> = std::sync::OnceLock::new();
    ARGV.get_or_init(|| {
        // The program's name stays what the host says (as it was before).
        let program = std::env::args_os().next().unwrap_or_default();
        let args = runtime::title_args();
        tracing::info!(?args, "the title's arguments");
        title_argv(&program.to_string_lossy(), args)
    })
}

/// See [`TitleArgv`].
pub extern "C" fn __p___argc() -> *mut i32 {
    argv().count.get()
}

/// See [`TitleArgv`].
pub extern "C" fn __p___argv() -> *mut *mut *mut c_char {
    argv().list.get()
}

/// One argument as `CommandLineToArgvW` and the C runtime read it back:
/// quoted when empty or holding a blank or quote, a quote escaped, and the
/// backslashes before a quote (or the closing one) doubled.
fn quote_arg(arg: &str, line: &mut String) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']) {
        line.push_str(arg);
        return;
    }
    line.push('"');
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                line.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                slashes = 0;
            }
            _ => {
                line.extend(std::iter::repeat_n('\\', slashes));
                slashes = 0;
            }
        }
        if c != '\\' {
            line.push(c);
        }
    }
    line.extend(std::iter::repeat_n('\\', slashes * 2));
    line.push('"');
}

/// The program and the title's arguments as one command line. The program
/// is read without escapes (up to the first blank, or between quotes), so
/// it is only quoted, which a path without quotes survives.
fn command_line(program: &str, args: &[String]) -> String {
    let mut line = if program.contains([' ', '\t']) {
        format!("\"{program}\"")
    } else {
        program.to_owned()
    };
    for arg in args {
        line.push(' ');
        quote_arg(arg, &mut line);
    }
    line
}

/// The title's command line, both widths, kept for the whole run: the
/// title may hold on to the pointer.
fn title_command_line() -> &'static (std::ffi::CString, Vec<u16>) {
    static LINE: std::sync::OnceLock<(std::ffi::CString, Vec<u16>)> = std::sync::OnceLock::new();
    LINE.get_or_init(|| {
        let program = std::env::args_os().next().unwrap_or_default();
        let line = command_line(&program.to_string_lossy(), runtime::title_args());
        tracing::info!(%line, "the title's command line");
        let wide: Vec<u16> = line.encode_utf16().chain(Some(0)).collect();
        (host::ansi(&wide), wide)
    })
}

/// The command line that matches [`__p___argv`]: the host's is ours
/// (`victory play <exe> --res ...`), options the title must not see. The
/// narrow line is the wide one in the ANSI code page, as Windows gives it
/// (a character the code page lacks becomes its default character); a NUL
/// inside an argument ends it there, as in [`title_argv`].
pub extern "system" fn GetCommandLineA() -> *const c_char {
    title_command_line().0.as_ptr()
}

/// See [`GetCommandLineA`].
pub extern "system" fn GetCommandLineW() -> *const u16 {
    title_command_line().1.as_ptr()
}

/// The title's thread priorities, but for the lowest two, which become
/// "below normal". Six of the title's threads run at "idle", the streaming
/// pager's among them; on the console they have what the rest of the title
/// leaves of its cores. A PC's processors are also wanted by other programs
/// and by our own workers (sixteen when pipelines are made): with every
/// one of them busy such a thread ran once in four seconds or so, when the
/// host's scheduler took pity, and the loading that waits for it with it
/// (run stream-3: loads seen to be done 1.1 s late on average, 4.8 s at
/// worst). `VICTORY_TITLE_PRIORITIES=0`: as the title sets them.
///
/// `VICTORY_STARTUP_PRIORITIES=<seconds>` (off by default) raises them for
/// the first seconds of the run only, while the title loads beside the
/// pipeline library's loads, and gives them back what they asked for after
/// (with `VICTORY_TITLE_PRIORITIES=0`; without it they stay raised). It
/// also holds every title thread at normal at most, for the whole run: the
/// process runs above normal, and a title thread at "highest" or "time
/// critical" would be level with or above the normal threads of another program
/// in the high class that must not wait for us.
fn title_priority(asked: i32, raise: bool, cap: bool) -> i32 {
    const IDLE: i32 = -15;
    const LOWEST: i32 = -2;
    const BELOW_NORMAL: i32 = -1;
    const NORMAL: i32 = 0;
    const TIME_CRITICAL: i32 = 15;
    match asked {
        IDLE..=LOWEST if raise => BELOW_NORMAL,
        1..=TIME_CRITICAL if cap => NORMAL,
        other => other,
    }
}

/// Whether idle and lowest asks are raised, and asks above normal held at
/// normal, `elapsed` into the run: see [`title_priority`].
fn priority_rules(
    as_set: bool,
    startup: Option<std::time::Duration>,
    elapsed: std::time::Duration,
) -> (bool, bool) {
    match startup {
        None => (!as_set, false),
        Some(window) => (!as_set || elapsed < window, true),
    }
}

/// `VICTORY_TITLE_PRIORITY_MAX=n` (-1 to 2, off by default): every title thread
/// held at `n` at most for the whole run, except "time critical" (audio), which
/// is kept. Prevents RAGE 9's spinning `HIGHEST` job threads from preempting
/// the submitting thread and helpers on 6-8 core CPUs.
fn priority_max() -> Option<i32> {
    static MAX: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        let max = std::env::var("VICTORY_TITLE_PRIORITY_MAX")
            .ok()
            .and_then(|v| v.trim().parse::<i32>().ok())
            .map(|n| n.clamp(-1, 2));
        if let Some(n) = max {
            tracing::info!(n, "the title's thread priorities are capped (VICTORY_TITLE_PRIORITY_MAX), time critical kept");
        }
        max
    })
}

/// `given` held at `max` at most, "time critical" kept ([`priority_max`]).
fn held_at(given: i32, max: Option<i32>) -> i32 {
    const TIME_CRITICAL: i32 = 15;
    match max {
        Some(max) if given != TIME_CRITICAL => given.min(max),
        _ => given,
    }
}

/// `VICTORY_STARTUP_PRIORITIES`, in seconds.
fn startup_window() -> Option<std::time::Duration> {
    static WINDOW: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *WINDOW.get_or_init(|| {
        let window = std::env::var("VICTORY_STARTUP_PRIORITIES")
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(std::time::Duration::from_secs_f64)?;
        tracing::info!(
            seconds = window.as_secs_f64(),
            "title threads raised at startup, and held at normal at most"
        );
        std::thread::Builder::new()
            .name("startup-priorities".into())
            .spawn(move || {
                std::thread::sleep(window.saturating_sub(run_time()));
                give_back_startup_raises();
            })
            .ok();
        Some(window)
    })
}

/// How long the process has run.
fn run_time() -> std::time::Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let [mut created, mut exited, mut kernel, mut user, mut now] = [zero; 5];
    // SAFETY: plain calls on our own process, into locals.
    let ok = unsafe {
        GetSystemTimeAsFileTime(&mut now);
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } != 0;
    if !ok {
        return std::time::Duration::ZERO;
    }
    std::time::Duration::from_nanos(ticks(now).saturating_sub(ticks(created)) * 100)
}

/// Title threads raised only by `VICTORY_STARTUP_PRIORITIES`, each with the
/// priority it asked for; `None` once they were given it back.
static STARTUP_RAISED: std::sync::Mutex<Option<Vec<(usize, i32)>>> =
    std::sync::Mutex::new(Some(Vec::new()));

/// Ends the startup raise: each thread it raised gets what it asked for.
fn give_back_startup_raises() {
    use windows_sys::Win32::Foundation::CloseHandle;
    let Some(raised) = STARTUP_RAISED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    else {
        return;
    };
    let threads = raised.len();
    for (thread, asked) in raised {
        // SAFETY: our own duplicate of the thread's handle, closed once.
        unsafe {
            windows_sys::Win32::System::Threading::SetThreadPriority(thread as _, asked);
            CloseHandle(thread as _);
        }
    }
    tracing::info!(
        threads,
        at = run_time().as_secs_f64(),
        "startup raise of title threads ended"
    );
}

#[cfg(test)]
static W4_TEST_TRACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn w4_sched_can_activate_from(env_val: Option<&std::ffi::OsStr>, in_ab: bool) -> bool {
    in_ab || env_val.is_some_and(|v| v == "1")
}

/// Whether `VICTORY_W4_SCHED_RELIEF` is enabled statically (`=1`) or registered
/// in `VICTORY_AB`. When `false` (default), `SetThreadPriority` and
/// `SetThreadGroupAffinity` execute 100% baseline pass-through with zero handle
/// duplication, zero mutex locks, and zero extra Win32 queries.
fn w4_sched_can_activate() -> bool {
    #[cfg(test)]
    if W4_TEST_TRACK.load(std::sync::atomic::Ordering::Acquire) {
        return true;
    }
    static CAN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CAN.get_or_init(|| {
        #[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
        let in_ab = victory_gpu::switched("VICTORY_W4_SCHED_RELIEF").is_some();
        #[cfg(not(all(windows, any(feature = "diagnostics", feature = "ab"))))]
        let in_ab = false;
        w4_sched_can_activate_from(std::env::var_os("VICTORY_W4_SCHED_RELIEF").as_deref(), in_ab)
    })
}

fn w4_sched_static() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_W4_SCHED_RELIEF").is_some_and(|v| v == "1"))
}

#[cfg(windows)]
fn log_w4_sched_once() {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    if w4_sched_static() {
        LOGGED.call_once(|| {
            tracing::info!(
                "guest TIME_CRITICAL priority cap and submit-core affinity steering enabled (VICTORY_W4_SCHED_RELIEF=1)"
            );
        });
    }
}

/// `VICTORY_W4_SCHED_RELIEF=1` (`0` / off by default; live-toggleable via
/// `VICTORY_AB` through `victory_gpu::switched`): caps guest `TIME_CRITICAL`
/// (`+15`) audio/controller threads to `THREAD_PRIORITY_ABOVE_NORMAL` (`+1`)
/// (and un-capped `HIGHEST` general job workers to `NORMAL` `0`), and steers
/// guest thread affinities and CPU sets off `victory-submit`'s reserved core.
#[cfg(windows)]
fn w4_sched_relief() -> bool {
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    if let Some(on) = victory_gpu::switched("VICTORY_W4_SCHED_RELIEF") {
        return on;
    }
    w4_sched_static()
}

/// Applies `VICTORY_W4_SCHED_RELIEF` priority relief on top of `base_given`
/// (the stock result of [`title_priority`] and [`held_at`]).
fn w4_effective_priority(asked: i32, base_given: i32, relief: bool) -> i32 {
    const NORMAL: i32 = 0;
    const ABOVE_NORMAL: i32 = 1;
    const HIGHEST: i32 = 2;
    const TIME_CRITICAL: i32 = 15;
    if !relief {
        return base_given;
    }
    if (HIGHEST..TIME_CRITICAL).contains(&asked) {
        base_given.min(NORMAL)
    } else {
        base_given.min(ABOVE_NORMAL)
    }
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
const MAX_TRACKED_GUEST_THREADS: usize = 256;

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
struct TrackedGuestThread {
    tid: u32,
    handle: usize,
    priority: Option<(i32, i32)>,
    group_affinity: Option<(
        windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
        windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
    )>,
    w4_cpu_sets_applied: bool,
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
static GUEST_THREADS: std::sync::Mutex<Vec<TrackedGuestThread>> = std::sync::Mutex::new(Vec::new());

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
fn guest_thread_alive(handle: usize) -> bool {
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    // SAFETY: zero-timeout poll on a thread handle duplicated by this process.
    unsafe { WaitForSingleObject(handle as _, 0) != WAIT_OBJECT_0 }
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
fn duplicate_guest_thread(thread: *mut c_void) -> Option<usize> {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut kept = std::ptr::null_mut();
    // SAFETY: duplicates the title's handle (including pseudo-handles) into a real handle in our process.
    let ok = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            thread,
            GetCurrentProcess(),
            &mut kept,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    (ok != 0 && !kept.is_null()).then_some(kept as usize)
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
fn prune_dead_guest_threads(entries: &mut Vec<TrackedGuestThread>) {
    use windows_sys::Win32::Foundation::CloseHandle;
    entries.retain(|e| {
        let alive = guest_thread_alive(e.handle);
        if !alive {
            // SAFETY: closing an exited thread handle duplicated by this module.
            unsafe { CloseHandle(e.handle as _) };
        }
        alive
    });
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
fn upsert_guest_thread_locked<F>(entries: &mut Vec<TrackedGuestThread>, thread: *mut c_void, update: F)
where
    F: FnOnce(&mut TrackedGuestThread),
{
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::GetThreadId;
    // SAFETY: queries thread ID on the title's thread handle (returns 0 if invalid).
    let tid = unsafe { GetThreadId(thread) };
    if tid == 0 {
        return;
    }
    if let Some(existing) = entries.iter_mut().find(|e| e.tid == tid) {
        if !guest_thread_alive(existing.handle) {
            if let Some(fresh) = duplicate_guest_thread(thread) {
                // SAFETY: closing the stale handle before replacing it.
                unsafe { CloseHandle(existing.handle as _) };
                existing.handle = fresh;
                existing.priority = None;
                existing.group_affinity = None;
                existing.w4_cpu_sets_applied = false;
            } else {
                return;
            }
        }
        update(existing);
        return;
    }
    if entries.len() >= MAX_TRACKED_GUEST_THREADS {
        prune_dead_guest_threads(entries);
        if entries.len() >= MAX_TRACKED_GUEST_THREADS {
            return;
        }
    }
    let Some(handle) = duplicate_guest_thread(thread) else {
        return;
    };
    let mut entry = TrackedGuestThread {
        tid,
        handle,
        priority: None,
        group_affinity: None,
        w4_cpu_sets_applied: false,
    };
    update(&mut entry);
    entries.push(entry);
}

#[cfg(all(windows, any(feature = "diagnostics", feature = "ab")))]
fn ensure_w4_ab_watcher() {
    static WATCHER: std::sync::Once = std::sync::Once::new();
    let Some(initial) = victory_gpu::switched("VICTORY_W4_SCHED_RELIEF") else {
        return;
    };
    WATCHER.call_once(move || {
        let mut last = initial;
        std::thread::Builder::new()
            .name("victory-w4-sched".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    let mut entries = GUEST_THREADS.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(now) = victory_gpu::switched("VICTORY_W4_SCHED_RELIEF") else {
                        break;
                    };
                    if now != last {
                        reconcile_w4_sched_relief_locked(&mut entries, now);
                        last = now;
                    }
                }
            })
            .ok();
    });
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
fn reconcile_w4_sched_relief_locked(entries: &mut Vec<TrackedGuestThread>, relief: bool) {
    use windows_sys::Win32::System::Threading::{
        SetThreadGroupAffinity as host_set, SetThreadPriority as host_prio,
        SetThreadSelectedCpuSets,
    };
    let (allowed_mask, allowed_ids) = if relief {
        allowed_guest_cpu_targets()
    } else {
        (host_group0_mask(), Vec::new())
    };
    let host_mask = host_group0_mask();
    let mode = title_affinity();
    prune_dead_guest_threads(entries);
    for entry in entries.iter_mut() {
        if let Some((asked, base_given)) = entry.priority {
            let target = w4_effective_priority(asked, base_given, relief);
            // SAFETY: duplicated handle to a live guest thread.
            unsafe { host_prio(entry.handle as _, target) };
        }
        if mode == TitleAffinity::Free || entry.group_affinity.is_none() {
            if relief && !allowed_ids.is_empty() {
                // SAFETY: duplicated handle and system CPU set ids from `GetProcessDefaultCpuSets`.
                unsafe {
                    SetThreadSelectedCpuSets(
                        entry.handle as _,
                        allowed_ids.as_ptr(),
                        allowed_ids.len() as u32,
                    )
                };
                entry.w4_cpu_sets_applied = true;
            } else if !relief && entry.w4_cpu_sets_applied {
                // SAFETY: `(null, 0)` clears explicit CPU set selection on this thread.
                unsafe { SetThreadSelectedCpuSets(entry.handle as _, std::ptr::null(), 0) };
                entry.w4_cpu_sets_applied = false;
            }
        } else if let Some((stock, fallback)) = entry.group_affinity {
            if relief && stock.Group == 0 {
                let mut steered = stock;
                steered.Mask = steer_guest_mask(stock.Mask, host_mask, allowed_mask);
                // SAFETY: duplicated handle and valid Group 0 affinity mask.
                unsafe { host_set(entry.handle as _, &steered, std::ptr::null_mut()) };
            } else if !relief {
                // SAFETY: restores stock affinity, or initial fallback if stock had out-of-range console bits.
                if unsafe { host_set(entry.handle as _, &stock, std::ptr::null_mut()) } == 0
                    && fallback.Mask != 0
                {
                    unsafe { host_set(entry.handle as _, &fallback, std::ptr::null_mut()) };
                }
                if entry.w4_cpu_sets_applied {
                    unsafe { SetThreadSelectedCpuSets(entry.handle as _, std::ptr::null(), 0) };
                    entry.w4_cpu_sets_applied = false;
                }
            }
        }
    }
}

#[cfg(all(windows, test))]
fn reconcile_w4_sched_relief(relief: bool) {
    let _ = group0_cpu_sets();
    let _ = title_affinity();
    let mut entries = GUEST_THREADS.lock().unwrap_or_else(|e| e.into_inner());
    reconcile_w4_sched_relief_locked(&mut entries, relief);
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
fn apply_guest_priority_w4(thread: *mut c_void, asked: i32, base_given: i32) -> (i32, i32) {
    use windows_sys::Win32::System::Threading::{
        SetThreadPriority as host_prio, SetThreadSelectedCpuSets,
    };
    log_w4_sched_once();
    let _ = group0_cpu_sets();
    let free = title_affinity() == TitleAffinity::Free;
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    ensure_w4_ab_watcher();

    // Serialize sampling `w4_sched_relief()`, updating `GUEST_THREADS`, and the
    // Win32 priority/CPU-set calls under leaf lock `GUEST_THREADS` (zero TOCTOU).
    let mut entries = GUEST_THREADS.lock().unwrap_or_else(|e| e.into_inner());
    let relief = w4_sched_relief();
    let given = w4_effective_priority(asked, base_given, relief);
    let allowed_ids = if relief {
        allowed_guest_cpu_targets().1
    } else {
        Vec::new()
    };
    upsert_guest_thread_locked(&mut entries, thread, |entry| {
        entry.priority = Some((asked, base_given));
        if relief && !allowed_ids.is_empty() && (free || entry.group_affinity.is_none()) {
            // SAFETY: duplicated handle and system CPU set ids from `GetProcessDefaultCpuSets`.
            unsafe {
                SetThreadSelectedCpuSets(
                    entry.handle as _,
                    allowed_ids.as_ptr(),
                    allowed_ids.len() as u32,
                )
            };
            entry.w4_cpu_sets_applied = true;
        }
    });
    // SAFETY: the title passes a thread handle; applied before releasing `GUEST_THREADS`.
    let ok = unsafe { host_prio(thread, given) };
    (given, ok)
}

#[cfg(all(windows, not(any(test, feature = "diagnostics", feature = "ab"))))]
fn apply_guest_priority_w4(thread: *mut c_void, asked: i32, base_given: i32) -> (i32, i32) {
    use windows_sys::Win32::System::Threading::{
        SetThreadPriority as host_prio, SetThreadSelectedCpuSets,
    };
    log_w4_sched_once();
    let relief = w4_sched_relief();
    let given = w4_effective_priority(asked, base_given, relief);
    if relief {
        let (_, allowed_ids) = allowed_guest_cpu_targets();
        if !allowed_ids.is_empty() {
            // SAFETY: the title's thread handle and system CPU set ids from `GetProcessDefaultCpuSets`.
            unsafe {
                SetThreadSelectedCpuSets(thread, allowed_ids.as_ptr(), allowed_ids.len() as u32)
            };
        }
    }
    // SAFETY: the title passes a thread handle.
    let ok = unsafe { host_prio(thread, given) };
    (given, ok)
}

/// [`title_priority`]. Each value the title asks for is logged once.
pub extern "system" fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32 {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    static AS_SET: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static ASKED: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
    let as_set = *AS_SET
        .get_or_init(|| std::env::var_os("VICTORY_TITLE_PRIORITIES").is_some_and(|v| v == "0"));
    let startup = startup_window();
    let (mut raise, cap) = priority_rules(as_set, startup, run_time());
    if raise
        && as_set
        && title_priority(priority, true, cap) != title_priority(priority, false, cap)
    {
        // Raised for startup only: kept to be given back, unless that was
        // done already.
        let mut raised = STARTUP_RAISED.lock().unwrap_or_else(|e| e.into_inner());
        let mut kept = std::ptr::null_mut();
        // SAFETY: a duplicate of the title's handle (a real one also for
        // the current thread's pseudo handle), closed when given back.
        raise = raised.is_some()
            && unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    thread,
                    GetCurrentProcess(),
                    &mut kept,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } != 0;
        if let Some(raised) = raised.as_mut().filter(|_| raise) {
            raised.push((kept as usize, priority));
        }
    }
    let base_given = held_at(title_priority(priority, raise, cap), priority_max());
    let (given, ok) = if w4_sched_can_activate() {
        #[cfg(windows)]
        {
            apply_guest_priority_w4(thread, priority, base_given)
        }
        #[cfg(not(windows))]
        {
            (base_given, 0)
        }
    } else {
        // SAFETY: the title passes a thread handle; pure baseline path when W4 is disabled.
        let ok =
            unsafe { windows_sys::Win32::System::Threading::SetThreadPriority(thread, base_given) };
        (base_given, ok)
    };
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if !asked.contains(&priority) {
        asked.push(priority);
        tracing::info!(
            asked = priority,
            given,
            "a title thread asks for this priority (logged once per value)"
        );
    }
    drop(asked);
    ok
}

/// How the title's thread affinities are applied (`VICTORY_TITLE_AFFINITY`):
/// `fast` (the default) maps the title's processor numbers onto the host's
/// fastest processors first, `free` leaves the title's threads to the host's
/// scheduler, `keep` applies them as asked.
///
/// The title pins its threads by processor number, as on the console's eight
/// cores that are all alike: its busiest workers (at "highest") to 0-7, one
/// thread at "time critical" to 13 alone. On a processor with two kinds of
/// core those numbers are a mix: on an Intel Core Ultra 7 265K the fast
/// cores are 0, 1, 6-9, 18 and 19, so 0-7 held four slow ones and 13 is a
/// slow one (thread dump in the prison cell, 2026-11-27). With `fast` the
/// title's 0-7 are the eight fast cores there; where all cores are alike the
/// order is the host's own and nothing changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TitleAffinity {
    Fast,
    Free,
    Keep,
}

fn title_affinity() -> TitleAffinity {
    static MODE: std::sync::OnceLock<TitleAffinity> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        match std::env::var("VICTORY_TITLE_AFFINITY")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("free") => TitleAffinity::Free,
            Some("keep") => TitleAffinity::Keep,
            _ => TitleAffinity::Fast,
        }
    })
}

/// Group 0's system CPU sets: `(Id, LogicalProcessorIndex, EfficiencyClass)`.
#[cfg(windows)]
fn group0_cpu_sets() -> &'static [(u32, u8, u8)] {
    static SETS: std::sync::OnceLock<Vec<(u32, u8, u8)>> = std::sync::OnceLock::new();
    SETS.get_or_init(|| {
        use windows_sys::Win32::System::SystemInformation::{
            GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let mut bytes = 0u32;
        // SAFETY: a size query, then the call into a buffer of that size.
        unsafe {
            GetSystemCpuSetInformation(
                std::ptr::null_mut(),
                0,
                &mut bytes,
                GetCurrentProcess(),
                0,
            )
        };
        let mut buffer = vec![0u64; (bytes as usize).div_ceil(8).max(1)];
        // SAFETY: as above; the buffer holds `bytes` bytes, aligned for the records.
        let ok = unsafe {
            GetSystemCpuSetInformation(
                buffer.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
                GetCurrentProcess(),
                0,
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        let mut sets = Vec::new();
        let mut at = 0usize;
        while at + size_of::<SYSTEM_CPU_SET_INFORMATION>() <= bytes as usize {
            // SAFETY: a record inside the buffer; each says its own size.
            let info = unsafe {
                &*(buffer
                    .as_ptr()
                    .cast::<u8>()
                    .add(at)
                    .cast::<SYSTEM_CPU_SET_INFORMATION>())
            };
            if info.Size == 0 {
                break;
            }
            // SAFETY: the record's type is CpuSet (the only one there is).
            let set = unsafe { &info.Anonymous.CpuSet };
            if set.Group == 0 {
                sets.push((set.Id, set.LogicalProcessorIndex, set.EfficiencyClass));
            }
            at += info.Size as usize;
        }
        sets
    })
}

/// Bitmask of all valid Group 0 logical processors on the host.
#[cfg(windows)]
fn host_group0_mask() -> usize {
    group0_cpu_sets().iter().fold(0usize, |m, &(_, lp, _)| {
        m | 1usize.checked_shl(u32::from(lp)).unwrap_or(0)
    })
}

/// Queries `GetProcessDefaultCpuSets` to discover whether `victory_gpu::cores`
/// carved a dedicated core for `victory-submit` (`VICTORY_SUBMIT_CORE_ALONE`,
/// `VICTORY_CACHE_CORES`, or `VICTORY_W4_SCHED_RELIEF`), returning
/// `(allowed_group0_mask, allowed_cpuset_ids)` for guest threads.
#[cfg(windows)]
fn allowed_guest_cpu_targets() -> (usize, Vec<u32>) {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessDefaultCpuSets};
    let sets = group0_cpu_sets();
    let host_mask = host_group0_mask();
    let mut buf = [0u32; 256];
    let mut required = 0u32;
    // SAFETY: queries this process's own default CPU set IDs into a stack buffer.
    let ok = unsafe {
        GetProcessDefaultCpuSets(
            GetCurrentProcess(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut required,
        )
    };
    if ok == 0 || required == 0 {
        return (host_mask, Vec::new());
    }
    let chosen = &buf[..(required as usize).min(buf.len())];
    let mut mask = 0usize;
    let mut ids = Vec::new();
    for &(id, lp, _) in sets {
        if chosen.contains(&id) {
            mask |= 1usize.checked_shl(u32::from(lp)).unwrap_or(0);
            ids.push(id);
        }
    }
    if mask == 0 {
        (host_mask, Vec::new())
    } else {
        (mask, ids)
    }
}

/// The host's logical processors of group 0, fastest first: by efficiency
/// class (higher is faster), then by number. `None` if they could not be
/// read.
#[cfg(windows)]
fn fast_first() -> Option<&'static [u8]> {
    static ORDER: std::sync::OnceLock<Option<Vec<u8>>> = std::sync::OnceLock::new();
    ORDER
        .get_or_init(|| {
            let sets = group0_cpu_sets();
            if sets.is_empty() {
                return None;
            }
            let cores: Vec<(u8, u8)> = sets.iter().map(|&(_, lp, cls)| (lp, cls)).collect();
            Some(order_fast_first(&cores))
        })
        .as_deref()
}

/// Logical processor numbers ordered fastest first (stable by number), from
/// `(number, efficiency class)` pairs.
fn order_fast_first(cores: &[(u8, u8)]) -> Vec<u8> {
    let mut cores = cores.to_vec();
    cores.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    cores.into_iter().map(|c| c.0).collect()
}

/// The title's processor mask with its processor `i` taken as the `i`-th of
/// `order`; bits past `order` stay as they are.
fn remap_mask(mask: usize, order: &[u8]) -> usize {
    let mut out = 0usize;
    for i in 0..usize::BITS as usize {
        if mask & (1 << i) == 0 {
            continue;
        }
        let to = order.get(i).map_or(i, |&p| p as usize);
        if to < usize::BITS as usize {
            out |= 1 << to;
        }
    }
    out
}

/// Upper half of `pool`'s logical processors (aligned to SMT pairs when `>= 4`
/// processors exist in `pool`), used for Xbox Cluster 1 (`>= LP 8`) and
/// out-of-pool masks under `VICTORY_W4_SCHED_RELIEF=1`.
fn upper_pool_mask(pool: usize) -> usize {
    let mut lps = [0u8; usize::BITS as usize];
    let mut n = 0usize;
    for i in 0..usize::BITS as usize {
        if pool & (1usize << i) != 0 {
            lps[n] = i as u8;
            n += 1;
        }
    }
    if n == 0 {
        return 0;
    }
    let start = if n >= 4 { (n / 2) & !1 } else { 0 };
    let mut out = 0usize;
    for &lp in &lps[start..n] {
        out |= 1usize << lp;
    }
    out
}

/// Steers a guest Group 0 affinity mask onto valid host logical processors
/// while excluding `victory-submit`'s reserved core (`allowed_mask`).
fn steer_guest_mask(mapped: usize, host_mask: usize, allowed_mask: usize) -> usize {
    if mapped == 0 || host_mask == 0 {
        return mapped;
    }
    let pool = if allowed_mask & host_mask != 0 {
        allowed_mask & host_mask
    } else {
        host_mask
    };
    if mapped & !pool == 0 {
        return mapped;
    }
    if (mapped & host_mask) == host_mask {
        return pool;
    }
    let upper = upper_pool_mask(pool);
    let kept = mapped & pool;
    if upper != 0 {
        kept | upper
    } else {
        pool
    }
}

#[cfg(all(windows, any(test, feature = "diagnostics", feature = "ab")))]
fn apply_guest_affinity_w4(
    thread: *mut c_void,
    affinity: *const windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
    previous: *mut windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
) -> i32 {
    use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
    use windows_sys::Win32::System::Threading::{
        GetThreadGroupAffinity, SetThreadGroupAffinity as host_set, SetThreadSelectedCpuSets,
    };
    log_w4_sched_once();
    let _ = group0_cpu_sets();
    let order = fast_first();
    let mode = title_affinity();
    #[cfg(any(feature = "diagnostics", feature = "ab"))]
    ensure_w4_ab_watcher();

    // Serialize sampling `w4_sched_relief()`, updating `GUEST_THREADS`, and
    // calling `host_set` / `SetThreadSelectedCpuSets` under `GUEST_THREADS` (zero TOCTOU).
    let mut entries = GUEST_THREADS.lock().unwrap_or_else(|e| e.into_inner());
    let relief = w4_sched_relief();
    if mode == TitleAffinity::Free {
        let allowed_ids = if relief {
            allowed_guest_cpu_targets().1
        } else {
            Vec::new()
        };
        upsert_guest_thread_locked(&mut entries, thread, |entry| {
            if relief && !allowed_ids.is_empty() {
                // SAFETY: duplicated handle and system CPU set ids from `GetProcessDefaultCpuSets`.
                unsafe {
                    SetThreadSelectedCpuSets(
                        entry.handle as _,
                        allowed_ids.as_ptr(),
                        allowed_ids.len() as u32,
                    )
                };
                entry.w4_cpu_sets_applied = true;
            }
        });
        if !previous.is_null() {
            // SAFETY: the title's thread handle and its out pointer.
            return unsafe { GetThreadGroupAffinity(thread, previous) };
        }
        return 1;
    }

    let mut before = GROUP_AFFINITY::default();
    // SAFETY: queries current affinity on the title's thread handle before modification.
    let have_before = unsafe { GetThreadGroupAffinity(thread, &mut before) } != 0;

    // SAFETY: `affinity` was checked non-null by caller.
    let mut stock = unsafe { *affinity };
    if mode == TitleAffinity::Fast
        && stock.Group == 0
        && let Some(order) = order
    {
        let mapped = remap_mask(stock.Mask, order);
        if mapped != 0 {
            stock.Mask = mapped;
        }
    }

    upsert_guest_thread_locked(&mut entries, thread, |entry| {
        let fallback = match entry.group_affinity {
            Some((_, prev_fallback)) if prev_fallback.Mask != 0 => prev_fallback,
            _ if have_before => before,
            _ => stock,
        };
        entry.group_affinity = Some((stock, fallback));
    });

    let mut effective = stock;
    if relief && effective.Group == 0 {
        let (allowed_mask, _) = allowed_guest_cpu_targets();
        effective.Mask = steer_guest_mask(effective.Mask, host_group0_mask(), allowed_mask);
    }
    // SAFETY: the title's thread handle and out pointer, applied before releasing `GUEST_THREADS`.
    unsafe { host_set(thread, &effective, previous) }
}

#[cfg(all(windows, not(any(test, feature = "diagnostics", feature = "ab"))))]
fn apply_guest_affinity_w4(
    thread: *mut c_void,
    affinity: *const windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
    previous: *mut windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
) -> i32 {
    use windows_sys::Win32::System::Threading::{
        GetThreadGroupAffinity, SetThreadGroupAffinity as host_set, SetThreadSelectedCpuSets,
    };
    log_w4_sched_once();
    let mode = title_affinity();
    let relief = w4_sched_relief();
    if mode == TitleAffinity::Free {
        if relief {
            let (_, allowed_ids) = allowed_guest_cpu_targets();
            if !allowed_ids.is_empty() {
                // SAFETY: the title's thread handle and system CPU set ids from `GetProcessDefaultCpuSets`.
                unsafe {
                    SetThreadSelectedCpuSets(thread, allowed_ids.as_ptr(), allowed_ids.len() as u32)
                };
            }
        }
        if !previous.is_null() {
            // SAFETY: the title's thread handle and its out pointer.
            return unsafe { GetThreadGroupAffinity(thread, previous) };
        }
        return 1;
    }

    // SAFETY: `affinity` was checked non-null by caller.
    let mut effective = unsafe { *affinity };
    if mode == TitleAffinity::Fast
        && effective.Group == 0
        && let Some(order) = fast_first()
    {
        let mapped = remap_mask(effective.Mask, order);
        if mapped != 0 {
            effective.Mask = mapped;
        }
    }
    if relief && effective.Group == 0 {
        let (allowed_mask, _) = allowed_guest_cpu_targets();
        effective.Mask = steer_guest_mask(effective.Mask, host_group0_mask(), allowed_mask);
    }
    // SAFETY: the title's thread handle and out pointer, our copy of its affinity.
    unsafe { host_set(thread, &effective, previous) }
}

/// Win32 `PROCESSOR_NUMBER` (`Group: u16`, `Number: u8`, `Reserved: u8`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessorNumber {
    pub Group: u16,
    pub Number: u8,
    pub Reserved: u8,
}
const _: () = assert!(size_of::<ProcessorNumber>() == 4);

fn allow_priority_boost_from(env_val: Option<&std::ffi::OsStr>) -> bool {
    env_val
        .and_then(|v| v.to_str())
        .is_some_and(|s| s.trim() == "1")
}

/// `VICTORY_ALLOW_PRIORITY_BOOST=1` (`0` / unset = off by default): intercepts
/// `SetProcessPriorityBoost(..., TRUE)` (`+0x21b5cf7`) and
/// `SetThreadPriorityBoost(..., TRUE)` so Windows 11 dynamic wakeup priority
/// boosts remain enabled across `victory.exe` (`victory-submit`, `THIN`
/// workers, and DX12 driver threads).
fn allow_priority_boost() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        allow_priority_boost_from(std::env::var_os("VICTORY_ALLOW_PRIORITY_BOOST").as_deref())
    })
}

fn apply_process_priority_boost(
    process: *mut c_void,
    disable_priority_boost: i32,
    allow_boost: bool,
) -> i32 {
    if !allow_boost {
        return host::set_process_priority_boost(process, disable_priority_boost);
    }
    if disable_priority_boost != 0 {
        let _ = host::set_process_priority_boost(host::current_process(), 0);
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::info!(
                asked_disable = disable_priority_boost,
                "intercepted SetProcessPriorityBoost(TRUE): keeping Windows dynamic wakeup priority boost enabled (VICTORY_ALLOW_PRIORITY_BOOST=1)"
            );
        });
        return 1;
    }
    host::set_process_priority_boost(process, 0)
}

fn apply_thread_priority_boost(
    thread: *mut c_void,
    disable_priority_boost: i32,
    allow_boost: bool,
) -> i32 {
    if !allow_boost {
        return host::set_thread_priority_boost(thread, disable_priority_boost);
    }
    if disable_priority_boost != 0 {
        let _ = host::set_thread_priority_boost(thread, 0);
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            tracing::info!(
                asked_disable = disable_priority_boost,
                "intercepted SetThreadPriorityBoost(TRUE): keeping thread dynamic wakeup priority boost enabled (VICTORY_ALLOW_PRIORITY_BOOST=1)"
            );
        });
        return 1;
    }
    host::set_thread_priority_boost(thread, 0)
}

/// Intercepts `SetProcessPriorityBoost`: passes through when
/// `VICTORY_ALLOW_PRIORITY_BOOST` is `0`/unset, or keeps OS priority boost
/// enabled (`bDisablePriorityBoost = 0`) and returns `TRUE` (`1`) when `=1`.
pub extern "system" fn SetProcessPriorityBoost(
    process: *mut c_void,
    disable_priority_boost: i32,
) -> i32 {
    apply_process_priority_boost(process, disable_priority_boost, allow_priority_boost())
}

/// Intercepts `SetThreadPriorityBoost`: passes through when
/// `VICTORY_ALLOW_PRIORITY_BOOST` is `0`/unset, or keeps thread priority boost
/// enabled (`bDisablePriorityBoost = 0`) and returns `TRUE` (`1`) when `=1`.
pub extern "system" fn SetThreadPriorityBoost(
    thread: *mut c_void,
    disable_priority_boost: i32,
) -> i32 {
    apply_thread_priority_boost(thread, disable_priority_boost, allow_priority_boost())
}

#[cfg(any(windows, test))]
fn pc_topology_remap_from(env_val: Option<&std::ffi::OsStr>) -> bool {
    env_val
        .and_then(|v| v.to_str())
        .is_some_and(|s| s.trim() == "1")
}

/// `VICTORY_PC_TOPOLOGY_REMAP=1` (`0` / unset = off by default): remaps Xbox's
/// hardcoded 14-LP cluster and single-core masks (`Cluster 0 = 0x00FF`,
/// `Cluster 1 = 0x3F00`, `Subrender = 0x1F00`, `1 << idx`) onto valid host
/// logical processors without banning any host core via `SetProcessDefaultCpuSets`.
#[cfg(windows)]
fn pc_topology_remap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        pc_topology_remap_from(std::env::var_os("VICTORY_PC_TOPOLOGY_REMAP").as_deref())
    })
}

#[cfg(any(windows, test))]
const XBOX_CLUSTER0_MASK: usize = 0x00FF;
#[cfg(any(windows, test))]
const XBOX_UPPER_BYTE_MASK: usize = 0xFF00;
#[cfg(any(windows, test))]
const XBOX_ALL_14_MASK: usize = 0x3FFF;

#[cfg(any(windows, test))]
fn ordered_process_lps(
    process_mask: usize,
    fast_order: Option<&[u8]>,
) -> ([u8; usize::BITS as usize], usize) {
    let mut lps = [0u8; usize::BITS as usize];
    let mut n = 0usize;
    let mut seen = 0usize;
    if let Some(order) = fast_order {
        for &lp in order {
            if u32::from(lp) < usize::BITS {
                let bit = 1usize << lp;
                if process_mask & bit != 0 && seen & bit == 0 {
                    lps[n] = lp;
                    n += 1;
                    seen |= bit;
                }
            }
        }
    }
    for i in 0..usize::BITS as usize {
        let bit = 1usize << i;
        if process_mask & bit != 0 && seen & bit == 0 {
            lps[n] = i as u8;
            n += 1;
            seen |= bit;
        }
    }
    (lps, n)
}

#[cfg(any(windows, test))]
fn cluster_split_index(n: usize) -> usize {
    if n >= 4 {
        (n / 2) & !1
    } else {
        n / 2
    }
}

#[cfg(any(windows, test))]
fn cluster_masks(lps: &[u8], n: usize, process_mask: usize) -> (usize, usize, usize) {
    if n <= 1 {
        return (process_mask, process_mask, 0);
    }
    let split = cluster_split_index(n);
    let mut lower = 0usize;
    for &lp in &lps[..split] {
        lower |= 1usize << lp;
    }
    let mut upper = 0usize;
    for &lp in &lps[split..n] {
        upper |= 1usize << lp;
    }
    (lower, upper, split)
}

#[cfg(any(windows, test))]
fn map_single_lp_index(idx: usize, lps: &[u8], n: usize, split: usize) -> u8 {
    if idx < n {
        lps[idx]
    } else if idx >= 8 && n > split {
        lps[split + ((idx - 8) % (n - split))]
    } else {
        lps[idx % n]
    }
}

/// Remaps Xbox's hardcoded 14-LP topology masks (`Cluster 0 = 0x00FF`,
/// `Cluster 1 = 0x3F00`, `Subrender = 0x1F00`, all-core `0x3FFF`, and
/// single-LP `1 << idx`) onto valid host logical processors in `process_mask`.
#[cfg(any(windows, test))]
fn remap_xbox_topology_mask(
    mask: usize,
    process_mask: usize,
    fast_order: Option<&[u8]>,
) -> usize {
    if process_mask == 0 {
        return mask;
    }
    if mask == 0 {
        return process_mask;
    }
    let (lps, n) = ordered_process_lps(process_mask, fast_order);
    if n <= 1 {
        return process_mask;
    }
    let (lower_mask, upper_mask, split) = cluster_masks(&lps, n, process_mask);

    if mask.count_ones() == 1 {
        let idx = mask.trailing_zeros() as usize;
        let lp = map_single_lp_index(idx, &lps, n, split);
        return 1usize << lp;
    }

    if (mask & XBOX_ALL_14_MASK) == XBOX_ALL_14_MASK || (n > 8 && (mask & process_mask) == process_mask) {
        return process_mask;
    }

    if mask & !XBOX_CLUSTER0_MASK == 0 && mask.count_ones() >= 6 {
        if mask == XBOX_CLUSTER0_MASK {
            return lower_mask;
        }
        let mut excluded = 0usize;
        for i in 0..8usize {
            if mask & (1usize << i) == 0 && i < split {
                excluded |= 1usize << lps[i];
            }
        }
        let trimmed = lower_mask & !excluded;
        return if trimmed != 0 { trimmed } else { lower_mask };
    }

    if mask & !XBOX_UPPER_BYTE_MASK == 0 && (mask & XBOX_UPPER_BYTE_MASK) != 0 {
        return upper_mask;
    }

    let mut out = 0usize;
    for i in 0..usize::BITS as usize {
        if mask & (1usize << i) != 0 {
            let lp = map_single_lp_index(i, &lps, n, split);
            out |= 1usize << lp;
        }
    }
    let out = out & process_mask;
    if out != 0 { out } else { process_mask }
}

#[cfg(any(windows, test))]
fn remap_xbox_ideal_processor(
    number: u8,
    process_mask: usize,
    fast_order: Option<&[u8]>,
) -> u8 {
    if process_mask == 0 {
        return number;
    }
    let (lps, n) = ordered_process_lps(process_mask, fast_order);
    if n == 0 {
        return number;
    }
    let split = if n <= 1 { 0 } else { cluster_split_index(n) };
    map_single_lp_index(usize::from(number), &lps, n, split)
}

#[cfg(windows)]
fn host_process_affinity_mask() -> usize {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessAffinityMask};
    let (mut proc_mask, mut sys_mask) = (0usize, 0usize);
    // SAFETY: queries this process's own affinity masks into stack locals.
    let ok = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut proc_mask, &mut sys_mask) };
    if ok != 0 && proc_mask != 0 {
        proc_mask
    } else {
        host_group0_mask()
    }
}

#[cfg(windows)]
fn target_group_and_mask(thread: *mut c_void) -> (u16, usize) {
    use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
    use windows_sys::Win32::System::Threading::GetThreadGroupAffinity;
    let proc_mask = host_process_affinity_mask();
    if proc_mask != 0 {
        return (0, proc_mask);
    }
    let mut current = GROUP_AFFINITY::default();
    // SAFETY: queries the thread's current group and mask when Group 0 process mask is unavailable.
    if unsafe { GetThreadGroupAffinity(thread, &mut current) } != 0 && current.Mask != 0 {
        (current.Group, current.Mask)
    } else {
        (0, 1)
    }
}

#[cfg(windows)]
fn log_pc_topology_remap_once(process_mask: usize, order: Option<&[u8]>) {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        let (lps, n) = ordered_process_lps(process_mask, order);
        let (c0, c1, _) = cluster_masks(&lps, n, process_mask);
        tracing::info!(
            logical_cpus = n,
            process_mask = %format!("{process_mask:#x}"),
            cluster0 = %format!("{c0:#x}"),
            cluster1 = %format!("{c1:#x}"),
            "PC topology cluster/LP affinity remapping active (VICTORY_PC_TOPOLOGY_REMAP=1)"
        );
    });
}

#[cfg(windows)]
fn apply_pc_topology_group_affinity(
    thread: *mut c_void,
    affinity: *const windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
    previous: *mut windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
    group: u16,
    valid_mask: usize,
    order: Option<&[u8]>,
) -> i32 {
    use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
    // SAFETY: `affinity` was checked non-null by caller.
    let asked = unsafe { *affinity };
    let remapped = GROUP_AFFINITY {
        Mask: remap_xbox_topology_mask(asked.Mask, valid_mask, order),
        Group: group,
        Reserved: [0; 3],
    };
    host::set_thread_group_affinity(thread, &remapped, previous)
}

#[cfg(windows)]
fn apply_pc_topology_affinity_mask(
    thread: *mut c_void,
    mask: usize,
    valid_mask: usize,
    order: Option<&[u8]>,
) -> usize {
    let remapped = remap_xbox_topology_mask(mask, valid_mask, order);
    host::set_thread_affinity_mask(thread, remapped)
}

#[cfg(windows)]
fn apply_pc_topology_ideal_processor_ex(
    thread: *mut c_void,
    ideal: *const ProcessorNumber,
    previous: *mut ProcessorNumber,
    group: u16,
    valid_mask: usize,
    order: Option<&[u8]>,
) -> i32 {
    // SAFETY: `ideal` was checked non-null by caller.
    let asked = unsafe { *ideal };
    let remapped = ProcessorNumber {
        Group: group,
        Number: remap_xbox_ideal_processor(asked.Number, valid_mask, order),
        Reserved: 0,
    };
    host::set_thread_ideal_processor_ex(thread, &remapped, previous)
}

/// [`title_affinity`].
#[cfg(windows)]
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
    previous: *mut windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
) -> i32 {
    use windows_sys::Win32::System::Threading::{
        GetThreadGroupAffinity, SetThreadGroupAffinity as host_set,
    };
    if affinity.is_null() {
        // SAFETY: forwards null pointer check to the host as given.
        return unsafe { host_set(thread, affinity, previous) };
    }
    if pc_topology_remap() {
        let order = (title_affinity() != TitleAffinity::Keep).then(fast_first).flatten();
        let (group, mut valid_mask) = target_group_and_mask(thread);
        if group == 0 && w4_sched_can_activate() && w4_sched_relief() {
            let (allowed, _) = allowed_guest_cpu_targets();
            if allowed & valid_mask != 0 {
                valid_mask &= allowed;
            }
        }
        log_pc_topology_remap_once(valid_mask, order);
        return apply_pc_topology_group_affinity(
            thread, affinity, previous, group, valid_mask, order,
        );
    }
    if w4_sched_can_activate() {
        return apply_guest_affinity_w4(thread, affinity, previous);
    }
    let mode = title_affinity();
    if mode == TitleAffinity::Keep {
        // SAFETY: the title's arguments, as given.
        return unsafe { host_set(thread, affinity, previous) };
    }
    if mode == TitleAffinity::Free {
        // As if it were done: the thread keeps what it has, and the title is
        // told that as before.
        if !previous.is_null() {
            // SAFETY: the title's thread handle and its out pointer.
            return unsafe { GetThreadGroupAffinity(thread, previous) };
        }
        return 1;
    }
    // SAFETY: `affinity` was checked non-null above.
    let mut asked = unsafe { *affinity };
    if asked.Group == 0
        && let Some(order) = fast_first()
    {
        let mapped = remap_mask(asked.Mask, order);
        if mapped != 0 {
            asked.Mask = mapped;
        }
    }
    // SAFETY: the title's thread handle and out pointer, our copy of its affinity.
    unsafe { host_set(thread, &asked, previous) }
}

/// Remaps `SetThreadAffinityMask` onto valid host logical processors when
/// `VICTORY_PC_TOPOLOGY_REMAP=1`; passes straight through when `0`/unset.
#[cfg(windows)]
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    if !pc_topology_remap() || mask == 0 {
        return host::set_thread_affinity_mask(thread, mask);
    }
    let order = (title_affinity() != TitleAffinity::Keep).then(fast_first).flatten();
    let mut valid_mask = host_process_affinity_mask();
    if w4_sched_can_activate() && w4_sched_relief() {
        let (allowed, _) = allowed_guest_cpu_targets();
        if allowed & valid_mask != 0 {
            valid_mask &= allowed;
        }
    }
    log_pc_topology_remap_once(valid_mask, order);
    apply_pc_topology_affinity_mask(thread, mask, valid_mask, order)
}

/// Remaps `SetThreadIdealProcessorEx` onto valid host logical processors when
/// `VICTORY_PC_TOPOLOGY_REMAP=1`; passes straight through when `0`/unset.
#[cfg(windows)]
pub extern "system" fn SetThreadIdealProcessorEx(
    thread: *mut c_void,
    ideal: *const ProcessorNumber,
    previous: *mut ProcessorNumber,
) -> i32 {
    if !pc_topology_remap() || ideal.is_null() {
        return host::set_thread_ideal_processor_ex(thread, ideal, previous);
    }
    let order = (title_affinity() != TitleAffinity::Keep).then(fast_first).flatten();
    let (group, mut valid_mask) = target_group_and_mask(thread);
    if group == 0 && w4_sched_can_activate() && w4_sched_relief() {
        let (allowed, _) = allowed_guest_cpu_targets();
        if allowed & valid_mask != 0 {
            valid_mask &= allowed;
        }
    }
    log_pc_topology_remap_once(valid_mask, order);
    apply_pc_topology_ideal_processor_ex(thread, ideal, previous, group, valid_mask, order)
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "kernel",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-libraryloader-*",
            "api-ms-win-core-processthreads-*",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-debug-*",
            "api-ms-win-core-errorhandling-*",
            "api-ms-win-core-processenvironment-*",
            "api-ms-win-crt-runtime-*",
        ],
        exports: vec![
            hle_export!(__p___argc),
            hle_export!(__p___argv),
            hle_export!(GetCommandLineA),
            hle_export!(GetCommandLineW),
            hle_export!(GetModuleHandleW),
            hle_export!(GetModuleHandleA),
            hle_export!(GetModuleHandleExW),
            hle_export!(GetModuleHandleExA),
            hle_export!(GetModuleFileNameW),
            hle_export!(GetModuleFileNameA),
            hle_export!(LoadLibraryExA),
            hle_export!(LoadLibraryExW),
            hle_export!(LoadLibraryA),
            hle_export!(LoadLibraryW),
            hle_export!(GetProcAddress),
            hle_export!(FreeLibrary),
            hle_export!(DisableThreadLibraryCalls),
            hle_export!(OutputDebugStringA),
            hle_export!(OutputDebugStringW),
            hle_export!(exit),
            hle_export!(ExitProcess),
            hle_export!(abort),
            hle_export!(terminate),
            hle_export!(_invalid_parameter_noinfo_noreturn),
            hle_export!(TerminateProcess),
            hle_export!(SetUnhandledExceptionFilter),
            hle_export!(SetThreadPriority),
            hle_export!(SetProcessPriorityBoost),
            hle_export!(SetThreadPriorityBoost),
            #[cfg(windows)]
            hle_export!(SetThreadGroupAffinity),
            #[cfg(windows)]
            hle_export!(SetThreadAffinityMask),
            #[cfg(windows)]
            hle_export!(SetThreadIdealProcessorEx),
        ],
    }
}

/// The return addresses above the caller, as `module+rva`, for logs.
#[cfg(feature = "diagnostics")]
pub(crate) fn callers() -> String {
    host::callers()
}

#[cfg(windows)]
mod host {
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{FreeLibrary, SetLastError};
    use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
    use windows_sys::Win32::System::LibraryLoader::{
        DisableThreadLibraryCalls, GetModuleFileNameA, GetModuleFileNameW, GetModuleHandleW,
        GetProcAddress, LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LOAD_LIBRARY_SEARCH_USER_DIRS, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
        GetModuleHandleExA, GetModuleHandleExW,
    };
    use windows_sys::Win32::System::Threading::{ExitProcess, TerminateProcess};

    /// Search-path flags that widen resolution beyond `System32` or conflict
    /// with `LOAD_LIBRARY_SEARCH_SYSTEM32`.
    const UNSAFE_SEARCH_FLAGS: u32 = LOAD_WITH_ALTERED_SEARCH_PATH
        | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR
        | LOAD_LIBRARY_SEARCH_APPLICATION_DIR
        | LOAD_LIBRARY_SEARCH_USER_DIRS
        | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS;

    unsafe extern "C" {
        #[link_name = "exit"]
        fn crt_exit(code: i32) -> !;
        #[link_name = "abort"]
        fn crt_abort() -> !;
    }

    // SAFETY: standard Win32 `kernel32.dll` priority-boost and thread-topology APIs.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn SetProcessPriorityBoost(process: *mut c_void, disable_priority_boost: i32) -> i32;
        fn SetThreadPriorityBoost(thread: *mut c_void, disable_priority_boost: i32) -> i32;
        fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize;
        fn SetThreadIdealProcessorEx(
            thread: *mut c_void,
            ideal: *const super::ProcessorNumber,
            previous: *mut super::ProcessorNumber,
        ) -> i32;
        #[cfg(test)]
        fn GetThreadPriorityBoost(thread: *mut c_void, disable_priority_boost: *mut i32) -> i32;
        #[cfg(test)]
        fn GetThreadIdealProcessorEx(
            thread: *mut c_void,
            ideal: *mut super::ProcessorNumber,
        ) -> i32;
    }

    // SAFETY (every function): forwarding the title's own arguments to the
    // host API of the same name.

    pub(super) fn current_process() -> *mut c_void {
        // SAFETY: returns the pseudo-handle `-1` for the calling process.
        unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() }
    }

    pub(super) fn set_process_priority_boost(process: *mut c_void, disable: i32) -> i32 {
        // SAFETY: forwards process handle and flag to Win32 `SetProcessPriorityBoost`.
        unsafe { SetProcessPriorityBoost(process, disable) }
    }

    pub(super) fn set_thread_priority_boost(thread: *mut c_void, disable: i32) -> i32 {
        // SAFETY: forwards thread handle and flag to Win32 `SetThreadPriorityBoost`.
        unsafe { SetThreadPriorityBoost(thread, disable) }
    }

    pub(super) fn set_thread_group_affinity(
        thread: *mut c_void,
        affinity: *const windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
        previous: *mut windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY,
    ) -> i32 {
        // SAFETY: forwards thread handle and `GROUP_AFFINITY` pointers to Win32 `SetThreadGroupAffinity`.
        unsafe {
            windows_sys::Win32::System::Threading::SetThreadGroupAffinity(thread, affinity, previous)
        }
    }

    pub(super) fn set_thread_affinity_mask(thread: *mut c_void, mask: usize) -> usize {
        // SAFETY: forwards thread handle and mask to Win32 `SetThreadAffinityMask`.
        unsafe { SetThreadAffinityMask(thread, mask) }
    }

    pub(super) fn set_thread_ideal_processor_ex(
        thread: *mut c_void,
        ideal: *const super::ProcessorNumber,
        previous: *mut super::ProcessorNumber,
    ) -> i32 {
        // SAFETY: forwards thread handle and `PROCESSOR_NUMBER` pointers to Win32 `SetThreadIdealProcessorEx`.
        unsafe { SetThreadIdealProcessorEx(thread, ideal, previous) }
    }

    #[cfg(test)]
    pub(super) fn get_thread_priority_boost(thread: *mut c_void, disable: *mut i32) -> i32 {
        // SAFETY: queries thread priority-boost state into caller-provided `i32`.
        unsafe { GetThreadPriorityBoost(thread, disable) }
    }

    #[cfg(test)]
    pub(super) fn get_thread_ideal_processor_ex(
        thread: *mut c_void,
        ideal: *mut super::ProcessorNumber,
    ) -> i32 {
        // SAFETY: queries thread ideal processor into caller-provided `ProcessorNumber`.
        unsafe { GetThreadIdealProcessorEx(thread, ideal) }
    }

    pub(super) fn get_module_handle_w(name: *const u16) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetModuleHandleW(name) }
    }

    pub(super) fn get_system_module_handle(dll: &str) -> *mut c_void {
        if !crate::host::is_bare_dll_name(dll) {
            set_last_error(super::ERROR_MOD_NOT_FOUND);
            return std::ptr::null_mut();
        }
        let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        // SAFETY: NUL-terminated bare DLL name.
        unsafe { GetModuleHandleW(wide.as_ptr()) }
    }

    pub(super) fn get_module_handle_ex_w(flags: u32, name: *const u16, out: *mut *mut c_void) -> i32 {
        // SAFETY: see above.
        unsafe { GetModuleHandleExW(flags, name, out.cast()) }
    }

    pub(super) fn get_module_handle_ex_a(flags: u32, name: *const u8, out: *mut *mut c_void) -> i32 {
        // SAFETY: see above.
        unsafe { GetModuleHandleExA(flags, name, out.cast()) }
    }

    pub(super) fn get_module_file_name_w(module: *mut c_void, out: *mut u16, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameW(module, out, size) }
    }

    pub(super) fn load_library_ex_w(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void {
        // SAFETY: the caller's path, NUL-terminated.
        unsafe { windows_sys::Win32::System::LibraryLoader::LoadLibraryExW(name, file, flags) }
    }

    pub(super) fn get_module_file_name_a(module: *mut c_void, out: *mut u8, size: u32) -> u32 {
        // SAFETY: see above.
        unsafe { GetModuleFileNameA(module, out, size) }
    }

    pub(super) fn set_last_error(code: u32) {
        // SAFETY: see above.
        unsafe { SetLastError(code) }
    }

    pub(super) fn load_null_library(file: *mut c_void, flags: u32) -> *mut c_void {
        // SAFETY: forwarding a null library name preserves the host's error code.
        unsafe { LoadLibraryExW(std::ptr::null(), file, flags) }
    }

    pub(super) fn load_system_library(dll: &str, file: *mut c_void, flags: u32) -> *mut c_void {
        if !crate::host::is_bare_dll_name(dll) {
            set_last_error(super::ERROR_MOD_NOT_FOUND);
            return std::ptr::null_mut();
        }
        let wide: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        let flags = (flags & !UNSAFE_SEARCH_FLAGS) | LOAD_LIBRARY_SEARCH_SYSTEM32;
        // SAFETY: NUL-terminated bare DLL name; System32 only, never the current folder or PATH.
        unsafe { LoadLibraryExW(wide.as_ptr(), file, flags) }
    }

    pub(super) fn get_proc_address(module: *mut c_void, name: *const u8) -> *mut c_void {
        // SAFETY: see above.
        unsafe { GetProcAddress(module, name) }.map_or(std::ptr::null_mut(), |f| f as *mut c_void)
    }

    pub(super) fn free_library(module: *mut c_void) -> i32 {
        // SAFETY: see above.
        unsafe { FreeLibrary(module) }
    }

    pub(super) fn disable_thread_library_calls(module: *mut c_void) -> i32 {
        match victory_loader::disable_thread_calls(module as usize) {
            Some(done) => i32::from(done),
            // SAFETY: see above.
            None => unsafe { DisableThreadLibraryCalls(module) },
        }
    }

    pub(super) fn exit(code: i32) -> ! {
        // SAFETY: see above.
        unsafe { crt_exit(code) }
    }

    pub(super) fn exit_process(code: u32) -> ! {
        // SAFETY: see above; ends this process.
        unsafe { ExitProcess(code) }
    }

    pub(super) fn abort() -> ! {
        // SAFETY: see above.
        unsafe { crt_abort() }
    }

    pub(super) fn terminate_process(process: *mut c_void, code: u32) -> i32 {
        // SAFETY: see above.
        unsafe { TerminateProcess(process, code) }
    }

    pub(super) fn set_unhandled_exception_filter(filter: extern "system" fn(*const c_void) -> i32) {
        // SAFETY: our filter takes the exception pointers as an opaque pointer.
        unsafe {
            windows_sys::Win32::System::Diagnostics::Debug::SetUnhandledExceptionFilter(
                std::mem::transmute::<
                    extern "system" fn(*const c_void) -> i32,
                    windows_sys::Win32::System::Diagnostics::Debug::LPTOP_LEVEL_EXCEPTION_FILTER,
                >(filter),
            )
        };
    }

    pub(super) fn report_unhandled(info: *const c_void) {
        // SAFETY: the system's exception pointers, passed to the filter.
        unsafe { victory_loader::report_unhandled(info.cast()) };
    }

    pub(super) fn note_title_output(line: &str) {
        victory_loader::note_title_output(line);
    }

    /// A NUL-terminated wide string in the ANSI code page (`CP_ACP`), up to
    /// its first NUL.
    pub(super) fn ansi(wide: &[u16]) -> std::ffi::CString {
        use windows_sys::Win32::Globalization::{CP_ACP, WideCharToMultiByte};
        let (null, no_default) = (std::ptr::null(), std::ptr::null_mut());
        // SAFETY: `wide` is NUL-terminated (-1 reads up to the NUL); the
        // first call only sizes, the second writes at most `len` bytes.
        let bytes = unsafe {
            let size_only = std::ptr::null_mut();
            let len =
                WideCharToMultiByte(CP_ACP, 0, wide.as_ptr(), -1, size_only, 0, null, no_default);
            let mut bytes = vec![0u8; len.max(1) as usize];
            let len = WideCharToMultiByte(
                CP_ACP,
                0,
                wide.as_ptr(),
                -1,
                bytes.as_mut_ptr(),
                bytes.len() as i32,
                null,
                no_default,
            );
            bytes.truncate(len.max(1) as usize - 1);
            bytes
        };
        std::ffi::CString::new(bytes).unwrap_or_default()
    }

    /// Our caller's callers, as `module+rva`.
    pub(super) fn callers() -> String {
        let mut frames = [std::ptr::null_mut(); 12];
        // SAFETY: fills at most `frames.len()` return addresses.
        let n = unsafe {
            RtlCaptureStackBackTrace(
                2,
                frames.len() as u32,
                frames.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        let names: Vec<_> = frames[..usize::from(n)]
            .iter()
            .map(|&f| victory_loader::locate(f as usize))
            .collect();
        names.join(" < ")
    }
}

#[cfg(not(windows))]
mod host {
    use std::ffi::c_void;

    pub(super) fn current_process() -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn set_process_priority_boost(_: *mut c_void, _: i32) -> i32 {
        1
    }

    pub(super) fn set_thread_priority_boost(_: *mut c_void, _: i32) -> i32 {
        1
    }

    pub(super) fn get_module_handle_w(_: *const u16) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn get_module_handle_ex_w(_: u32, _: *const u16, _: *mut *mut c_void) -> i32 {
        0
    }

    pub(super) fn get_module_handle_ex_a(_: u32, _: *const u8, _: *mut *mut c_void) -> i32 {
        0
    }

    pub(super) fn get_system_module_handle(_: &str) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn get_module_file_name_w(_: *mut c_void, _: *mut u16, _: u32) -> u32 {
        0
    }

    pub(super) fn load_library_ex_w(_: *const u16, _: *mut c_void, _: u32) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn get_module_file_name_a(_: *mut c_void, _: *mut u8, _: u32) -> u32 {
        0
    }

    pub(super) fn set_last_error(_: u32) {}

    pub(super) fn load_null_library(_: *mut c_void, _: u32) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn load_system_library(_: &str, _: *mut c_void, _: u32) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn get_proc_address(_: *mut c_void, _: *const u8) -> *mut c_void {
        std::ptr::null_mut()
    }

    pub(super) fn free_library(_: *mut c_void) -> i32 {
        0
    }

    pub(super) fn disable_thread_library_calls(_: *mut c_void) -> i32 {
        0
    }

    pub(super) fn exit(code: i32) -> ! {
        std::process::exit(code)
    }

    pub(super) fn exit_process(code: u32) -> ! {
        std::process::exit(code as i32)
    }

    pub(super) fn abort() -> ! {
        std::process::abort()
    }

    pub(super) fn terminate_process(_: *mut c_void, code: u32) -> i32 {
        std::process::exit(code as i32)
    }

    pub(super) fn set_unhandled_exception_filter(_: extern "system" fn(*const c_void) -> i32) {}

    pub(super) fn report_unhandled(_: *const c_void) {}

    pub(super) fn note_title_output(_: &str) {}

    /// UTF-8, up to the first NUL.
    pub(super) fn ansi(wide: &[u16]) -> std::ffi::CString {
        let len = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        std::ffi::CString::new(String::from_utf16_lossy(&wide[..len])).unwrap_or_default()
    }

    pub(super) fn callers() -> String {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a Core Ultra 7 265K (fast cores 0, 1, 6-9, 18, 19) the title's
    /// processors 0-7 become the eight fast cores and its 13 a slow one;
    /// where all cores are alike nothing moves.
    #[test]
    fn the_titles_low_processors_are_the_fast_cores() {
        let fast = [0u8, 1, 6, 7, 8, 9, 18, 19];
        let cores: Vec<(u8, u8)> = (0..20u8)
            .map(|p| (p, u8::from(fast.contains(&p))))
            .collect();
        let order = order_fast_first(&cores);
        assert_eq!(
            order,
            [
                0, 1, 6, 7, 8, 9, 18, 19, 2, 3, 4, 5, 10, 11, 12, 13, 14, 15, 16, 17
            ]
        );
        assert_eq!(remap_mask(0xFF, &order), 0b1100_0000_0011_1100_0011);
        assert_eq!(remap_mask(1 << 13, &order), 1 << 11);
        assert_eq!(remap_mask(0xF_FFFF, &order), 0xF_FFFF);
        let alike: Vec<(u8, u8)> = (0..16u8).map(|p| (p, 0)).collect();
        let order = order_fast_first(&alike);
        for mask in [0x1, 0xFF, 0x1F00, 0x2000, 0xFFFF] {
            assert_eq!(remap_mask(mask, &order), mask);
        }
        // Past the host's processors a bit stays where it is.
        assert_eq!(remap_mask(1 << 40, &order), 1 << 40);
    }

    /// A title image the host loader never saw is found by an address in it.
    #[cfg(windows)]
    #[test]
    fn module_handle_ex_finds_title_images_by_address() {
        // Just the headers the lookup reads: `e_lfanew` and `SizeOfImage`.
        let mut image = vec![0u8; 0x2000];
        image[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        image[0xd0..0xd4].copy_from_slice(&0x2000u32.to_le_bytes());
        let base = image.as_ptr() as usize;
        runtime::set_image_path(base, std::path::Path::new("fake_title.dll"));
        let mut out = std::ptr::null_mut();
        let inside = (base + 0x1234) as *const u16;
        assert_eq!(GetModuleHandleExW(FROM_ADDRESS | 2, inside, &mut out), 1);
        assert_eq!(out as usize, base);
        out = std::ptr::null_mut();
        assert_eq!(GetModuleHandleExA(0, c"fake_title.dll".as_ptr().cast(), &mut out), 1);
        assert_eq!(out as usize, base, "by name");
        let past = (base + 0x2000) as *const u8;
        // Past the image: the host's answer (no module there).
        assert_eq!(GetModuleHandleExA(FROM_ADDRESS, past, &mut out), 0);
        runtime::forget_image(base);
    }

    /// The title's idle and lowest threads run below normal; the others as
    /// it sets them.
    #[test]
    fn no_title_thread_waits_for_idle_processors() {
        let given: Vec<i32> = [-15, -2, -1, 0, 1, 2, 15]
            .into_iter()
            .map(|p| title_priority(p, true, false))
            .collect();
        assert_eq!(given, [-1, -1, -1, 0, 1, 2, 15]);
        use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadPriority};
        std::thread::spawn(|| {
            // SAFETY: plain calls on this thread.
            let thread = unsafe { GetCurrentThread() };
            assert_eq!(SetThreadPriority(thread, -15), 1);
            // SAFETY: as above.
            assert_eq!(unsafe { GetThreadPriority(thread) }, -1);
        })
        .join()
        .unwrap();
    }

    /// Idle, lowest, normal, highest and time critical asks under each
    /// setting of `VICTORY_TITLE_PRIORITIES` and `VICTORY_STARTUP_PRIORITIES`
    /// (during and after its seconds): no title thread above normal while
    /// the startup switch is on.
    #[test]
    fn startup_priorities_raise_then_give_back_and_never_pass_normal() {
        use std::time::Duration;
        let asks = [-15, -2, 0, 2, 15];
        let window = Some(Duration::from_secs(220));
        let given = |as_set, startup, elapsed: u64| -> Vec<i32> {
            let (raise, cap) = priority_rules(as_set, startup, Duration::from_secs(elapsed));
            asks.iter()
                .map(|&p| title_priority(p, raise, cap))
                .collect()
        };
        // Neither switch: raised, the rest as asked.
        assert_eq!(given(false, None, 10), [-1, -1, 0, 2, 15]);
        // VICTORY_TITLE_PRIORITIES=0: as asked.
        assert_eq!(given(true, None, 10), [-15, -2, 0, 2, 15]);
        // With the startup switch, during its seconds and after.
        assert_eq!(given(true, window, 10), [-1, -1, 0, 0, 0]);
        assert_eq!(given(true, window, 300), [-15, -2, 0, 0, 0]);
        assert_eq!(given(false, window, 10), [-1, -1, 0, 0, 0]);
        assert_eq!(given(false, window, 300), [-1, -1, 0, 0, 0]);
    }

    #[test]
    fn w4_priority_caps_time_critical_and_restores_zero_to_one_to_zero() {
        let asks = [-15, -2, -1, 0, 1, 2, 15];
        // Under `VICTORY_TITLE_PRIORITY_MAX=0` (benchmark harness config):
        let base_capped: Vec<i32> = asks
            .iter()
            .map(|&p| held_at(title_priority(p, true, false), Some(0)))
            .collect();
        assert_eq!(base_capped, [-1, -1, -1, 0, 0, 0, 15]);
        let relief_on: Vec<i32> = asks
            .iter()
            .zip(&base_capped)
            .map(|(&a, &b)| w4_effective_priority(a, b, true))
            .collect();
        assert_eq!(relief_on, [-1, -1, -1, 0, 0, 0, 1]);
        let restored: Vec<i32> = asks
            .iter()
            .zip(&base_capped)
            .map(|(&a, &b)| w4_effective_priority(a, b, false))
            .collect();
        assert_eq!(restored, base_capped);

        // Standalone config (`VICTORY_TITLE_PRIORITY_MAX` unset): `HIGHEST` (2) -> 0, `TIME_CRITICAL` (15) -> 1.
        let base_open: Vec<i32> = asks
            .iter()
            .map(|&p| held_at(title_priority(p, true, false), None))
            .collect();
        assert_eq!(base_open, [-1, -1, -1, 0, 1, 2, 15]);
        let open_on: Vec<i32> = asks
            .iter()
            .zip(&base_open)
            .map(|(&a, &b)| w4_effective_priority(a, b, true))
            .collect();
        assert_eq!(open_on, [-1, -1, -1, 0, 1, 0, 1]);
    }

    #[test]
    fn w4_six_core_twelve_thread_masks_avoid_submit_core() {
        // 6C/12T host (`0x0FFF`, LP 0..11) with Core 5 (`0x0C00`, LP 10..11) reserved for `victory-submit`:
        // `allowed_mask = 0x03FF` (Cores 0..4 = LP 0..9).
        let host_6c12t = 0x0FFFusize;
        let allowed_no_submit = 0x03FFusize;
        let submit_core = 0x0C00usize;
        assert_eq!(upper_pool_mask(allowed_no_submit), 0x03F0); // Cores 2..4 (LP 4..9)

        // Scheduler 0 (`0x00FF`, LP 0..7) already fits inside Cores 0..3 -> unchanged.
        assert_eq!(steer_guest_mask(0x00FF, host_6c12t, allowed_no_submit), 0x00FF);

        // Subrender (`0x1F00`, LP 8..12), Scheduler 3 `audMixer` (`0x2000`, LP 13), and
        // 3x Audio (`0x3F00`, LP 8..13) steer onto Cores 2..4 (`0x03F0`), clear of Core 5.
        for xbox_cluster1 in [0x1F00usize, 0x2000, 0x3F00, submit_core] {
            let steered = steer_guest_mask(xbox_cluster1, host_6c12t, allowed_no_submit);
            assert_eq!(steered, 0x03F0, "mask {xbox_cluster1:#x}");
            assert_eq!(steered & submit_core, 0);
            assert_eq!(steered & !host_6c12t, 0);
        }

        // All-core asks clamp to all non-submit cores (`0x03FF`).
        assert_eq!(steer_guest_mask(0x0FFF, host_6c12t, allowed_no_submit), 0x03FF);
        assert_eq!(steer_guest_mask(0xFFFF, host_6c12t, allowed_no_submit), 0x03FF);

        // Uncarved 6C/12T (`allowed == host == 0x0FFF`): Xbox bits 12..13 still fold into valid LP 6..11.
        assert_eq!(steer_guest_mask(0x2000, host_6c12t, host_6c12t), 0x0FC0);
        assert_eq!(steer_guest_mask(0x3F00, host_6c12t, host_6c12t), 0x0FC0);

        // Default-OFF gate: zero handle duplication or tracking unless `=1` or named in `VICTORY_AB`.
        assert!(!w4_sched_can_activate_from(None, false));
        assert!(!w4_sched_can_activate_from(Some(std::ffi::OsStr::new("0")), false));
        assert!(w4_sched_can_activate_from(Some(std::ffi::OsStr::new("1")), false));
        assert!(w4_sched_can_activate_from(None, true));
    }

    #[cfg(windows)]
    #[test]
    fn w4_guest_thread_restores_priority_and_affinity_zero_to_one_to_zero() {
        use std::sync::atomic::Ordering::Release;
        use std::sync::{Arc, Barrier, mpsc};
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, GetThreadGroupAffinity, GetThreadPriority,
            THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_TIME_CRITICAL,
        };
        struct TrackGuard;
        impl Drop for TrackGuard {
            fn drop(&mut self) {
                W4_TEST_TRACK.store(false, Release);
            }
        }
        W4_TEST_TRACK.store(true, Release);
        let _track_guard = TrackGuard;

        let (tx, rx) = mpsc::channel();
        let done = Arc::new(Barrier::new(2));
        let d2 = done.clone();
        let guest = std::thread::spawn(move || {
            // SAFETY: current thread pseudo-handle.
            let me = unsafe { GetCurrentThread() };
            assert_eq!(SetThreadPriority(me, THREAD_PRIORITY_TIME_CRITICAL), 1);
            // Ask for Xbox CPU 13 (`0x2000`), matching `tid#18724` (`audControllerThread` / `Scheduler 3`).
            let ask = GROUP_AFFINITY {
                Mask: 0x2000,
                Group: 0,
                Reserved: [0; 3],
            };
            let _ = SetThreadGroupAffinity(me, &ask, std::ptr::null_mut());
            let mut base_aff = GROUP_AFFINITY::default();
            // SAFETY: queries current affinity on this thread.
            assert_ne!(unsafe { GetThreadGroupAffinity(me, &mut base_aff) }, 0);
            let dup = duplicate_guest_thread(me).unwrap();
            tx.send((dup, base_aff)).unwrap();
            d2.wait();
        });
        let (dup, base_aff) = rx.recv().unwrap();

        // Phase 0 -> 1 (`VICTORY_W4_SCHED_RELIEF=1`): `TIME_CRITICAL` (15) capped to `ABOVE_NORMAL` (1).
        reconcile_w4_sched_relief(true);
        // SAFETY: queries priority and affinity on our duplicated live thread handle.
        assert_eq!(unsafe { GetThreadPriority(dup as _) }, THREAD_PRIORITY_ABOVE_NORMAL);
        let mut on_aff = GROUP_AFFINITY::default();
        assert_ne!(unsafe { GetThreadGroupAffinity(dup as _, &mut on_aff) }, 0);
        assert_ne!(on_aff.Mask & host_group0_mask(), 0);

        // Phase 1 -> 0 (`VICTORY_W4_SCHED_RELIEF=0`): restores `TIME_CRITICAL` (15) and baseline affinity.
        reconcile_w4_sched_relief(false);
        // SAFETY: queries restored priority and affinity on our duplicated live thread handle.
        assert_eq!(unsafe { GetThreadPriority(dup as _) }, THREAD_PRIORITY_TIME_CRITICAL);
        let mut off_aff = GROUP_AFFINITY::default();
        assert_ne!(unsafe { GetThreadGroupAffinity(dup as _, &mut off_aff) }, 0);
        assert_eq!(off_aff.Mask, base_aff.Mask);

        done.wait();
        guest.join().unwrap();
        // SAFETY: closes the test's duplicate handle and prunes exited guest thread from `GUEST_THREADS`.
        unsafe { CloseHandle(dup as _) };
        reconcile_w4_sched_relief(false);
    }

    #[test]
    fn title_images_report_their_original_path() {
        let base = 0x7000_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        let mut buf = [0xFFFFu16; 32];
        let n = GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32);
        assert_eq!(
            String::from_utf16_lossy(&buf[..n as usize]),
            r"C:\title\game.exe"
        );
        assert_eq!(buf[n as usize], 0);

        // Too small: truncated, NUL-terminated, the buffer size returned.
        let mut small = [0u8; 4];
        assert_eq!(GetModuleFileNameA(module, small.as_mut_ptr(), 4), 4);
        assert_eq!(&small, &[b'C', b':', b'\\', 0]);
    }

    /// A name that fits clears the last error, as the host does: titles tell
    /// a truncated name from a whole one by it.
    #[cfg(windows)]
    #[test]
    fn a_module_name_that_fits_clears_the_last_error() {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
        // SAFETY: this thread's last error.
        let last_error = || unsafe { GetLastError() };
        // SAFETY: sets this thread's last error.
        let stale = || unsafe { SetLastError(ERROR_INSUFFICIENT_BUFFER) };
        let base = 0x7200_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        let (mut wide, mut narrow) = ([0u16; 512], [0u8; 512]);
        stale();
        assert_eq!(GetModuleFileNameW(module, wide.as_mut_ptr(), 512), 17);
        assert_eq!(last_error(), 0, "a title image, wide");
        stale();
        assert_eq!(GetModuleFileNameA(module, narrow.as_mut_ptr(), 512), 17);
        assert_eq!(last_error(), 0, "a title image, narrow");
        // An exact fit is whole too (17 characters and the NUL).
        stale();
        assert_eq!(GetModuleFileNameA(module, narrow.as_mut_ptr(), 18), 17);
        assert_eq!(last_error(), 0);
        assert_eq!(GetModuleFileNameA(module, narrow.as_mut_ptr(), 17), 17);
        assert_eq!(last_error(), ERROR_INSUFFICIENT_BUFFER);
    }

    /// The title's arguments come right after the program, and the list ends
    /// in a null pointer; without any there is only the program.
    #[test]
    fn the_title_gets_its_own_arguments() {
        let read = |made: &TitleArgv| {
            // SAFETY: made above, kept for the whole run.
            unsafe {
                let (count, list) = (*made.count.get() as usize, *made.list.get());
                assert!((*list.add(count)).is_null());
                (0..count)
                    .map(|i| CStr::from_ptr(*list.add(i)).to_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            }
        };
        let some = title_argv("victory.exe", &["-skipToIIS".into(), "-x=1".into()]);
        assert_eq!(read(&some), ["victory.exe", "-skipToIIS", "-x=1"]);
        assert_eq!(read(&title_argv("victory.exe", &[])), ["victory.exe"]);
        // What the title is given: the same list every time.
        assert_eq!(__p___argc(), __p___argc());
        // SAFETY: as above.
        unsafe { assert_eq!((*__p___argc(), (**__p___argv()).is_null()), (1, false)) };
    }

    fn w(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// The command line reads back, as the host splits one, to the same
    /// list as the title's argv, and has none of our own options.
    #[cfg(windows)]
    #[test]
    fn the_command_line_reads_back_as_the_title_arguments() {
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;
        let split = |line: &[u16]| -> Vec<String> {
            let mut count = 0;
            // SAFETY: a NUL-terminated line; the list is freed below.
            unsafe {
                let list = CommandLineToArgvW(line.as_ptr(), &mut count);
                assert!(!list.is_null());
                let args = (0..count as usize).map(|i| wide(*list.add(i))).collect();
                windows_sys::Win32::Foundation::LocalFree(list.cast());
                args
            }
        };
        let program = r"C:\Program Files\victory\victory.exe";
        #[rustfmt::skip]
        let args: Vec<String> = [
            "-skipToIIS", "", "a b", "say \"hi\"", r"C:\dir\", r"C:\dir with space\",
            r"back\\slash", r#"x\"y"#, "tab\there", r"trailing\\",
        ]
        .map(String::from)
        .into();
        let line = command_line(program, &args);
        let mut expected = vec![program.to_owned()];
        expected.extend(args.iter().cloned());
        assert_eq!(split(&w(&line)), expected, "{line}");
        assert_eq!(command_line("victory.exe", &[]), "victory.exe");

        // What the title is given: the same pointer every time, the same
        // list as argv, and nothing of ours.
        assert_eq!(GetCommandLineA(), GetCommandLineA());
        assert_eq!(GetCommandLineW(), GetCommandLineW());
        // SAFETY: NUL-terminated, kept for the whole run.
        let (narrow, wide_line) = unsafe { (CStr::from_ptr(GetCommandLineA()), GetCommandLineW()) };
        let given = split(&w(&wide(wide_line)));
        assert_eq!(split(&w(narrow.to_str().unwrap())), given);
        // SAFETY: as in `the_title_gets_its_own_arguments`.
        let argv: Vec<String> = unsafe {
            let list = *__p___argv();
            (0..*__p___argc() as usize)
                .map(|i| CStr::from_ptr(*list.add(i)).to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(given, argv);
        for ours in ["play", "--res", "--dlss", "--fps"] {
            assert!(!given[1..].iter().any(|a| a == ours), "{ours} in {given:?}");
        }
        let dll = "api-ms-win-core-processenvironment-l1-1-0.dll";
        assert_eq!(
            crate::registry::lookup(dll, "GetCommandLineA"),
            Some(GetCommandLineA as *const () as usize)
        );
    }

    /// The narrow command line is in the ANSI code page, as the host
    /// encodes it, and reads back to the wide one where the code page has
    /// every character; ASCII is unchanged, and a NUL ends the line.
    #[cfg(windows)]
    #[test]
    fn the_narrow_command_line_is_in_the_ansi_code_page() {
        use windows_sys::Win32::Globalization::{
            CP_ACP, GetACP, MultiByteToWideChar, WideCharToMultiByte,
        };
        let line = command_line(r"C:\victory.exe", &["-name=Zoë".into(), "日本".into()]);
        let wide = w(&line);
        let narrow = host::ansi(&wide);
        let (mut expected, mut defaulted) = (vec![0u8; 256], 0);
        let null = std::ptr::null();
        // SAFETY: a NUL-terminated line into a buffer of 256 bytes.
        let len = unsafe {
            let out = expected.as_mut_ptr();
            WideCharToMultiByte(CP_ACP, 0, wide.as_ptr(), -1, out, 256, null, &mut defaulted)
        };
        assert!(len > 0);
        expected.truncate(len as usize - 1);
        assert_eq!(narrow.as_bytes(), expected, "as the host encodes it");
        // SAFETY: reads the process's code page.
        if unsafe { GetACP() } != 65001 {
            assert_ne!(narrow.as_bytes(), line.as_bytes(), "not UTF-8");
        }
        if defaulted == 0 {
            let mut back = vec![0u16; 256];
            // SAFETY: a NUL-terminated string into a buffer of 256 units.
            let len = unsafe {
                let out = back.as_mut_ptr();
                MultiByteToWideChar(CP_ACP, 0, narrow.as_ptr().cast(), -1, out, 256)
            };
            assert_eq!(&back[..len as usize], wide, "round trip");
        }
        let ascii = r#"C:\victory.exe -skipToIIS "a b""#;
        assert_eq!(host::ansi(&w(ascii)).as_bytes(), ascii.as_bytes());
        assert_eq!(host::ansi(&w("a\0b")).as_bytes(), b"a");
    }

    #[cfg(windows)]
    #[test]
    fn host_lookups_by_name_get_our_overrides() {
        let kernel32 = GetModuleHandleW(w("kernel32.dll").as_ptr());
        assert!(!kernel32.is_null());
        let ours = crate::registry::lookup("kernel32.dll", "CreateFileW").unwrap();
        assert_eq!(
            GetProcAddress(kernel32, c"CreateFileW".as_ptr().cast()) as usize,
            ours
        );
        // A plain name stays the host's.
        let host = host::get_proc_address(kernel32, c"GetTickCount".as_ptr().cast());
        assert!(!host.is_null());
        assert_eq!(
            GetProcAddress(kernel32, c"GetTickCount".as_ptr().cast()),
            host
        );
        // Host DLLs outside the host policy do not exist for the title.
        assert!(LoadLibraryW(w("wininet.dll").as_ptr()).is_null());
        assert!(LoadLibraryA(c"C:\\Windows\\System32\\urlmon".as_ptr().cast()).is_null());
        assert!(GetModuleHandleW(w("WININET.DLL").as_ptr()).is_null());
        assert_eq!(
            // SAFETY: reads this thread's last error.
            unsafe { windows_sys::Win32::Foundation::GetLastError() },
            ERROR_MOD_NOT_FOUND
        );
        assert!(!LoadLibraryW(w("kernel32").as_ptr()).is_null());
        // By ordinal too (ws2_32 #4 is `connect`).
        let ws2 = LoadLibraryW(w("ws2_32.dll").as_ptr());
        assert_eq!(
            GetProcAddress(ws2, 4 as *const u8) as usize,
            crate::registry::lookup("ws2_32.dll", "connect").unwrap()
        );
        // Explicit System32 paths for allow-listed DLLs stay allowed.
        let sys32 = system32_dir().expect("System32 resolved from kernel32.dll");
        let sys_kernel32 = format!(r"{sys32}\kernel32.dll");
        assert_eq!(LoadLibraryW(w(&sys_kernel32).as_ptr()), kernel32);
        let verbatim_kernel32 = format!(r"\\?\{sys_kernel32}");
        assert_eq!(GetModuleHandleW(w(&verbatim_kernel32).as_ptr()), kernel32);
        // Datafile loads of allow-listed System32 DLLs still work with forced System32 search.
        let as_data = LoadLibraryExW(w("kernel32.dll").as_ptr(), std::ptr::null_mut(), 0x2);
        assert!(!as_data.is_null());
        assert_eq!(FreeLibrary(as_data), 1);
    }

    #[cfg(windows)]
    #[test]
    fn load_library_refuses_paths_outside_system32() {
        let dir = tempfile::tempdir().unwrap();
        let planted_wildcard = dir.path().join("vcruntime140_hijack.dll");
        let planted_exact = dir.path().join("dbghelp.dll");
        std::fs::copy(r"C:\Windows\System32\version.dll", &planted_wildcard).unwrap();
        std::fs::copy(r"C:\Windows\System32\version.dll", &planted_exact).unwrap();

        let sys32 = system32_dir().expect("System32 resolved from kernel32.dll");
        let bad_paths = [
            planted_wildcard.to_string_lossy().into_owned(),
            planted_exact.to_string_lossy().into_owned(),
            r"\\127.0.0.1\share\cabinet.dll".to_owned(),
            r"//127.0.0.1/share/cabinet.dll".to_owned(),
            r"vcruntime140\..\ws2_32.dll".to_owned(),
            r"vcruntime140/../wininet.dll".to_owned(),
            r".\dbghelp.dll".to_owned(),
            r"C:dbghelp.dll".to_owned(),
            format!(r"{sys32}\..\System32\kernel32.dll"),
            format!(r"{sys32}\kernel32.dll:stream"),
        ];
        for path in &bad_paths {
            assert!(
                LoadLibraryW(w(path).as_ptr()).is_null(),
                "LoadLibraryW should refuse {path}"
            );
            assert_eq!(
                // SAFETY: reads this thread's last error.
                unsafe { windows_sys::Win32::Foundation::GetLastError() },
                ERROR_MOD_NOT_FOUND,
                "{path}"
            );
            let narrow = std::ffi::CString::new(path.as_str()).unwrap();
            assert!(
                LoadLibraryA(narrow.as_ptr().cast()).is_null(),
                "LoadLibraryA should refuse {path}"
            );
            assert!(
                GetModuleHandleW(w(path).as_ptr()).is_null(),
                "GetModuleHandleW should refuse {path}"
            );
        }
    }

    /// Overrides served under an API set are found through the host DLL
    /// the API set loads as: the window ones in user32, the registry ones
    /// in kernelbase. `user32.dll` itself stays refused.
    #[cfg(windows)]
    #[test]
    fn host_lookups_by_name_get_overrides_served_under_api_sets() {
        use windows_sys::Win32::System::LibraryLoader::LoadLibraryW as HostLoadLibraryW;
        let lookup = |dll, name| crate::registry::lookup(dll, name).unwrap();
        let window_set = "ext-ms-win-rtcore-ntuser-window-l1-1-0.dll";
        let window = lookup(window_set, "CreateWindowExW");
        let registry = lookup("api-ms-win-core-registry-l1-1-0.dll", "RegOpenKeyExW");
        // SAFETY: loads a system DLL.
        let user32 = unsafe { HostLoadLibraryW(w("user32.dll").as_ptr()) };
        assert!(!user32.is_null());
        let proc = |module, name: &CStr| GetProcAddress(module, name.as_ptr().cast()) as usize;
        assert_eq!(proc(user32, c"CreateWindowExW"), window);
        // What a title gets when it loads the API sets by name.
        let api_set = LoadLibraryW(w(window_set).as_ptr());
        assert_eq!(api_set, user32);
        let kernelbase = LoadLibraryW(w("api-ms-win-core-registry-l1-1-0.dll").as_ptr());
        assert_eq!(kernelbase, GetModuleHandleW(w("kernelbase.dll").as_ptr()));
        assert_eq!(proc(kernelbase, c"RegOpenKeyExW"), registry);
        let advapi32 = LoadLibraryW(w("advapi32.dll").as_ptr());
        assert_eq!(proc(advapi32, c"RegOpenKeyExW"), registry);
        // Names we do not override stay the host's.
        let host = host::get_proc_address(user32, c"GetSystemMetrics".as_ptr().cast());
        assert!(!host.is_null());
        assert_eq!(proc(user32, c"GetSystemMetrics"), host as usize);
        // Refused by name.
        assert!(LoadLibraryW(w("user32.dll").as_ptr()).is_null());
    }

    #[test]
    fn title_dlls_and_pseudo_modules_are_found_by_name() {
        let base = 0x7100_0000_0000usize;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\Mapped.dll"));
        runtime::set_title_dll_loader(Box::new(|file| match file {
            "late.dll" => Ok(Some(0x7200_0000_0000)),
            "broken.dll" => Err("bad image".into()),
            _ => Ok(None),
        }));
        let mapped = base as *mut c_void;
        assert_eq!(GetModuleHandleW(w("MAPPED").as_ptr()), mapped);
        assert_eq!(GetModuleHandleA(c"sub\\mapped.dll".as_ptr().cast()), mapped);
        assert_eq!(LoadLibraryW(w("mapped.dll").as_ptr()), mapped);
        assert_eq!(FreeLibrary(mapped), 1, "title images stay loaded");

        // Not mapped yet: `LoadLibrary` maps it, `GetModuleHandle` does not.
        assert!(GetModuleHandleW(w("late.dll").as_ptr()).is_null());
        assert_eq!(
            LoadLibraryA(c"late".as_ptr().cast()) as usize,
            0x7200_0000_0000
        );
        assert!(LoadLibraryA(c"broken.dll".as_ptr().cast()).is_null());
        // As data it runs no code, so it is not mapped by us (no title
        // folder here, so nothing is loaded).
        let data = LoadLibraryExW(w("late.dll").as_ptr(), std::ptr::null_mut(), 0x2);
        assert_ne!(data as usize, 0x7200_0000_0000);

        let runtime = LoadLibraryA(c"xgameruntime.dll".as_ptr().cast());
        assert!(!runtime.is_null());
        assert_eq!(GetModuleHandleW(w("XGameRuntime.dll").as_ptr()), runtime);
    }

    /// A probe of one of the title's DLLs that is not mapped yet fails as
    /// the host's would (`NULL`, `ERROR_MOD_NOT_FOUND`) without being taken
    /// for a refused host DLL; host DLLs outside the policy still are.
    #[cfg(windows)]
    #[test]
    fn a_title_dll_not_loaded_yet_is_not_refused() {
        use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
        let folder = tempfile::tempdir().unwrap();
        let name = "amd_fidelityfx_upscaler_xbox.dll";
        std::fs::write(folder.path().join(name), b"").unwrap();
        std::fs::create_dir(folder.path().join("folder.dll")).unwrap();
        let dir = Some(folder.path());
        assert_eq!(resolve(name, Ask::Probe, dir), Found::NotLoaded);
        let upper = dll_file("AMD_FidelityFX_Upscaler_Xbox");
        assert_eq!(resolve(&upper, Ask::Probe, dir), Found::NotLoaded);
        let refused = |file, dir| resolve(file, Ask::Probe, dir) == Found::Refused;
        assert!(refused("folder.dll", dir), "a folder");
        assert!(refused(name, None), "no title yet");
        assert_eq!(resolve("wininet.dll", Ask::Probe, dir), Found::Refused);
        // A load the title DLL loader turned down stays refused.
        assert_eq!(resolve(name, Ask::Load, dir), Found::Refused);

        // SAFETY: this thread's last error.
        unsafe { SetLastError(0) };
        assert!(matches!(answer(name, Found::NotLoaded), ModuleLookup::Resolved(p) if p.is_null()));
        // SAFETY: as above.
        assert_eq!(unsafe { GetLastError() }, ERROR_MOD_NOT_FOUND);
        assert!(!REFUSED.lock().unwrap().iter().any(|f| f == name));
        assert!(matches!(answer("kernel32.dll", Found::Host), ModuleLookup::Host(_)));
    }

    /// A load as data or resources of one of the title's DLLs that is not
    /// mapped goes to the host, from the title's folder, with the title's
    /// flags; a load that runs code and a probe do not.
    #[cfg(windows)]
    #[test]
    fn title_dlls_load_as_data_from_the_title_folder() {
        use windows_sys::Win32::Foundation::FreeLibrary as HostFreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::FindResourceW;
        let folder = tempfile::tempdir().unwrap();
        // Any DLL with resources stands in for the title's.
        let system = std::env::var_os("SystemRoot").unwrap();
        let source = std::path::Path::new(&system).join(r"System32\version.dll");
        let name = "title_resources.dll";
        std::fs::copy(source, folder.path().join(name)).unwrap();
        let dir = Some(folder.path());
        let path = folder.path().join(name);
        for flags in [0x2, 0x20, 0x40, 0x22] {
            let found = resolve(name, Ask::library(flags), dir);
            assert_eq!(found, Found::DataFile(path.clone(), flags));
        }
        // LOAD_WITH_ALTERED_SEARCH_PATH runs code.
        assert_eq!(Ask::library(0x8), Ask::Load);
        assert_eq!(resolve(name, Ask::Load, dir), Found::Refused);
        assert_eq!(resolve(name, Ask::Probe, dir), Found::NotLoaded);
        assert_eq!(resolve("wininet.dll", Ask::Data(0x2), dir), Found::Refused);

        // The host loads the file as an image resource: its version
        // resource (RT_VERSION 16, id 1) is there.
        let found = resolve(name, Ask::library(0x20), dir);
        let ModuleLookup::Resolved(module) = answer(name, found) else { panic!("a data file is loaded") };
        assert!(!module.is_null());
        // `MAKEINTRESOURCE`: an integer resource name.
        let id = |n: usize| std::ptr::without_provenance::<u16>(n);
        // SAFETY: a module the host loaded; integer resource names.
        unsafe {
            assert!(!FindResourceW(module, id(1), id(16)).is_null());
            assert_ne!(HostFreeLibrary(module), 0);
        }
    }

    /// No buffer: nothing written, the error says it was too small.
    #[test]
    fn a_title_image_name_into_no_buffer() {
        let base = 0x7300_0000_0000;
        runtime::set_image_path(base, std::path::Path::new(r"C:\title\game.exe"));
        let module = base as *mut c_void;
        assert_eq!(GetModuleFileNameW(module, std::ptr::null_mut(), 0), 0);
        assert_eq!(GetModuleFileNameA(module, std::ptr::null_mut(), 0), 0);
        #[cfg(windows)]
        {
            // SAFETY: reads this thread's last error.
            let last = unsafe { windows_sys::Win32::Foundation::GetLastError() };
            assert_eq!(last, ERROR_INSUFFICIENT_BUFFER);
        }
    }

    #[test]
    fn pc_topology_remap_scales_6c12t_8c16t_12c24t_16c32t_and_never_fails() {
        // Default-OFF gate (`0` or unset = off; `1` = on).
        assert!(!pc_topology_remap_from(None));
        assert!(!pc_topology_remap_from(Some(std::ffi::OsStr::new("0"))));
        assert!(pc_topology_remap_from(Some(std::ffi::OsStr::new("1"))));
        assert!(pc_topology_remap_from(Some(std::ffi::OsStr::new(" 1 "))));

        // 1) 6C/12T (`0x0FFF`, e.g. Ryzen 5 5600X):
        //    Cluster 0 (`0x00FF`) -> `0x003F` (LPs 0..5),
        //    Cluster 1 (`0x3F00`) & Subrender (`0x1F00`) -> `0x0FC0` (LPs 6..11),
        //    single-LP `1 << 12` / `1 << 13` -> valid upper LPs `10` / `11` (`0x0400` / `0x0800`).
        let m_6c12t = 0x0FFFusize;
        assert_eq!(remap_xbox_topology_mask(0x00FF, m_6c12t, None), 0x003F);
        assert_eq!(remap_xbox_topology_mask(0x3F00, m_6c12t, None), 0x0FC0);
        assert_eq!(remap_xbox_topology_mask(0x1F00, m_6c12t, None), 0x0FC0);
        assert_eq!(remap_xbox_topology_mask(1 << 12, m_6c12t, None), 1 << 10);
        assert_eq!(remap_xbox_topology_mask(1 << 13, m_6c12t, None), 1 << 11);
        assert_eq!(remap_xbox_topology_mask(0x3FFF, m_6c12t, None), m_6c12t);
        assert_eq!(remap_xbox_topology_mask(0xFFFF_FFFF, m_6c12t, None), m_6c12t);
        for idx in 0..32u8 {
            let single = remap_xbox_topology_mask(1usize << idx, m_6c12t, None);
            assert_ne!(single & m_6c12t, 0, "idx {idx}");
            assert_eq!(single & !m_6c12t, 0, "idx {idx}");
            assert_eq!(single.count_ones(), 1, "idx {idx}");
            let ideal = remap_xbox_ideal_processor(idx, m_6c12t, None);
            assert!((1usize << ideal) & m_6c12t != 0, "ideal {idx} -> {ideal}");
        }

        // 2) 8C/16T (`0xFFFF`):
        //    Cluster 0 (`0x00FF`) -> `0x00FF` (LPs 0..7),
        //    Cluster 1 (`0x3F00`) & Subrender (`0x1F00`) -> `0xFF00` (LPs 8..15, unlocking LPs 14..15!).
        let m_8c16t = 0xFFFFusize;
        assert_eq!(remap_xbox_topology_mask(0x00FF, m_8c16t, None), 0x00FF);
        assert_eq!(remap_xbox_topology_mask(0x3F00, m_8c16t, None), 0xFF00);
        assert_eq!(remap_xbox_topology_mask(0x1F00, m_8c16t, None), 0xFF00);
        assert_eq!(remap_xbox_topology_mask(1 << 13, m_8c16t, None), 1 << 13);
        assert_eq!(remap_xbox_topology_mask(1 << 16, m_8c16t, None), 1 << 8);
        assert_eq!(remap_xbox_topology_mask(0x3FFF, m_8c16t, None), m_8c16t);
        assert_eq!(remap_xbox_topology_mask(0xFFFF_FFFF, m_8c16t, None), m_8c16t);

        // 3) 12C/24T (`0xFFFFFF`, e.g. Ryzen 9 5900X / 7900X / 9900X dual 6-core CCDs):
        //    Cluster 0 (`0x00FF`) -> `0x000FFF` (CCD 0, LPs 0..11),
        //    Cluster 1 (`0x3F00`) & Subrender (`0x1F00`) -> `0xFFF000` (CCD 1, LPs 12..23).
        let m_12c24t = 0xFF_FFFFusize;
        assert_eq!(remap_xbox_topology_mask(0x00FF, m_12c24t, None), 0x00_0FFF);
        assert_eq!(remap_xbox_topology_mask(0x3F00, m_12c24t, None), 0xFF_F000);
        assert_eq!(remap_xbox_topology_mask(0x1F00, m_12c24t, None), 0xFF_F000);
        assert_eq!(remap_xbox_topology_mask(1 << 13, m_12c24t, None), 1 << 13);
        assert_eq!(remap_xbox_topology_mask(1 << 25, m_12c24t, None), 1 << 17);
        assert_eq!(remap_xbox_topology_mask(0x3FFF, m_12c24t, None), m_12c24t);
        assert_eq!(remap_xbox_topology_mask(0xFFFF_FFFF, m_12c24t, None), m_12c24t);

        // 4) 16C/32T (`0xFFFFFFFF`, e.g. Ryzen 9 5950X / 7950X / 9950X dual 8-core CCDs):
        //    Cluster 0 (`0x00FF`) -> `0x0000FFFF` (CCD 0, LPs 0..15),
        //    Cluster 1 (`0x3F00`) & Subrender (`0x1F00`) -> `0xFFFF0000` (CCD 1, LPs 16..31).
        let m_16c32t = 0xFFFF_FFFFusize;
        assert_eq!(remap_xbox_topology_mask(0x00FF, m_16c32t, None), 0x0000_FFFF);
        assert_eq!(remap_xbox_topology_mask(0x3F00, m_16c32t, None), 0xFFFF_0000);
        assert_eq!(remap_xbox_topology_mask(0x1F00, m_16c32t, None), 0xFFFF_0000);
        assert_eq!(remap_xbox_topology_mask(1 << 13, m_16c32t, None), 1 << 13);
        assert_eq!(remap_xbox_topology_mask(1usize << 32, m_16c32t, None), 1 << 24);
        assert_eq!(remap_xbox_topology_mask(0x3FFF, m_16c32t, None), m_16c32t);
        assert_eq!(remap_xbox_topology_mask(0xFFFF_FFFF, m_16c32t, None), m_16c32t);

        // Live Win32 verification on a dedicated worker thread against this host's process mask.
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::SystemInformation::GROUP_AFFINITY;
            use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadGroupAffinity};
            let worker = std::thread::spawn(|| {
                // SAFETY: current thread pseudo-handle.
                let me = unsafe { GetCurrentThread() };
                let (group, valid_mask) = target_group_and_mask(me);
                assert_ne!(valid_mask, 0);

                for mask in [0x00FFusize, 0x1F00, 0x3F00, 1 << 13, 1 << 30, 0x3FFF, 0xFFFF_FFFF] {
                    // Even with an invalid `Group: 1` or non-zero `Reserved`, normalization succeeds.
                    let ask = GROUP_AFFINITY {
                        Mask: mask,
                        Group: 1,
                        Reserved: [1, 2, 3],
                    };
                    let mut prev = GROUP_AFFINITY::default();
                    assert_eq!(
                        apply_pc_topology_group_affinity(me, &ask, &mut prev, group, valid_mask, None),
                        1,
                        "SetThreadGroupAffinity failed for {mask:#x}"
                    );
                    let mut now = GROUP_AFFINITY::default();
                    // SAFETY: queries current affinity on this test thread.
                    assert_ne!(unsafe { GetThreadGroupAffinity(me, &mut now) }, 0);
                    assert_eq!(now.Group, group);
                    assert_ne!(now.Mask & valid_mask, 0);
                    assert_eq!(now.Mask & !valid_mask, 0);

                    assert_ne!(
                        apply_pc_topology_affinity_mask(me, mask, valid_mask, None),
                        0,
                        "SetThreadAffinityMask failed for {mask:#x}"
                    );
                }

                for idx in [0u8, 8, 12, 13, 31, 63] {
                    let ask_ideal = ProcessorNumber {
                        Group: 1,
                        Number: idx,
                        Reserved: 7,
                    };
                    let mut prev_ideal = ProcessorNumber::default();
                    assert_ne!(
                        apply_pc_topology_ideal_processor_ex(
                            me,
                            &ask_ideal,
                            &mut prev_ideal,
                            group,
                            valid_mask,
                            None,
                        ),
                        0,
                        "SetThreadIdealProcessorEx failed for LP {idx}"
                    );
                    let mut cur_ideal = ProcessorNumber::default();
                    assert_ne!(host::get_thread_ideal_processor_ex(me, &mut cur_ideal), 0);
                    assert_eq!(cur_ideal.Group, group);
                    assert_ne!((1usize << cur_ideal.Number) & valid_mask, 0);
                }
            });
            assert!(worker.join().is_ok());
        }
    }

    #[cfg(windows)]
    #[test]
    fn allow_priority_boost_intercepts_disable_and_registers_exports() {
        use windows_sys::Win32::System::Threading::GetCurrentThread;

        assert!(!allow_priority_boost_from(None));
        assert!(!allow_priority_boost_from(Some(std::ffi::OsStr::new("0"))));
        assert!(allow_priority_boost_from(Some(std::ffi::OsStr::new("1"))));

        for dll in ["kernel32.dll", "api-ms-win-core-processthreads-l1-1-0.dll"] {
            assert_eq!(
                crate::registry::lookup(dll, "SetProcessPriorityBoost"),
                Some(SetProcessPriorityBoost as *const () as usize),
                "{dll}"
            );
            assert_eq!(
                crate::registry::lookup(dll, "SetThreadPriorityBoost"),
                Some(SetThreadPriorityBoost as *const () as usize),
                "{dll}"
            );
            assert_eq!(
                crate::registry::lookup(dll, "SetThreadAffinityMask"),
                Some(SetThreadAffinityMask as *const () as usize),
                "{dll}"
            );
            assert_eq!(
                crate::registry::lookup(dll, "SetThreadIdealProcessorEx"),
                Some(SetThreadIdealProcessorEx as *const () as usize),
                "{dll}"
            );
        }

        let worker = std::thread::spawn(|| {
            // SAFETY: operates only on this dedicated test thread's pseudo-handle.
            let me = unsafe { GetCurrentThread() };
            let mut disabled = 0i32;

            // Stock (`allow_boost = false`): `bDisablePriorityBoost = 1` disables OS boost.
            assert_ne!(apply_thread_priority_boost(me, 1, false), 0);
            assert_ne!(host::get_thread_priority_boost(me, &mut disabled), 0);
            assert_eq!(disabled, 1);

            // `VICTORY_ALLOW_PRIORITY_BOOST=1` (`allow_boost = true`): returns `1` (`TRUE`)
            // while forcing OS dynamic wakeup boost back ON (`disabled == 0`).
            assert_eq!(apply_thread_priority_boost(me, 1, true), 1);
            assert_ne!(host::get_thread_priority_boost(me, &mut disabled), 0);
            assert_eq!(disabled, 0);
        });
        assert!(worker.join().is_ok());
    }
}
