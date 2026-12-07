//! Opt-in local Named Pipe bridge for deterministic scene lock (`hydra_bridge.asi`
//! over `shvi_core.dll` ABI 1.7).
//!
//! Strictly OFF by default: spawns nothing and opens no handles unless
//! `VICTORY_HYDRA_PIPE` is explicitly set to a non-empty pipe path.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Version of [`HydraGameApi`] C ABI contract.
pub const HYDRA_GAME_API_VERSION: u32 = 1;

/// C ABI table registered by `hydra_bridge.asi` via `victory_hydra_register_game`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HydraGameApi {
    pub struct_size: u32,
    pub version: u32,
    /// Executes one JSON command on the game's script thread (blocking the pipe
    /// worker thread up to `timeout_ms`, never the render thread).
    pub call: unsafe extern "C" fn(
        cmd_json: *const u8,
        cmd_len: usize,
        out_buf: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
        timeout_ms: u32,
    ) -> i32,
}

// SAFETY: `HydraGameApi` contains only POD fields and a thread-safe C callback pointer.
unsafe impl Send for HydraGameApi {}
unsafe impl Sync for HydraGameApi {}

static GAME_API: Mutex<Option<HydraGameApi>> = Mutex::new(None);
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
static TITLE_SIZE: AtomicUsize = AtomicUsize::new(0);
static STARTED: AtomicBool = AtomicBool::new(false);
static START_TIME: OnceLock<Instant> = OnceLock::new();

/// Registers the game-plane callback table from `hydra_bridge.asi`.
///
/// # Safety
/// If non-null, `api` must point to a valid [`HydraGameApi`] struct for the duration of this call.
pub unsafe fn register_game_api(api: *const HydraGameApi) -> i32 {
    if api.is_null() {
        return -1;
    }
    // SAFETY: caller guarantees `api` is valid for reading `HydraGameApi`.
    let copy = unsafe { *api };
    if (copy.struct_size as usize) < size_of::<HydraGameApi>()
        || copy.version != HYDRA_GAME_API_VERSION
    {
        return -2;
    }
    let mut slot = GAME_API.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(copy);
    0
}

/// Starts the opt-in Hydra Named Pipe server ONLY when `VICTORY_HYDRA_PIPE` is set.
pub fn start(title_base: usize, title_size: usize) {
    let Some(pipe_name) = std::env::var("VICTORY_HYDRA_PIPE")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s != "0")
    else {
        return;
    };
    TITLE_BASE.store(title_base, Ordering::Release);
    TITLE_SIZE.store(title_size, Ordering::Release);
    let _ = START_TIME.get_or_init(Instant::now);

    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawn = std::thread::Builder::new()
        .name("victory-hydra".to_owned())
        .spawn(move || serve_pipe(&pipe_name));
    if let Err(e) = spawn {
        STARTED.store(false, Ordering::Release);
        eprintln!("VIctory: hydra pipe thread failed to spawn: {e}");
    }
}

fn json_get_str(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut pos = 0;
    while let Some(idx) = line[pos..].find(&needle) {
        let after_key = pos + idx + needle.len();
        let rest = line[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val = after_colon.trim_start();
            if let Some(mut s) = val.strip_prefix('"') {
                let mut out = String::new();
                let mut escaped = false;
                while let Some(ch) = s.chars().next() {
                    s = &s[ch.len_utf8()..];
                    if escaped {
                        match ch {
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            other => out.push(other),
                        }
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        return Some(out);
                    } else {
                        out.push(ch);
                    }
                }
                return None;
            }
        }
        pos = after_key;
    }
    None
}

fn json_get_u64(line: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let mut pos = 0;
    while let Some(idx) = line[pos..].find(&needle) {
        let after_key = pos + idx + needle.len();
        let rest = line[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val = after_colon.trim_start();
            let digits: String = val.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return digits.parse::<u64>().ok();
            }
        }
        pos = after_key;
    }
    None
}

fn forward_to_game(json_line: &str) -> String {
    let api = {
        let slot = GAME_API.lock().unwrap_or_else(|e| e.into_inner());
        *slot
    };
    let Some(api) = api else {
        return r#"{"ok":false,"err":"no game plane (load shvi_core.dll + hydra_bridge.asi)"}"#
            .to_owned();
    };
    let timeout_ms = json_get_u64(json_line, "timeout_ms")
        .unwrap_or(2500)
        .clamp(50, 15_000) as u32;
    let mut out_buf = vec![0u8; 32 * 1024];
    let mut out_len = 0usize;
    // SAFETY: `api.call` honors the registered `HydraGameApi` C ABI contract.
    let rc = unsafe {
        (api.call)(
            json_line.as_ptr(),
            json_line.len(),
            out_buf.as_mut_ptr(),
            out_buf.len(),
            &mut out_len,
            timeout_ms,
        )
    };
    let used = out_len.min(out_buf.len());
    if used > 0 {
        let s = String::from_utf8_lossy(&out_buf[..used]).trim().to_owned();
        if !s.is_empty() {
            return s;
        }
    }
    if rc == 0 {
        r#"{"ok":true}"#.to_owned()
    } else {
        format!(r#"{{"ok":false,"err":"game plane rc={rc}"}}"#)
    }
}

fn json_get_f64(line: &str, key: &str) -> Option<f64> {
    let needle = format!("\"{key}\"");
    let mut pos = 0;
    while let Some(idx) = line[pos..].find(&needle) {
        let after_key = pos + idx + needle.len();
        let rest = line[after_key..].trim_start();
        if let Some(after_colon) = rest.strip_prefix(':') {
            let val = after_colon.trim_start();
            let num: String = val
                .chars()
                .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
                .collect();
            if !num.is_empty() {
                return num.parse::<f64>().ok();
            }
        }
        pos = after_key;
    }
    None
}

fn handle_command(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return r#"{"ok":false,"err":"empty"}"#.to_owned();
    }
    let Some(cmd) = json_get_str(trimmed, "cmd") else {
        return r#"{"ok":false,"err":"missing cmd"}"#.to_owned();
    };
    if cmd.starts_with("game.") {
        return forward_to_game(trimmed);
    }
    match cmd.as_str() {
        "ping" => {
            let pid = std::process::id();
            let uptime_s = START_TIME.get().map_or(0.0, |t| t.elapsed().as_secs_f64());
            let base = TITLE_BASE.load(Ordering::Acquire);
            let size = TITLE_SIZE.load(Ordering::Acquire);
            let game_plane = GAME_API.lock().unwrap_or_else(|e| e.into_inner()).is_some();
            format!(
                r#"{{"ok":true,"pid":{pid},"uptime_s":{uptime_s:.2},"title_base":"0x{base:x}","title_size":"0x{size:x}","game_plane":{game_plane}}}"#
            )
        }
        "world.readiness" => {
            let r = victory_hle::world_readiness();
            let ds = victory_hle::dstorage_pending_requests();
            let tex_queue = r.heap_tex_due + r.heap_tex_waiting + r.levels_waiting + ds;
            format!(
                r#"{{"ok":true,"seq":{},"fps":{:.2},"frame_ms":{:.2},"prep_ms":{:.2},"draws":{:.1},"vram_used_mb":{},"vram_budget_mb":{},"heap_tex_due":{},"heap_tex_waiting":{},"levels_waiting":{},"dstorage_pending":{},"tex_queue":{},"tex_mb":{:.2},"compiling":{}}}"#,
                r.seq,
                r.fps,
                r.frame_ms,
                r.prep_ms,
                r.draws,
                r.vram_used_mb,
                r.vram_budget_mb,
                r.heap_tex_due,
                r.heap_tex_waiting,
                r.levels_waiting,
                ds,
                tex_queue,
                r.tex_mb,
                r.compiling
            )
        }
        "shot.save" => {
            let Some(p) = json_get_str(trimmed, "path") else {
                return r#"{"ok":false,"err":"missing path"}"#.to_owned();
            };
            let pb = std::path::PathBuf::from(&p);
            let probe = std::fs::canonicalize(&pb).unwrap_or_else(|_| pb.clone());
            if probe.ancestors().any(|a| a.join(".victory-root").exists()) {
                return r#"{"ok":false,"err":"path inside .victory-root refused"}"#.to_owned();
            }
            victory_hle::request_screenshot(pb);
            r#"{"ok":true}"#.to_owned()
        }
        "panel.mode" => {
            let Some(mode) = json_get_str(trimmed, "mode") else {
                return r#"{"ok":false,"err":"missing mode"}"#.to_owned();
            };
            if victory_hle::set_panel_mode(&mode) {
                format!(r#"{{"ok":true,"mode":"{mode}"}}"#)
            } else {
                r#"{"ok":false,"err":"invalid mode (use off|compact|full)"}"#.to_owned()
            }
        }
        "pad.set" => {
            if json_get_u64(trimmed, "clear").unwrap_or(0) != 0 {
                victory_hle::set_bench_pad(None);
                return r#"{"ok":true,"cleared":true}"#.to_owned();
            }
            let buttons = json_get_u64(trimmed, "buttons").unwrap_or(0) as u32;
            let f = |k: &str| json_get_f64(trimmed, k).unwrap_or(0.0).clamp(-1.0, 1.0) as f32;
            let axes = [
                f("lt").clamp(0.0, 1.0),
                f("rt").clamp(0.0, 1.0),
                f("lx"),
                f("ly"),
                f("rx"),
                f("ry"),
            ];
            victory_hle::set_bench_pad(Some((buttons, axes)));
            r#"{"ok":true}"#.to_owned()
        }
        _ => r#"{"ok":false,"err":"unknown cmd"}"#.to_owned(),
    }
}

fn build_current_user_sd() -> Option<*mut c_void> {
    #[repr(C)]
    struct SidAndAttributes {
        sid: *mut c_void,
        attributes: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut *mut c_void) -> i32;
        fn GetTokenInformation(
            token: *mut c_void,
            class: u32,
            info: *mut c_void,
            len: u32,
            ret_len: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> i32;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            string_sd: *const u16,
            revision: u32,
            sd: *mut *mut c_void,
            sd_size: *mut u32,
        ) -> i32;
    }
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_USER: u32 = 1;
    const SDDL_REVISION_1: u32 = 1;

    let mut token: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid Win32 handle/pointer calls with checked return codes and cleanup.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut need = 0u32;
        GetTokenInformation(token, TOKEN_USER, std::ptr::null_mut(), 0, &mut need);
        if need == 0 {
            CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; need as usize];
        let ok = GetTokenInformation(
            token,
            TOKEN_USER,
            buf.as_mut_ptr().cast::<c_void>(),
            need,
            &mut need,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        let user = &*(buf.as_ptr().cast::<SidAndAttributes>());
        let mut sid_w: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.sid, &mut sid_w) == 0 || sid_w.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *sid_w.add(len) != 0 {
            len += 1;
        }
        let sid_str = String::from_utf16_lossy(std::slice::from_raw_parts(sid_w, len));
        LocalFree(sid_w.cast::<c_void>());

        let sddl = format!("D:P(A;;GA;;;{sid_str})");
        let sddl_w: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut sd: *mut c_void = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_w.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
            || sd.is_null()
        {
            return None;
        }
        Some(sd)
    }
}

fn serve_pipe(pipe_name: &str) {
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        sd: *mut c_void,
        inherit: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buf: u32,
            in_buf: u32,
            timeout: u32,
            sa: *const SecurityAttributes,
        ) -> *mut c_void;
        fn ConnectNamedPipe(pipe: *mut c_void, overlapped: *mut c_void) -> i32;
        fn DisconnectNamedPipe(pipe: *mut c_void) -> i32;
        fn ReadFile(
            h: *mut c_void,
            buf: *mut c_void,
            len: u32,
            read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn WriteFile(
            h: *mut c_void,
            buf: *const c_void,
            len: u32,
            written: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn FlushFileBuffers(h: *mut c_void) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
        fn GetLastError() -> u32;
        fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    }

    const INVALID_HANDLE: *mut c_void = -1isize as *mut c_void;
    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    const ERROR_PIPE_CONNECTED: u32 = 535;

    let Some(sd) = build_current_user_sd() else {
        eprintln!("VIctory: hydra could not build current-user pipe DACL; disabled");
        return;
    };
    let sa = SecurityAttributes {
        length: size_of::<SecurityAttributes>() as u32,
        sd,
        inherit: 0,
    };
    let name_w: Vec<u16> = std::ffi::OsStr::new(pipe_name)
        .encode_wide()
        .chain(Some(0))
        .collect();

    // SAFETY: valid NUL-terminated pipe name and initialized `SECURITY_ATTRIBUTES`.
    let pipe = unsafe {
        CreateNamedPipeW(
            name_w.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            &sa,
        )
    };
    // SAFETY: `sd` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
    unsafe {
        LocalFree(sd);
    }
    if pipe == INVALID_HANDLE || pipe.is_null() {
        eprintln!(
            "VIctory: hydra CreateNamedPipeW({pipe_name}) failed: {}",
            std::io::Error::last_os_error()
        );
        return;
    }
    println!("hydra          control pipe listening at {pipe_name}");

    let mut chunk = [0u8; 4096];
    loop {
        // SAFETY: valid named pipe handle owned solely by this thread.
        let connected = unsafe {
            ConnectNamedPipe(pipe, std::ptr::null_mut()) != 0
                || GetLastError() == ERROR_PIPE_CONNECTED
        };
        if !connected {
            std::thread::sleep(std::time::Duration::from_millis(50));
            continue;
        }
        let mut pending = Vec::<u8>::with_capacity(4096);
        loop {
            let mut got = 0u32;
            // SAFETY: valid pipe handle and buffer.
            let ok = unsafe {
                ReadFile(
                    pipe,
                    chunk.as_mut_ptr().cast::<c_void>(),
                    chunk.len() as u32,
                    &mut got,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || got == 0 {
                break;
            }
            pending.extend_from_slice(&chunk[..got as usize]);
            if pending.len() > 256 * 1024 {
                break;
            }
            while let Some(nl) = pending.iter().position(|&b| b == b'\n') {
                let raw: Vec<u8> = pending.drain(..=nl).collect();
                let line = String::from_utf8_lossy(&raw);
                let mut reply = handle_command(&line);
                reply.push('\n');
                let mut written = 0u32;
                // SAFETY: valid pipe handle and reply slice.
                let w_ok = unsafe {
                    WriteFile(
                        pipe,
                        reply.as_ptr().cast::<c_void>(),
                        reply.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    )
                };
                if w_ok == 0 {
                    break;
                }
            }
        }
        // SAFETY: flush & disconnect client cleanly so the next client can connect.
        unsafe {
            FlushFileBuffers(pipe);
            DisconnectNamedPipe(pipe);
        }
    }
    #[allow(unreachable_code)]
    unsafe {
        CloseHandle(pipe);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_command_reports_ping_and_forwards_game_plane() {
        unsafe extern "C" fn mock_call(
            _cmd: *const u8,
            _len: usize,
            out_buf: *mut u8,
            out_cap: usize,
            out_len: *mut usize,
            _timeout_ms: u32,
        ) -> i32 {
            let msg = br#"{"ok":true,"bench_locked":true}"#;
            let n = msg.len().min(out_cap);
            unsafe {
                std::ptr::copy_nonoverlapping(msg.as_ptr(), out_buf, n);
                *out_len = n;
            }
            0
        }
        let ping = handle_command(r#"{"cmd":"ping"}"#);
        assert!(ping.contains(r#""ok":true"#), "{ping}");
        let api = HydraGameApi {
            struct_size: size_of::<HydraGameApi>() as u32,
            version: HYDRA_GAME_API_VERSION,
            call: mock_call,
        };
        assert_eq!(unsafe { register_game_api(&api) }, 0);
        let resp = handle_command(r#"{"cmd":"game.bench_lock"}"#);
        assert!(resp.contains(r#""bench_locked":true"#), "{resp}");
        *GAME_API.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
