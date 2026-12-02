//! The F1 settings window, top-left FPS/FG line, and startup frame-gen notice.
//!
//! Press F1 while the game window has focus to open/close. The window is a
//! full-colour pixel canvas (`font::Canvas`) with two tabs (Graphics, Controls),
//! checkboxes, sliders, a draggable scrollbar (the wheel is optional), a draggable
//! title bar, and click-to-rebind GTA 5 keyboard + mouse controls.
//! Keyboard: Up/Down pick a row, Left/Right change it, Enter cycles / rebinds,
//! Tab switches tab, Esc or F1 closes.
//!
//! While open, `crate::SETTINGS_MENU_OPEN` suppresses keyboard input to the title.
//! Live items apply immediately; the rest save to `VICTORY_MENU_FILE`
//! (default `victory-settings.txt` next to the runner) and apply on restart.
//! Key bindings save to `victory-controls.txt`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_DOWN, VK_ESCAPE, VK_F1, VK_LBUTTON, VK_LEFT, VK_RBUTTON, VK_RETURN, VK_RIGHT,
    VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowInfo,
    GetWindowThreadProcessId, HTCLIENT, MSG, MSLLHOOKSTRUCT, PostMessageW, SetWindowsHookExW,
    WH_MOUSE_LL, WINDOWINFO, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_SETCURSOR,
};

use super::font::{Canvas, bytes_per_pixel};
use super::{Host, HostList, transition};
use crate::controls::{self, Action};

const REPO: &str = "GITHUB.COM/TOLIMANL/VICTORY-HYDRA";
const UPLOADS: usize = 4;

// Window layout, in logical pixels (scaled up by a whole number when painted).
const WIN_W: i32 = 680;
const WIN_H: i32 = 310;
const HEADER_H: i32 = 22;
const TAB_Y: i32 = 27;
const TAB_H: i32 = 17;
const LEGEND_Y: i32 = 49;
const LIST_X: i32 = 8;
const LIST_Y: i32 = 71;
const ROW_H: i32 = 15;
const VISIBLE: usize = 12;
const LIST_H: i32 = ROW_H * VISIBLE as i32;
const SB_W: i32 = 14;
const SB_X: i32 = WIN_W - 8 - SB_W;
const LIST_R: i32 = SB_X - 4;
const STATUS_Y: i32 = LIST_Y + LIST_H + 6;
const FOOT_Y: i32 = STATUS_Y + 12;
const BTN_H: i32 = 18;
const REPO_Y: i32 = FOOT_Y + BTN_H + 9;

const LABEL_X: i32 = 18;
const BADGE_X: i32 = 166;
const BADGE_W: i32 = 50;
const BADGE_H: i32 = 11;
const WIDGET_X: i32 = 224;
const CHECK: i32 = 11;
const STEP_W: i32 = 13;
const TRACK_X: i32 = WIDGET_X + STEP_W + 4;
const TRACK_W: i32 = 88;
const THUMB_W: i32 = 5;
const PLUS_X: i32 = TRACK_X + TRACK_W + 4;
const VALUE_X: i32 = PLUS_X + STEP_W + 8;
const REC_X: i32 = 490;
const PILL_X: [i32; 2] = [224, 332];
const PILL_W: i32 = 100;
const PILL_H: i32 = 11;

// Colours (0xRRGGBB).
const BG: u32 = 0x111622;
const FRAME: u32 = 0x2D3B55;
const HEADER_BG: u32 = 0x192236;
const ROW_HI: u32 = 0x1E2B45;
const CYAN: u32 = 0x38BDF8;
const BLUE: u32 = 0x2563EB;
const BLUE_DIM: u32 = 0x1E3A8A;
const GREEN: u32 = 0x16A34A;
const GREEN_TEXT: u32 = 0x4ADE80;
const AMBER: u32 = 0xD97706;
const AMBER_TEXT: u32 = 0xFB923C;
const GOLD: u32 = 0xF59E0B;
const GOLD_DIM: u32 = 0x92701E;
const TEXT: u32 = 0xE2E8F0;
const DIM: u32 = 0x7C8AA5;
const WHITE: u32 = 0xFFFFFF;
const DARK: u32 = 0x0B101A;
const BTN: u32 = 0x24324D;
const BTN_HOT: u32 = 0x35496E;
const TRACK: u32 = 0x26324A;
const SB_BG: u32 = 0x151C2D;
const RED: u32 = 0x991B1B;
const RED_HOT: u32 = 0xDC2626;
const RED_TEXT: u32 = 0xF87171;

struct Item {
    var: &'static str,
    label: &'static str,
    values: &'static [(&'static str, &'static str)],
    live: bool,
}

const ON_OFF: &[(&str, &str)] = &[("1", "ON"), ("0", "OFF")];
const OFF_ON: &[(&str, &str)] = &[("0", "OFF"), ("1", "ON")];

#[rustfmt::skip]
const ITEMS: &[Item] = &[
    Item { var: "VICTORY_KBM_GTA", label: "KEYBOARD + MOUSE PAD", values: ON_OFF, live: true },
    Item { var: "VICTORY_MOUSE_AUTOLOCK", label: "AUTO-LOCK MOUSE CAMERA", values: ON_OFF, live: true },
    Item {
        var: "VICTORY_MOUSE_SENS",
        label: "MOUSE SENSITIVITY",
        values: &[
            ("0.2", "0.2"), ("0.3", "0.3"), ("0.4", "0.4"), ("0.5", "0.5"),
            ("0.75", "0.75"), ("1.0", "1.0 (DEFAULT)"), ("1.25", "1.25"),
            ("1.5", "1.5"), ("2.0", "2.0"), ("2.5", "2.5"), ("3.0", "3.0"),
        ],
        live: true,
    },
    Item { var: "VICTORY_MOUSE_INVERT_Y", label: "MOUSE INVERT Y", values: OFF_ON, live: true },
    Item {
        var: "VICTORY_MENU_FPS",
        label: "FRAME RATE CAP",
        values: &[("30", "30 FPS"), ("60", "60 FPS"), ("120", "120 FPS"), ("0", "NONE (UNLIMITED)")],
        live: true,
    },
    Item {
        var: "VICTORY_REFLEX",
        label: "NVIDIA REFLEX",
        values: &[("off", "OFF"), ("on", "ON (LOW LATENCY)"), ("boost", "ON + BOOST")],
        live: true,
    },
    Item {
        var: "VICTORY_DLSS_PRESET",
        label: "DLSS MODEL PRESET",
        values: &[
            ("", "DEFAULT"), ("auto", "AUTO"), ("e", "E (DLSS 3 CNN)"), ("k", "K (DLSS 4)"),
            ("j", "J (DLSS 4)"), ("m", "M"), ("l", "L"),
        ],
        live: true,
    },
    Item {
        var: "VICTORY_MENU_FRAMEGEN",
        label: "FRAME GENERATION",
        values: &[
            ("0", "OFF (1X)"),
            ("2", "2X"),
            ("3", "3X"),
            ("4", "4X"),
            ("5", "5X"),
            ("6", "6X"),
        ],
        live: true,
    },
    Item {
        var: "VICTORY_VRS",
        label: "VARIABLE RATE SHADING",
        values: &[("0", "OFF"), ("soft", "SOFT (TIER2)"), ("1x2", "1X2"), ("2x2", "2X2")],
        live: true,
    },
    Item {
        var: "VICTORY_AMBIENT",
        label: "AMBIENT LIGHT",
        values: &[
            ("off", "OFF"), ("0.5", "ESTIMATE 0.5 (GI)"), ("0.8", "ESTIMATE 0.8 (GI)"),
            ("1.0", "ESTIMATE 1.0 (GI)"), ("constant:0.8", "CONSTANT 0.8"),
        ],
        live: true,
    },
    Item {
        var: "VICTORY_AMBIENT_SPECULAR",
        label: "SPECULAR REFLECTIONS",
        values: &[("0", "OFF"), ("0.6", "ON (0.6)"), ("1", "ON (1.0)"), ("1,0.2", "ON (1.0 / 0.2 SKY)")],
        live: true,
    },
    Item {
        var: "VICTORY_AMBIENT_SPECULAR_ALPHA",
        label: "SPECULAR ALPHA LAYER",
        values: &[("0", "OPAQUE ONLY"), ("1", "OPAQUE AND ALPHA")],
        live: true,
    },
    Item {
        var: "VICTORY_AMBIENT_ONCE",
        label: "AMBIENT 1-BOUNCE",
        values: &[("0", "OFF (MULTI-BOUNCE)"), ("1", "ON (1 BOUNCE)")],
        live: true,
    },
    Item {
        var: "VICTORY_AMBIENT_AIR",
        label: "AMBIENT FOG CAP",
        values: &[("0", "OFF"), ("1.0", "1.0X"), ("1.5", "1.5X"), ("2.0", "2.0X")],
        live: true,
    },
    Item { var: "VICTORY_AMBIENT_CHROMA_SCRUB", label: "AMBIENT CHROMA SCRUB", values: OFF_ON, live: true },
    Item { var: "VICTORY_FPS_LINE", label: "FPS/FG AT TOP-LEFT", values: ON_OFF, live: true },
    Item { var: "VICTORY_PANEL", label: "STATS PANEL (F3)", values: OFF_ON, live: true },
    Item { var: "VICTORY_WC_NO_BACK", label: "SKIP WC COPY-BACKS", values: ON_OFF, live: true },
    Item { var: "VICTORY_TEXTURE_NO_WAIT", label: "TEXTURE NO WAIT", values: ON_OFF, live: true },
    Item { var: "VICTORY_GPU_DETILE", label: "GPU TEXTURE DETILE", values: OFF_ON, live: true },
    Item {
        var: "VICTORY_MENU_DLSS",
        label: "DLSS SUPER RES",
        values: &[
            ("off", "OFF"), ("ultraperformance", "ULTRA PERF (0.33)"), ("performance", "PERFORMANCE (0.50)"),
            ("balanced", "BALANCED (0.58)"), ("quality", "QUALITY (0.67)"), ("dlaa", "DLAA (NATIVE)"),
        ],
        live: false,
    },
    Item {
        var: "VICTORY_MENU_FG_TYPE",
        label: "FRAME GEN ENGINE",
        values: &[("auto", "AUTO"), ("fsr", "AMD FSR 3 (2X)"), ("dlss", "NVIDIA DLSS (2X-6X)")],
        live: false,
    },
    Item {
        var: "VICTORY_MENU_OUTPUT",
        label: "OUTPUT RESOLUTION",
        values: &[
            ("1280x720", "1280X720 (FAST)"), ("1920x1080", "1920X1080 (FHD)"),
            ("2560x1440", "2560X1440 (QHD)"), ("3840x2160", "3840X2160 (4K)"),
        ],
        live: false,
    },
    Item {
        var: "VICTORY_LOW_SHADOWS",
        label: "RAGE9 SHADOW MAPS",
        values: &[
            ("0", "STOCK (CONSOLE)"), ("2048", "CRISP 2048PX"), ("1536", "OPT 1536PX"),
            ("1", "LOW 1280PX"), ("2", "ULTRA-LOW 1024PX"),
        ],
        live: false,
    },
    Item {
        var: "VICTORY_LOW_VOLUMETRIC",
        label: "RAGE9 VOLUMETRIC MAP",
        values: &[("0", "STOCK (256PX/8M)"), ("1", "LOW (128PX/7M)")],
        live: false,
    },
    Item {
        var: "VICTORY_LOD_SCALE",
        label: "RAGE9 WORLD LOD SCALE",
        values: &[
            ("0", "STOCK (0.50 / 525M)"), ("0.75", "CRISP (0.75)"), ("0.35", "OPT (0.35 / 382M)"),
            ("0.25", "LOW (0.25 / 287M)"), ("0.15", "PERF (0.15 / 192M)"),
        ],
        live: false,
    },
    Item {
        var: "VICTORY_SMALL_CULL",
        label: "RAGE9 SMALL-OBJ CULL",
        values: &[("0", "STOCK (1.0)"), ("1.5", "CRISP (1.5)"), ("2.0", "OPT (2.0)"), ("3.0", "PERF (3.0)"), ("4.5", "MAX (4.5)")],
        live: false,
    },
    Item {
        var: "VICTORY_VEHICLE_LOD_BIAS",
        label: "RAGE9 VEHICLE LOD BIAS",
        values: &[("0", "STOCK (0.0)"), ("0.5", "OPT (+0.5)"), ("1.0", "PERF (+1.0)")],
        live: false,
    },
    Item {
        var: "VICTORY_WATER_LIGHT",
        label: "WATER LIGHT",
        values: &[("0", "OFF (FAST)"), ("1", "ON (WAVE32 FIXED)")],
        live: false,
    },
    Item {
        var: "VICTORY_LEAVE_OUT",
        label: "HEAT HAZE / DEFRAG",
        values: &[("02384a60fda6f2d0,731a39171b568298", "SKIP (FAST)"), ("", "RUN ALL (SLOWER)")],
        live: false,
    },
    Item { var: "VICTORY_RT_SKIP_DEAD", label: "SKIP DEAD RT PASSES", values: ON_OFF, live: false },
    Item { var: "VICTORY_EARLY_DEPTH", label: "EARLY DEPTH TEST", values: ON_OFF, live: false },
];

fn get(var: &str) -> String {
    std::env::var(var).unwrap_or_default()
}

fn new_console(command_line: &str) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_CONSOLE, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    };
    let mut line: Vec<u16> = command_line.encode_utf16().chain(Some(0)).collect();
    // SAFETY: plain structs, zero is their empty value.
    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `line` is a writable, terminated UTF-16 string; no handles inherited.
    let made = unsafe {
        CreateProcessW(
            std::ptr::null(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        )
    };
    if made == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the two handles CreateProcessW gave, closed once.
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

/// Controller capture hook kept for `victory-hle::gameinput` compatibility.
pub fn settings_pad_capture() -> (bool, bool) {
    (crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed), false)
}

/// Controller key hook kept for `victory-hle::gameinput` compatibility.
pub fn settings_pad_key(_key: Option<u16>) {}

/// Warmup notice hooks kept for `host/panel.rs` compatibility.
pub(super) fn warmup_seconds() -> Option<u64> {
    None
}

pub(super) fn warmup_notice(_seconds: u64) -> Vec<String> {
    Vec::new()
}

fn live(item: &Item) -> bool {
    matches!(
        item.var,
        "VICTORY_KBM_GTA"
            | "VICTORY_MOUSE_AUTOLOCK"
            | "VICTORY_MOUSE_SENS"
            | "VICTORY_MOUSE_INVERT_Y"
            | "VICTORY_MENU_FPS"
            | "VICTORY_VRS"
            | "VICTORY_AMBIENT"
            | "VICTORY_AMBIENT_SPECULAR"
            | "VICTORY_AMBIENT_SPECULAR_ALPHA"
            | "VICTORY_AMBIENT_ONCE"
            | "VICTORY_AMBIENT_AIR"
            | "VICTORY_AMBIENT_CHROMA_SCRUB"
            | "VICTORY_FPS_LINE"
            | "VICTORY_PANEL"
            | "VICTORY_WC_NO_BACK"
            | "VICTORY_TEXTURE_NO_WAIT"
            | "VICTORY_GPU_DETILE"
    ) || (item.var == "VICTORY_MENU_FRAMEGEN" && crate::streamline::framegen_live())
        || (item.var == "VICTORY_MENU_DLSS" && crate::streamline::dlss_live())
        || (item.var == "VICTORY_DLSS_PRESET" && crate::streamline::dlss_live())
        || (item.var == "VICTORY_REFLEX" && crate::streamline::reflex_live())
}

/// Immediately wakes the game window's `WM_SETCURSOR` handler when the F1 menu opens or closes
/// so the Win32 mouse cursor appears/hides and capture releases without waiting for mouse motion.
fn refresh_cursor() {
    if cfg!(test) {
        return;
    }
    // SAFETY: plain window handle and PID query; `PostMessageW` is asynchronous and thread-safe.
    unsafe {
        let hwnd = GetForegroundWindow();
        if !hwnd.is_null() {
            let mut process = 0;
            GetWindowThreadProcessId(hwnd, &mut process);
            if process == std::process::id() {
                let _ = PostMessageW(
                    hwnd,
                    WM_SETCURSOR,
                    hwnd as usize,
                    (HTCLIENT as isize) | ((WM_MOUSEMOVE as isize) << 16),
                );
            }
        }
    }
}

fn fps_line_on() -> &'static AtomicBool {
    static ON: OnceLock<AtomicBool> = OnceLock::new();
    ON.get_or_init(|| AtomicBool::new(std::env::var_os("VICTORY_FPS_LINE").is_none_or(|v| v != "0")))
}

fn fps_line() -> Option<String> {
    if !fps_line_on().load(Ordering::Relaxed) {
        return None;
    }
    if super::panel::shown().load(Ordering::Relaxed) {
        return None;
    }
    let fps = f64::from(super::METER_FPS_TENTHS.load(Ordering::Relaxed)) / 10.0;
    if fps <= 0.0 {
        return None;
    }
    Some(match crate::streamline::shown_per_frame() {
        1 => format!("FPS: {fps:.1}  (F1 MENU)"),
        per => format!("FPS: {fps:.1}  FG {per}X: {:.1}  (F1)", fps * f64::from(per)),
    })
}

fn index_of(item: &Item, value: &str) -> Option<usize> {
    item.values
        .iter()
        .position(|(v, _)| v.eq_ignore_ascii_case(value))
}

fn engine_status_tag(var: &str, value: &str) -> &'static str {
    if value.is_empty() || value == "0" {
        return "";
    }
    let status_var = match var {
        "VICTORY_LOW_SHADOWS" => "VICTORY_ENGINE_STATUS_LOW_SHADOWS",
        "VICTORY_LOW_VOLUMETRIC" => "VICTORY_ENGINE_STATUS_LOW_VOLUMETRIC",
        "VICTORY_LOD_SCALE" => "VICTORY_ENGINE_STATUS_LOD_SCALE",
        "VICTORY_SMALL_CULL" => "VICTORY_ENGINE_STATUS_SMALL_CULL",
        "VICTORY_VEHICLE_LOD_BIAS" => "VICTORY_ENGINE_STATUS_VEHICLE_LOD_BIAS",
        _ => return "",
    };
    match std::env::var(status_var).as_deref() {
        Ok("Done") => " (OK)",
        Ok("Differs" | "Failed") => " (NOT APPLIED)",
        _ => "",
    }
}

fn shown_value(item: &Item, value: &str) -> String {
    let base = match index_of(item, value) {
        Some(i) => item.values[i].1.to_owned(),
        None if value.is_empty() => "DEFAULT".to_owned(),
        None => value.to_ascii_uppercase(),
    };
    let tag = engine_status_tag(item.var, value);
    if tag.is_empty() { base } else { format!("{base}{tag}") }
}

fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// A value's label without its parenthesised detail, for the recommendation tag.
fn short_label(label: &str) -> String {
    clip(label.split(" (").next().unwrap_or(label), 16)
}

/// Settings of the Controls tab (the rest are on Graphics).
fn on_controls_tab(item: &Item) -> bool {
    matches!(
        item.var,
        "VICTORY_KBM_GTA" | "VICTORY_MOUSE_AUTOLOCK" | "VICTORY_MOUSE_SENS" | "VICTORY_MOUSE_INVERT_Y"
    )
}

/// Two-valued settings are checkboxes, the rest sliders.
fn is_bool(item: &Item) -> bool {
    item.values.len() == 2
}

/// Which of a checkbox's two values is the ticked one.
fn checked_idx(item: &Item) -> usize {
    item.values
        .iter()
        .position(|v| v.0 == "1")
        .or_else(|| item.values.iter().position(|v| !v.0.is_empty() && v.0 != "0"))
        .unwrap_or(1)
}

fn keys() -> &'static Mutex<Vec<u16>> {
    static KEYS: OnceLock<Mutex<Vec<u16>>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("settings menu keys".into())
            .spawn(|| {
                const WATCHED: [u16; 8] =
                    [VK_F1, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_ESCAPE, VK_TAB];
                let mut was = [false; WATCHED.len()];
                loop {
                    std::thread::sleep(Duration::from_millis(10));
                    let ours = ours_foreground();
                    for (i, &vk) in WATCHED.iter().enumerate() {
                        // SAFETY: a plain query.
                        let down = ours && unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
                        if down && !was[i] {
                            keys().lock().unwrap_or_else(|e| e.into_inner()).push(vk);
                        }
                        was[i] = down;
                    }
                }
            });
        Mutex::new(Vec::new())
    })
}

fn ours_foreground() -> bool {
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    process == std::process::id()
}

/// What the mouse did over the game window while the menu is open; positions are in client pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Click {
    Move,
    Left,
    LeftUp,
    Right,
    /// Wheel travel, 120 per notch, positive away from the user (scroll up).
    Wheel(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mouse {
    what: Click,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// Wheel travel gathered by the low-level hook while the menu is open.
static WHEEL: AtomicI32 = AtomicI32::new(0);

/// Never blocks and always passes the event on: it only counts wheel notches for the menu.
unsafe extern "system" fn wheel_hook(code: i32, wparam: usize, lparam: isize) -> isize {
    if code >= 0 && wparam as u32 == WM_MOUSEWHEEL && crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) {
        // SAFETY: for WM_MOUSEWHEEL the system passes a valid MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        WHEEL.fetch_add(i32::from((info.mouseData >> 16) as i16), Ordering::Relaxed);
    }
    // SAFETY: forwards the arguments untouched.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn mouse() -> &'static Mutex<Vec<Mouse>> {
    static QUEUE: OnceLock<Mutex<Vec<Mouse>>> = OnceLock::new();
    QUEUE.get_or_init(|| {
        let _ = std::thread::Builder::new().name("settings menu wheel".into()).spawn(|| {
            // SAFETY: a hook on this thread, which pumps messages for it; the callback only counts.
            unsafe {
                let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(wheel_hook), GetModuleHandleW(std::ptr::null()), 0);
                if hook.is_null() {
                    return;
                }
                let mut message: MSG = std::mem::zeroed();
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {}
            }
        });
        let _ = std::thread::Builder::new().name("settings menu mouse".into()).spawn(|| {
            let mut was = [false; 2];
            let mut last = (i32::MIN, i32::MIN);
            // A left press went to the menu: moves and the release follow it even outside the window.
            let mut engaged = false;
            loop {
                std::thread::sleep(Duration::from_millis(10));
                let wheel = WHEEL.swap(0, Ordering::Relaxed);
                // SAFETY: plain query.
                let hwnd = unsafe { GetForegroundWindow() };
                let mut process = 0;
                // SAFETY: room for the answer.
                unsafe { GetWindowThreadProcessId(hwnd, &mut process) };
                let down = [VK_LBUTTON, VK_RBUTTON]
                    // SAFETY: a plain query.
                    .map(|vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0);
                let open = crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed);
                // SAFETY: zeroed plain-data struct whose size field is set before the call.
                let mut info: WINDOWINFO = unsafe { std::mem::zeroed() };
                info.cbSize = size_of::<WINDOWINFO>() as u32;
                let mut at = POINT { x: 0, y: 0 };
                // SAFETY: valid out pointers.
                let known = unsafe { GetWindowInfo(hwnd, &mut info) } != 0 && unsafe { GetCursorPos(&mut at) } != 0;
                let rc = info.rcClient;
                let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                let inside = known && w > 0 && h > 0 && at.x >= rc.left && at.x < rc.right && at.y >= rc.top && at.y < rc.bottom;
                if !open || process != std::process::id() || !(inside || (engaged && known)) {
                    // A button already held when the cursor arrives is not a click.
                    was = down;
                    last = (i32::MIN, i32::MIN);
                    engaged = false;
                    continue;
                }
                let (x, y) = (at.x - rc.left, at.y - rc.top);
                let mut queue = mouse().lock().unwrap_or_else(|e| e.into_inner());
                if queue.len() > 256 {
                    queue.clear();
                }
                if (x, y) != last {
                    last = (x, y);
                    queue.push(Mouse { what: Click::Move, x, y, w, h });
                }
                if down[0] && !was[0] && inside {
                    queue.push(Mouse { what: Click::Left, x, y, w, h });
                    engaged = true;
                } else if !down[0] && was[0] && engaged {
                    queue.push(Mouse { what: Click::LeftUp, x, y, w, h });
                    engaged = false;
                }
                if down[1] && !was[1] && inside {
                    queue.push(Mouse { what: Click::Right, x, y, w, h });
                }
                was = down;
                if wheel != 0 {
                    queue.push(Mouse { what: Click::Wheel(wheel), x, y, w, h });
                }
            }
        });
        Mutex::new(Vec::new())
    })
}

/// Where the open menu window sits on the back buffer (device pixels).
#[derive(Clone, Copy, Debug)]
struct Geom {
    at: (u32, u32),
    scale: u32,
    back: (u32, u32),
}

impl Geom {
    fn to_back(self, m: &Mouse) -> Option<(i64, i64)> {
        if m.w <= 0 || m.h <= 0 {
            return None;
        }
        Some((
            i64::from(m.x) * i64::from(self.back.0) / i64::from(m.w),
            i64::from(m.y) * i64::from(self.back.1) / i64::from(m.h),
        ))
    }

    /// Logical window coordinates of a client-pixel position (may lie outside the window).
    fn to_logical(self, m: &Mouse) -> Option<(i32, i32)> {
        let (bx, by) = self.to_back(m)?;
        let s = i64::from(self.scale.max(1));
        Some((
            (bx - i64::from(self.at.0)).div_euclid(s) as i32,
            (by - i64::from(self.at.1)).div_euclid(s) as i32,
        ))
    }

    /// The largest `at` that keeps the whole window on the back buffer.
    fn max_at(self) -> (u32, u32) {
        let s = self.scale.max(1);
        (
            self.back.0.saturating_sub(WIN_W as u32 * s),
            self.back.1.saturating_sub(WIN_H as u32 * s),
        )
    }
}

fn ui_scale(width: u32, height: u32) -> u32 {
    let mut scale = (height / 540).clamp(1, 3);
    while scale > 1 && (WIN_W as u32 * scale > width || WIN_H as u32 * scale > height) {
        scale -= 1;
    }
    scale
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct R {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl R {
    const fn new(x: i32, y: i32, w: i32, h: i32) -> R {
        R { x, y, w, h }
    }

    fn has(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Graphics,
    Presets,
    Controls,
}

const TABS: [(Tab, &str); 3] = [
    (Tab::Graphics, "GRAPHICS & PERFORMANCE"),
    (Tab::Presets, "GRAPHICS PRESETS"),
    (Tab::Controls, "CONTROLS / GTA 5 KBM"),
];

struct GraphicsPreset {
    name: &'static str,
    summary: &'static str,
    settings: &'static [(&'static str, &'static str)],
}

const PRESETS: &[GraphicsPreset] = &[
    GraphicsPreset {
        name: "LOW (MAX FPS)",
        summary: "LOD 0.25 | SHADOWS 1024 | VOL LOW | CULL 3.0 | VRS 1X2 | WATER OFF",
        settings: &[
            ("VICTORY_LOD_SCALE", "0.25"),
            ("VICTORY_LOW_SHADOWS", "2"),
            ("VICTORY_LOW_VOLUMETRIC", "1"),
            ("VICTORY_SMALL_CULL", "3.0"),
            ("VICTORY_VEHICLE_LOD_BIAS", "1.0"),
            ("VICTORY_VRS", "1x2"),
            ("VICTORY_WATER_LIGHT", "0"),
            ("VICTORY_AMBIENT", "0.8"),
            ("VICTORY_AMBIENT_SPECULAR", "0"),
        ],
    },
    GraphicsPreset {
        name: "MEDIUM (BALANCED)",
        summary: "LOD 0.35 | SHADOWS 1280 | VOL LOW | CULL 2.0 | VRS SOFT | WATER OFF",
        settings: &[
            ("VICTORY_LOD_SCALE", "0.35"),
            ("VICTORY_LOW_SHADOWS", "1"),
            ("VICTORY_LOW_VOLUMETRIC", "1"),
            ("VICTORY_SMALL_CULL", "2.0"),
            ("VICTORY_VEHICLE_LOD_BIAS", "0.5"),
            ("VICTORY_VRS", "soft"),
            ("VICTORY_WATER_LIGHT", "0"),
            ("VICTORY_AMBIENT", "0.8"),
            ("VICTORY_AMBIENT_SPECULAR", "0.6"),
        ],
    },
    GraphicsPreset {
        name: "HIGH (CONSOLE CRISP)",
        summary: "LOD 0.50 STOCK | SHADOWS 1536 | VOL LOW | CULL 2.0 | VRS SOFT | SPEC 1.0",
        settings: &[
            ("VICTORY_LOD_SCALE", "0"),
            ("VICTORY_LOW_SHADOWS", "1536"),
            ("VICTORY_LOW_VOLUMETRIC", "1"),
            ("VICTORY_SMALL_CULL", "2.0"),
            ("VICTORY_VEHICLE_LOD_BIAS", "0.5"),
            ("VICTORY_VRS", "soft"),
            ("VICTORY_WATER_LIGHT", "0"),
            ("VICTORY_AMBIENT", "0.8"),
            ("VICTORY_AMBIENT_SPECULAR", "1"),
        ],
    },
    GraphicsPreset {
        name: "ULTRA (MAX QUALITY)",
        summary: "LOD 0.75 (762M) | SHADOWS 2048 | VOL STOCK | VRS OFF | WATER ON",
        settings: &[
            ("VICTORY_LOD_SCALE", "0.75"),
            ("VICTORY_LOW_SHADOWS", "2048"),
            ("VICTORY_LOW_VOLUMETRIC", "0"),
            ("VICTORY_SMALL_CULL", "1.5"),
            ("VICTORY_VEHICLE_LOD_BIAS", "0"),
            ("VICTORY_VRS", "0"),
            ("VICTORY_WATER_LIGHT", "1"),
            ("VICTORY_AMBIENT", "1.0"),
            ("VICTORY_AMBIENT_SPECULAR", "1"),
        ],
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Foot {
    Default,
    UndoPreset,
    ResetKeys,
    Apply,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Item(usize),
    Preset(usize),
    Action(usize),
}

fn rows(tab: Tab) -> Vec<Row> {
    let items = ITEMS
        .iter()
        .enumerate()
        .filter(move |(_, it)| on_controls_tab(it) == (tab == Tab::Controls))
        .map(|(i, _)| Row::Item(i));
    match tab {
        Tab::Graphics => items.collect(),
        Tab::Presets => (0..PRESETS.len()).map(Row::Preset).collect(),
        Tab::Controls => items.chain((0..Action::COUNT).map(Row::Action)).collect(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Title,
    Close,
    ApplyTop,
    Tab(Tab),
    Check(usize),
    Minus(usize),
    Plus(usize),
    /// An item and the value index under the cursor.
    Track(usize, usize),
    /// A graphics preset row on the Presets tab.
    Preset(usize),
    /// An action index and binding slot.
    Pill(usize, usize),
    /// Conditional compact DLSS Unlocker checkbox next to FRAME GEN ENGINE on RTX 20/30.
    UnlockerCheck,
    Up,
    Down,
    Thumb,
    Page(i8),
    Foot(Foot),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drag {
    None,
    Window { dx: i64, dy: i64 },
    Thumb { grab: i32 },
    Slider(usize),
}

#[derive(Clone, Copy)]
struct Capture {
    action: usize,
    slot: usize,
    wait_release: bool,
    held: [bool; 256],
}

fn btn_w(label: &str) -> i32 {
    Canvas::text_width(label) + 12
}

fn close_rect() -> R {
    let w = btn_w("[ X ]");
    R::new(WIN_W - 6 - w, 4, w, 14)
}

fn apply_top_rect() -> R {
    let w = btn_w("[ APPLY ]");
    R::new(close_rect().x - 6 - w, 4, w, 14)
}

fn tab_rect(tab: Tab) -> R {
    let mut x = LIST_X;
    for (t, label) in TABS {
        let w = Canvas::text_width(label) + 18;
        if t == tab {
            return R::new(x, TAB_Y, w, TAB_H);
        }
        x += w + 4;
    }
    R::new(0, 0, 0, 0)
}

fn foot_buttons(tab: Tab) -> Vec<(Foot, &'static str, R)> {
    let labels: &[(Foot, &str)] = match tab {
        Tab::Graphics => &[
            (Foot::Default, "[ * DEFAULT FOR YOUR PC ]"),
            (Foot::Apply, "[ APPLY ]"),
            (Foot::Restart, "[ APPLY & RESTART ]"),
        ],
        Tab::Presets => &[
            (Foot::UndoPreset, "[ UNDO PRESET ]"),
            (Foot::Apply, "[ APPLY ]"),
            (Foot::Restart, "[ APPLY & RESTART ]"),
        ],
        Tab::Controls => &[
            (Foot::ResetKeys, "[ * GTA 5 DEFAULTS ]"),
            (Foot::Apply, "[ APPLY ]"),
            (Foot::Restart, "[ APPLY & RESTART ]"),
        ],
    };
    let mut x = LIST_X;
    labels
        .iter()
        .map(|&(f, l)| {
            let w = btn_w(l);
            let r = R::new(x, FOOT_Y, w, BTN_H);
            x += w + 6;
            (f, l, r)
        })
        .collect()
}

fn pill_rect(ry: i32, slot: usize) -> R {
    R::new(PILL_X[slot], ry + 2, PILL_W, PILL_H)
}

/// The scrollbar thumb's top and height.
fn thumb(total: usize, top: usize) -> (i32, i32) {
    let y0 = LIST_Y + SB_W;
    let track = LIST_H - 2 * SB_W;
    if total <= VISIBLE {
        return (y0, track);
    }
    let h = (track * VISIBLE as i32 / total as i32).clamp(18, track);
    let max_top = (total - VISIBLE) as i32;
    (y0 + (track - h) * top.min(max_top as usize) as i32 / max_top, h)
}

fn slider_index(n: usize, lx: i32) -> usize {
    let f = (lx - (TRACK_X + THUMB_W / 2)) as f32 / (TRACK_W - THUMB_W) as f32;
    (f.clamp(0.0, 1.0) * (n.max(1) - 1) as f32).round() as usize
}

// ---- hardware -------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tier {
    Low,
    Mid,
    High,
}

/// The PC the game runs on, found once.
#[derive(Clone, Debug)]
pub(super) struct HwProfile {
    pub(super) name: String,
    pub(super) vendor: Vendor,
    pub(super) vram_mb: u64,
    pub(super) threads: u32,
    pub(super) ram_gb: u32,
}

type Rec = Vec<(&'static str, &'static str)>;

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || " .-/()+".contains(c) { c.to_ascii_uppercase() } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl HwProfile {
    pub(super) fn new(name: &str, vendor: Vendor, vram_mb: u64, threads: u32, ram_gb: u32) -> HwProfile {
        HwProfile { name: clean(name), vendor, vram_mb, threads, ram_gb }
    }

    fn has(&self, needles: &[&str]) -> bool {
        needles.iter().any(|n| self.name.contains(n))
    }

    /// 20, 30, 40 or 50 for a GeForce RTX of that series.
    pub(super) fn rtx_series(&self) -> Option<u32> {
        if self.vendor != Vendor::Nvidia {
            return None;
        }
        [("RTX 50", 50), ("RTX 40", 40), ("RTX 30", 30), ("RTX 20", 20)]
            .into_iter()
            .find(|(n, _)| self.name.contains(n))
            .map(|(_, s)| s)
    }

    pub(super) fn tier(&self) -> Tier {
        let big_name = self.has(&[
            "RTX 4070", "RTX 4080", "RTX 4090", "RTX 5070", "RTX 5080", "RTX 5090", "RX 7800", "RX 7900", "RX 9070",
        ]);
        if self.vram_mb >= 15_000 || big_name {
            Tier::High
        } else if self.vram_mb < 7_500 {
            Tier::Low
        } else {
            Tier::Mid
        }
    }

    pub(super) fn summary(&self) -> String {
        let name = clip(&self.name, 40);
        if self.vram_mb == 0 { name } else { format!("{name} {}GB", (self.vram_mb + 512) / 1024) }
    }

    /// The golden-middle value of each setting for this PC.
    pub(super) fn recommended(&self) -> Rec {
        fn put(r: &mut Rec, var: &'static str, val: &'static str) {
            match r.iter_mut().find(|e| e.0 == var) {
                Some(e) => e.1 = val,
                None => r.push((var, val)),
            }
        }
        let mut r = Rec::new();
        let tier = self.tier();
        let rtx = self.rtx_series();
        match tier {
            Tier::Low => {
                put(&mut r, "VICTORY_MENU_OUTPUT", if self.vram_mb < 6_000 { "1280x720" } else { "1920x1080" });
                put(&mut r, "VICTORY_LOW_SHADOWS", "2");
                put(&mut r, "VICTORY_LOW_VOLUMETRIC", "1");
                put(&mut r, "VICTORY_LOD_SCALE", "0.25");
                put(&mut r, "VICTORY_SMALL_CULL", "3.0");
                put(&mut r, "VICTORY_VEHICLE_LOD_BIAS", "1.0");
                put(&mut r, "VICTORY_VRS", "soft");
            }
            Tier::Mid => {
                put(&mut r, "VICTORY_MENU_OUTPUT", "1920x1080");
                put(&mut r, "VICTORY_LOW_SHADOWS", "1");
                put(&mut r, "VICTORY_LOW_VOLUMETRIC", "1");
                put(&mut r, "VICTORY_LOD_SCALE", "0.35");
                put(&mut r, "VICTORY_SMALL_CULL", "2.0");
                put(&mut r, "VICTORY_VEHICLE_LOD_BIAS", "0.5");
                put(&mut r, "VICTORY_VRS", "soft");
                put(&mut r, "VICTORY_AMBIENT", "0.8");
                put(&mut r, "VICTORY_GPU_DETILE", "1");
            }
            Tier::High => {
                let qhd = self.vram_mb >= 15_000 && self.threads >= 16;
                put(&mut r, "VICTORY_MENU_OUTPUT", if qhd { "2560x1440" } else { "1920x1080" });
                put(&mut r, "VICTORY_LOW_SHADOWS", "1536");
                put(&mut r, "VICTORY_LOW_VOLUMETRIC", "0");
                put(&mut r, "VICTORY_LOD_SCALE", "0.35");
                put(&mut r, "VICTORY_SMALL_CULL", "2.0");
                put(&mut r, "VICTORY_VEHICLE_LOD_BIAS", "0");
                put(&mut r, "VICTORY_GPU_DETILE", "1");
            }
        }
        if rtx.is_some() {
            put(&mut r, "VICTORY_MENU_DLSS", if tier == Tier::High { "balanced" } else { "performance" });
        }
        match (self.vendor, rtx) {
            (Vendor::Nvidia, Some(40 | 50)) => {
                put(&mut r, "VICTORY_DLSS_PRESET", "k");
                put(&mut r, "VICTORY_MENU_FG_TYPE", "dlss");
                put(&mut r, "VICTORY_REFLEX", "boost");
                put(&mut r, "VICTORY_MENU_FRAMEGEN", "2");
            }
            (Vendor::Nvidia, Some(_)) => {
                put(&mut r, "VICTORY_DLSS_PRESET", "e");
                put(&mut r, "VICTORY_MENU_FRAMEGEN", "0");
                put(&mut r, "VICTORY_REFLEX", "boost");
                put(&mut r, "VICTORY_VRS", "soft");
                put(&mut r, "VICTORY_AMBIENT", "0.8");
                put(&mut r, "VICTORY_GPU_DETILE", "1");
            }
            (Vendor::Nvidia, None) => {
                put(&mut r, "VICTORY_REFLEX", "on");
                put(&mut r, "VICTORY_MENU_FRAMEGEN", "0");
            }
            (Vendor::Amd | Vendor::Intel, _) => {
                put(&mut r, "VICTORY_REFLEX", "off");
                put(&mut r, "VICTORY_MENU_FG_TYPE", "fsr");
                put(&mut r, "VICTORY_MENU_FRAMEGEN", "0");
                put(&mut r, "VICTORY_VRS", "soft");
            }
            (Vendor::Unknown, _) => {}
        }
        r
    }
}

fn vendor_of(id: u32, name: &str) -> Vendor {
    match id {
        0x10DE => return Vendor::Nvidia,
        0x1002 | 0x1022 => return Vendor::Amd,
        0x8086 => return Vendor::Intel,
        _ => {}
    }
    let n = name.to_ascii_uppercase();
    if ["NVIDIA", "GEFORCE", "RTX", "GTX"].iter().any(|k| n.contains(k)) {
        Vendor::Nvidia
    } else if ["AMD", "RADEON"].iter().any(|k| n.contains(k)) {
        Vendor::Amd
    } else if ["INTEL", "ARC"].iter().any(|k| n.contains(k)) {
        Vendor::Intel
    } else {
        match get("VICTORY_GPU_VENDOR").to_ascii_uppercase().as_str() {
            "NVIDIA" => Vendor::Nvidia,
            "AMD" => Vendor::Amd,
            "INTEL" => Vendor::Intel,
            _ => Vendor::Unknown,
        }
    }
}

/// Name, vendor id and dedicated memory in MB of a hardware adapter.
fn adapter_facts(adapter: &IDXGIAdapter1) -> Option<(String, u32, u64)> {
    // SAFETY: a plain DXGI query.
    let desc = unsafe { adapter.GetDesc1() }.ok()?;
    let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..end]);
    let upper = name.to_ascii_uppercase();
    if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
        || desc.VendorId == 0x1414
        || upper.contains("MICROSOFT BASIC")
    {
        return None;
    }
    Some((name, desc.VendorId, desc.DedicatedVideoMemory as u64 / (1024 * 1024)))
}

fn total_ram_gb() -> u32 {
    // SAFETY: zeroed plain-data struct whose length field is set before the call.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a valid out pointer.
    if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
        ((status.ullTotalPhys + (1 << 29)) >> 30) as u32
    } else {
        0
    }
}

fn detect_hw(device: Option<&IDXGIAdapter1>) -> HwProfile {
    let mut best = device.and_then(adapter_facts);
    if best.is_none()
        // SAFETY: plain DXGI factory and adapter enumeration.
        && let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }
    {
        let mut i = 0;
        // SAFETY: as above.
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(i) } {
            i += 1;
            if let Some(facts) = adapter_facts(&adapter)
                && best.as_ref().is_none_or(|b| facts.2 > b.2)
            {
                best = Some(facts);
            }
        }
    }
    let (name, id, vram) = best.unwrap_or_else(|| ("UNKNOWN GPU".to_owned(), 0, 0));
    let threads = std::thread::available_parallelism().map_or(0, |n| n.get() as u32);
    HwProfile::new(&name, vendor_of(id, &name), vram, threads, total_ram_gb())
}

fn hw(host: &Host) -> &'static HwProfile {
    static HW: OnceLock<HwProfile> = OnceLock::new();
    HW.get_or_init(|| {
        let device = host.adapter.as_ref().and_then(|a| a.cast::<IDXGIAdapter1>().ok());
        detect_hw(device.as_ref())
    })
}

// ---- pixels on the card -----------------------------------------------------------------------

struct Buffers {
    size: (u32, u32),
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
    used: bool,
    scratch: Vec<u8>,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, size: (u32, u32), format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let pitch = (size.0 * scale * bytes_per_pixel(format)? as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(size.1 * scale);
        let uploads = (0..UPLOADS)
            .map(|_| host.upload_buffer(bytes))
            .collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut card,
                )
                .ok()?;
        }
        Some(Buffers {
            size,
            format,
            scale,
            pitch,
            uploads,
            card: card?,
            turn: 0,
            fresh: false,
            used: false,
            scratch: Vec::new(),
        })
    }

    /// Uploads a picture no larger than the buffers' size, at their top-left.
    fn write(&mut self, canvas: &Canvas) {
        if canvas.w > self.size.0 || canvas.h > self.size.1 {
            return;
        }
        let used = canvas.render(self.format, self.scale, self.pitch as usize, &mut self.scratch);
        if used == 0 {
            return;
        }
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer at least as large as the picture.
        unsafe {
            std::ptr::copy_nonoverlapping(self.scratch.as_ptr(), self.uploads[self.turn].1, used);
        }
        self.fresh = true;
    }

    fn copy(
        &mut self,
        list: &ID3D12GraphicsCommandList,
        back: &ID3D12Resource,
        at: (u32, u32),
        clip: (u32, u32),
        (width, height): (u32, u32),
    ) {
        if at.0 >= width || at.1 >= height {
            return;
        }
        let w = clip.0.min(width - at.0);
        let h = clip.1.min(height - at.1);
        let full = (self.size.0 * self.scale, self.size.1 * self.scale);
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut self.fresh) {
                if std::mem::replace(&mut self.used, true) {
                    list.ResourceBarrier(&[transition(
                        &self.card,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
                list.CopyResource(&self.card, &self.uploads[self.turn].0);
                list.ResourceBarrier(&[transition(
                    &self.card,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&self.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: self.format,
                            Width: full.0,
                            Height: full.1,
                            Depth: 1,
                            RowPitch: self.pitch,
                        },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let part = D3D12_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: w,
                bottom: h,
                back: 1,
            };
            list.CopyTextureRegion(&to, at.0, at.1, 0, &from, Some(&part));
        }
    }
}

fn line_canvas(text: &str) -> Canvas {
    let mut c = Canvas::new((Canvas::text_width(text) + 10) as u32, 13);
    c.clear(BG);
    c.frame(0, 0, c.w as i32, c.h as i32, FRAME);
    c.text(5, 3, text, CYAN);
    c
}

// ---- the menu -----------------------------------------------------------------------------------

pub(super) struct Menu {
    values: Vec<String>,
    started: Vec<String>,
    /// Snapshot of `values` saved right before applying a Graphics Preset so `[ UNDO PRESET ]` restores them.
    preset_backup: Option<Vec<String>>,
    unlocker: bool,
    unlocker_started: bool,
    tab: Tab,
    /// The selected row of the tab.
    at: usize,
    /// First visible row: moves with the scrollbar, wheel, and the selection leaving the window.
    top: usize,
    geom: Option<Geom>,
    /// Window origin on the back buffer once dragged; centred until then.
    pos: Option<(u32, u32)>,
    note: String,
    changed: bool,
    painted: Option<String>,
    hover: Option<Target>,
    hover_row: Option<usize>,
    drag: Drag,
    capture: Option<Capture>,
    /// Input right after a rebind is ignored: the key or click that bound would act on the menu too.
    quiet_until: Option<Instant>,
    hw: Option<&'static HwProfile>,
    rec: Rec,
    canvas: Canvas,
    buffers: Option<Buffers>,
    failed: bool,
    /// Where tests keep the saved files.
    dir: Option<PathBuf>,
}

impl Menu {
    pub(super) fn new() -> Menu {
        let _ = keys();
        let _ = mouse();
        if std::env::var_os("VICTORY_MENU_OPEN").is_some_and(|v| v == "1") {
            crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        }
        Menu::blank()
    }

    fn blank() -> Menu {
        let values: Vec<String> = ITEMS.iter().map(|i| get(i.var)).collect();
        let unlocker = get("VICTORY_DLSS_UNLOCKER").trim() == "1";
        Menu {
            started: values.clone(),
            values,
            preset_backup: None,
            unlocker,
            unlocker_started: unlocker,
            tab: Tab::Graphics,
            at: 0,
            top: 0,
            geom: None,
            pos: None,
            note: String::new(),
            changed: true,
            painted: None,
            hover: None,
            hover_row: None,
            drag: Drag::None,
            capture: None,
            quiet_until: None,
            hw: None,
            rec: Rec::new(),
            canvas: Canvas::default(),
            buffers: None,
            failed: false,
            dir: None,
        }
    }

    fn open() -> bool {
        crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed)
    }

    fn set_hw(&mut self, hw: &'static HwProfile) {
        self.hw = Some(hw);
        self.rec = hw.recommended();
        self.changed = true;
    }

    fn rec_for(&self, var: &str) -> Option<&'static str> {
        self.rec.iter().find(|(v, _)| *v == var).map(|(_, val)| *val)
    }

    fn is_rtx_20_30(&self) -> bool {
        if let Some(hw) = self.hw {
            let g = hw.name.to_ascii_uppercase();
            if g.contains("RTX 20") || g.contains("RTX 30") {
                return true;
            }
        }
        false
    }

    /// The compact DLSS Unlocker checkbox is hidden by default and appears right
    /// beside FRAME GEN ENGINE only when NVIDIA DLSS is selected on RTX 20/30 GPUs.
    fn show_unlocker_check(&self) -> bool {
        let Some(fg_i) = ITEMS.iter().position(|it| it.var == "VICTORY_MENU_FG_TYPE") else {
            return false;
        };
        if !self.values[fg_i].eq_ignore_ascii_case("dlss") {
            return false;
        }
        self.is_rtx_20_30() || self.unlocker
    }

    fn toggle_unlocker(&mut self) {
        self.unlocker = !self.unlocker;
        let val = if self.unlocker { "1" } else { "0" };
        if !cfg!(test) {
            // SAFETY: single-key env update for F1 menu state.
            unsafe {
                std::env::set_var("VICTORY_DLSS_UNLOCKER", val);
            }
        }
        self.note = if self.unlocker {
            "DLSS UNLOCKER ON - CLICK APPLY & RESTART".to_owned()
        } else {
            "DLSS UNLOCKER OFF - CLICK APPLY & RESTART".to_owned()
        };
        self.changed = true;
    }

    fn close_menu(&mut self) {
        crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
        refresh_cursor();
        self.drag = Drag::None;
        self.capture = None;
        self.note.clear();
        self.changed = true;
    }

    fn switch_tab(&mut self, tab: Tab) {
        self.tab = tab;
        self.at = 0;
        self.top = 0;
        self.drag = Drag::None;
        self.capture = None;
    }

    // -- values

    fn set_index(&mut self, i: usize, idx: usize) {
        let item = &ITEMS[i];
        let idx = idx.min(item.values.len() - 1);
        if index_of(item, &self.values[i]) == Some(idx) {
            return;
        }
        self.values[i] = item.values[idx].0.to_owned();
        if live(item) {
            self.apply_live(i);
            self.note = "APPLIED LIVE (APPLY SAVES FOR NEXT START)".to_owned();
        } else {
            self.note.clear();
        }
    }

    /// Checkboxes toggle; sliders step and stop at their ends.
    fn change(&mut self, i: usize, step: isize) {
        let item = &ITEMS[i];
        let now = index_of(item, &self.values[i]);
        let next = if is_bool(item) {
            let on = checked_idx(item);
            if now == Some(on) { 1 - on } else { on }
        } else {
            match now {
                None => if step > 0 { 0 } else { item.values.len() - 1 },
                Some(x) => (x as isize + step).clamp(0, item.values.len() as isize - 1) as usize,
            }
        };
        self.set_index(i, next);
    }

    /// Steps forward and wraps round (Enter).
    fn cycle(&mut self, i: usize) {
        let n = ITEMS[i].values.len();
        let next = index_of(&ITEMS[i], &self.values[i]).map_or(0, |x| (x + 1) % n);
        self.set_index(i, next);
    }

    fn apply_live(&mut self, i: usize) {
        if cfg!(test) {
            return;
        }
        let var = ITEMS[i].var;
        let value = &self.values[i];
        // SAFETY: live variables are read on demand; Windows locks its env block.
        unsafe {
            if value.is_empty() {
                std::env::remove_var(var);
            } else {
                std::env::set_var(var, value);
            }
        }
        let _ = apply_live_var(var, value);
    }

    fn apply_recommended(&mut self) {
        for (var, value) in self.rec.clone() {
            if let Some(i) = ITEMS.iter().position(|it| it.var == var)
                && let Some(idx) = index_of(&ITEMS[i], value)
            {
                self.set_index(i, idx);
            }
        }
        self.note = "APPLIED RECOMMENDED PROFILE FOR YOUR PC - CLICK APPLY TO SAVE".to_owned();
    }

    fn apply_preset(&mut self, p: usize) {
        let Some(preset) = PRESETS.get(p) else { return };
        if self.preset_backup.is_none() {
            self.preset_backup = Some(self.values.clone());
        }
        for &(var, value) in preset.settings {
            if let Some(i) = ITEMS.iter().position(|it| it.var == var)
                && let Some(idx) = index_of(&ITEMS[i], value)
            {
                self.set_index(i, idx);
            }
        }
        self.note = format!("APPLIED {} - CLICK [ UNDO PRESET ] TO REVERT OR [ APPLY ] TO SAVE", preset.name);
        self.changed = true;
    }

    fn undo_preset(&mut self) {
        let Some(prev) = self.preset_backup.take() else {
            self.note = "NOTHING TO UNDO (NO PRESET APPLIED YET)".to_owned();
            self.changed = true;
            return;
        };
        for (i, val) in prev.into_iter().enumerate() {
            if i < self.values.len() && self.values[i] != val {
                self.values[i] = val;
                if live(&ITEMS[i]) {
                    self.apply_live(i);
                }
            }
        }
        self.note = "RESTORED PREVIOUS SETTINGS (BEFORE PRESET)".to_owned();
        self.changed = true;
    }

    fn preset_matches(&self, p: usize) -> bool {
        let Some(preset) = PRESETS.get(p) else { return false };
        preset.settings.iter().all(|&(var, value)| {
            ITEMS
                .iter()
                .position(|it| it.var == var)
                .is_some_and(|i| self.values[i].eq_ignore_ascii_case(value))
        })
    }

    // -- files

    fn settings_file(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.dir {
            return Some(dir.join("victory-settings.txt"));
        }
        if let Some(p) = std::env::var_os("VICTORY_MENU_FILE") {
            return Some(PathBuf::from(p));
        }
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("victory-settings.txt")))
    }

    fn save_controls(&self) -> Result<(), String> {
        match &self.dir {
            Some(dir) => controls::save_controls_to(&dir.join("victory-controls.txt")),
            None => controls::save_controls_file().map(|_| ()),
        }
    }

    fn save(&mut self) -> bool {
        let Some(path) = self.settings_file() else {
            self.note = "NO SETTINGS FILE PATH".to_owned();
            return false;
        };
        let existing = std::fs::read_to_string(&path).unwrap_or_default();
        let mut preserved_lines: Vec<String> = Vec::new();
        let mut kept: Vec<(String, String)> = Vec::new();
        for raw in existing.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                if !trimmed.starts_with("# Saved by the VIctory-Hydra F1 menu") {
                    preserved_lines.push(raw.to_owned());
                }
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let k = k.trim();
                let v = v.trim();
                if k.starts_with("VICTORY_") {
                    if !v.is_empty() {
                        kept.retain(|(ek, _)| ek != k);
                        kept.push((k.to_owned(), v.to_owned()));
                    }
                    continue;
                }
            }
            preserved_lines.push(raw.to_owned());
        }
        for (i, item) in ITEMS.iter().enumerate() {
            if self.values[i] == self.started[i] {
                continue;
            }
            kept.retain(|(k, _)| k != item.var);
            if !self.values[i].is_empty() {
                kept.push((item.var.to_owned(), self.values[i].clone()));
            }
        }
        if self.unlocker != self.unlocker_started {
            kept.retain(|(k, _)| k != "VICTORY_DLSS_UNLOCKER");
            kept.push((
                "VICTORY_DLSS_UNLOCKER".to_owned(),
                if self.unlocker { "1" } else { "0" }.to_owned(),
            ));
        }
        let mut text = String::from(
            "# Saved by the VIctory-Hydra F1 menu; loaded automatically at startup.\r\n",
        );
        for line in &preserved_lines {
            text.push_str(line);
            text.push_str("\r\n");
        }
        for (k, v) in &kept {
            text.push_str(&format!("{k}={v}\r\n"));
        }
        match write_settings_atomic(&path, text.as_bytes()) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "settings menu: saved");
                self.started = self.values.clone();
                self.unlocker_started = self.unlocker;
                self.note = "SAVED TO VICTORY-SETTINGS.TXT".to_owned();
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "settings menu: not saved");
                self.note = "COULD NOT SAVE SETTINGS FILE".to_owned();
                false
            }
        }
    }

    /// Applies the live changes and saves settings and controls without restarting.
    fn apply(&mut self) -> bool {
        let unlocker_restart = self.unlocker != self.unlocker_started;
        let restart_needed = unlocker_restart
            || ITEMS
                .iter()
                .enumerate()
                .any(|(i, it)| self.values[i] != self.started[i] && !live(it));
        for i in 0..ITEMS.len() {
            if self.values[i] != self.started[i] && live(&ITEMS[i]) {
                self.apply_live(i);
            }
        }
        let settings = self.save();
        let controls = self.save_controls();
        if !settings {
            return false;
        }
        if let Err(e) = controls {
            tracing::warn!(error = %e, "settings menu: controls not saved");
            self.note = "COULD NOT SAVE CONTROLS FILE".to_owned();
            return false;
        }
        self.note = if restart_needed {
            "SAVED (RESTART NEEDED FOR RAGE9/DLSS)"
        } else {
            "SAVED SETTINGS + CONTROLS"
        }
        .to_owned();
        true
    }

    fn restart(&mut self) {
        let cmdline = if let Some(play) = std::env::var_os("VICTORY_MENU_PLAY") {
            let play = play.to_string_lossy();
            let args = get("VICTORY_MENU_ARGS");
            if play.to_ascii_lowercase().ends_with(".ps1") {
                let escaped = play.replace('\'', "''");
                let ps = format!("Start-Sleep 2; & '{escaped}' {args}");
                format!(
                    "powershell.exe -NoProfile -ExecutionPolicy Bypass -Command \"{}\"",
                    ps.replace('"', "\\\"")
                )
            } else {
                format!("cmd.exe /c \"timeout /t 2 /nobreak >nul && call \"\"{play}\"\" {args}\"")
            }
        } else if let Ok(exe) = std::env::current_exe() {
            let mut joined = format!("\"{}\"", exe.display());
            for a in std::env::args_os().skip(1) {
                let s = a.to_string_lossy();
                if s.contains(' ') {
                    joined.push_str(&format!(" \"{s}\""));
                } else {
                    joined.push_str(&format!(" {s}"));
                }
            }
            format!("cmd.exe /c \"timeout /t 2 /nobreak >nul && {joined}\"")
        } else {
            self.note = "SAVED. RESTART THE LAUNCHER YOURSELF".to_owned();
            return;
        };

        match new_console(&cmdline) {
            Ok(()) => {
                tracing::info!(cmdline, "settings menu: restarting");
                // SAFETY: immediate termination avoids Streamline DLL unload deadlocks.
                unsafe {
                    use windows_sys::Win32::System::Threading::{
                        GetCurrentProcess, TerminateProcess,
                    };
                    TerminateProcess(GetCurrentProcess(), 0);
                }
                std::process::exit(0);
            }
            Err(e) => {
                tracing::warn!(error = %e, "settings menu: restart failed");
                self.note = "SAVED, BUT RESTART FAILED".to_owned();
            }
        }
    }

    // -- controls

    fn start_capture(&mut self, action: usize, slot: usize) {
        self.capture = Some(Capture { action, slot, wait_release: true, held: [true; 256] });
        self.note.clear();
        self.changed = true;
    }

    fn cancel_capture(&mut self) {
        self.capture = None;
        controls::SUPPRESS_ESCAPE_UNTIL_UP.store(true, Ordering::Release);
        self.note = "REBIND CANCELLED".to_owned();
        self.changed = true;
    }

    fn set_key(&mut self, action: usize, slot: usize, vk: u8) {
        controls::set_binding_slot(Action::ALL[action], slot, vk);
        self.note = match self.save_controls() {
            Ok(()) => format!("{} = {} (SAVED)", Action::ALL[action].label(), controls::vk_name(vk)),
            Err(_) => "COULD NOT SAVE CONTROLS FILE".to_owned(),
        };
        self.changed = true;
    }

    /// Looks for a newly pressed key or mouse button for the action being rebound.
    fn poll_capture(&mut self, down: &dyn Fn(u8) -> bool) {
        let Some(mut cap) = self.capture else { return };
        if cap.wait_release {
            for vk in 1..=0xFEu8 {
                cap.held[usize::from(vk)] = down(vk);
            }
            cap.wait_release = down(0x01);
            self.capture = Some(cap);
            return;
        }
        for vk in 1..=0xFEu8 {
            let now = down(vk);
            let was = std::mem::replace(&mut cap.held[usize::from(vk)], now);
            if now && !was && bindable(vk) {
                self.capture = None;
                self.quiet_until = Some(Instant::now() + Duration::from_millis(250));
                self.set_key(cap.action, cap.slot, vk);
                return;
            }
        }
        self.capture = Some(cap);
    }

    fn reset_keys(&mut self) {
        controls::reset_gta5_defaults();
        self.note = match self.save_controls() {
            Ok(()) => "GTA 5 DEFAULT CONTROLS RESTORED (SAVED)".to_owned(),
            Err(_) => "COULD NOT SAVE CONTROLS FILE".to_owned(),
        };
    }

    // -- mouse

    fn scroll(&mut self, delta: isize) {
        let max = rows(self.tab).len().saturating_sub(VISIBLE);
        self.top = (self.top as isize + delta).clamp(0, max as isize) as usize;
    }

    fn row_at(&self, lx: i32, ly: i32) -> Option<usize> {
        if lx < LIST_X || lx >= LIST_R || ly < LIST_Y || ly >= LIST_Y + LIST_H {
            return None;
        }
        let row = self.top + ((ly - LIST_Y) / ROW_H) as usize;
        (row < rows(self.tab).len()).then_some(row)
    }

    fn target_at(&self, lx: i32, ly: i32) -> Option<Target> {
        if lx < 0 || ly < 0 || lx >= WIN_W || ly >= WIN_H {
            return None;
        }
        if close_rect().has(lx, ly) {
            return Some(Target::Close);
        }
        if apply_top_rect().has(lx, ly) {
            return Some(Target::ApplyTop);
        }
        if ly < HEADER_H {
            return Some(Target::Title);
        }
        for (t, _) in TABS {
            if tab_rect(t).has(lx, ly) {
                return Some(Target::Tab(t));
            }
        }
        for (f, _, r) in foot_buttons(self.tab) {
            if r.has(lx, ly) {
                return Some(Target::Foot(f));
            }
        }
        let all = rows(self.tab);
        if lx >= SB_X && lx < SB_X + SB_W && ly >= LIST_Y && ly < LIST_Y + LIST_H {
            if ly < LIST_Y + SB_W {
                return Some(Target::Up);
            }
            if ly >= LIST_Y + LIST_H - SB_W {
                return Some(Target::Down);
            }
            if all.len() <= VISIBLE {
                return None;
            }
            let (ty, th) = thumb(all.len(), self.top);
            return Some(if ly < ty {
                Target::Page(-1)
            } else if ly >= ty + th {
                Target::Page(1)
            } else {
                Target::Thumb
            });
        }
        let row = self.row_at(lx, ly)?;
        let ry = LIST_Y + (row - self.top) as i32 * ROW_H;
        match all[row] {
            Row::Item(i) => {
                let item = &ITEMS[i];
                if item.var == "VICTORY_MENU_FG_TYPE"
                    && self.show_unlocker_check()
                    && R::new(REC_X - 6, ry + 1, LIST_R - (REC_X - 6) - 2, ROW_H - 2).has(lx, ly)
                {
                    return Some(Target::UnlockerCheck);
                }
                if is_bool(item) {
                    return (lx >= LABEL_X && lx < REC_X - 4).then_some(Target::Check(i));
                }
                if R::new(WIDGET_X, ry + 2, STEP_W, CHECK).has(lx, ly) {
                    Some(Target::Minus(i))
                } else if R::new(PLUS_X, ry + 2, STEP_W, CHECK).has(lx, ly) {
                    Some(Target::Plus(i))
                } else if lx >= TRACK_X - 2 && lx < TRACK_X + TRACK_W + 2 {
                    Some(Target::Track(i, slider_index(item.values.len(), lx)))
                } else {
                    None
                }
            }
            Row::Preset(p) => (lx >= LIST_X && lx < LIST_R).then_some(Target::Preset(p)),
            Row::Action(a) => (0..2)
                .find(|&slot| pill_rect(ry, slot).has(lx, ly))
                .map(|slot| Target::Pill(a, slot)),
        }
    }

    fn press(&mut self, m: &Mouse) {
        let Some(geom) = self.geom else { return };
        let Some((lx, ly)) = geom.to_logical(m) else { return };
        if let Some(row) = self.row_at(lx, ly) {
            self.at = row;
        }
        let Some(target) = self.target_at(lx, ly) else { return };
        let total = rows(self.tab).len();
        match target {
            Target::Title => {
                if let Some((bx, by)) = geom.to_back(m) {
                    self.drag = Drag::Window { dx: bx - i64::from(geom.at.0), dy: by - i64::from(geom.at.1) };
                }
            }
            Target::Close => self.close_menu(),
            Target::ApplyTop | Target::Foot(Foot::Apply) => {
                self.apply();
            }
            Target::Foot(Foot::Restart) => {
                if self.apply() {
                    self.restart();
                }
            }
            Target::Foot(Foot::Default) => self.apply_recommended(),
            Target::Foot(Foot::UndoPreset) => self.undo_preset(),
            Target::Foot(Foot::ResetKeys) => self.reset_keys(),
            Target::Tab(t) => self.switch_tab(t),
            Target::Check(i) | Target::Plus(i) => self.change(i, 1),
            Target::Minus(i) => self.change(i, -1),
            Target::Track(i, idx) => {
                self.set_index(i, idx);
                self.drag = Drag::Slider(i);
            }
            Target::Preset(p) => self.apply_preset(p),
            Target::UnlockerCheck => self.toggle_unlocker(),
            Target::Pill(a, slot) => self.start_capture(a, slot),
            Target::Up => self.scroll(-1),
            Target::Down => self.scroll(1),
            Target::Page(d) => self.scroll(isize::from(d) * VISIBLE as isize),
            Target::Thumb => {
                let (ty, _) = thumb(total, self.top);
                self.drag = Drag::Thumb { grab: ly - ty };
            }
        }
    }

    fn drag_to(&mut self, m: &Mouse) {
        let Some(geom) = self.geom else { return };
        match self.drag {
            Drag::None => {}
            Drag::Window { dx, dy } => {
                let Some((bx, by)) = geom.to_back(m) else { return };
                let max = geom.max_at();
                let at = (
                    (bx - dx).clamp(0, i64::from(max.0)) as u32,
                    (by - dy).clamp(0, i64::from(max.1)) as u32,
                );
                self.pos = Some(at);
                if let Some(g) = &mut self.geom {
                    g.at = at;
                }
            }
            Drag::Thumb { grab } => {
                let Some((_, ly)) = geom.to_logical(m) else { return };
                let total = rows(self.tab).len();
                let max_top = total.saturating_sub(VISIBLE) as i32;
                let (_, th) = thumb(total, 0);
                let span = LIST_H - 2 * SB_W - th;
                if span > 0 && max_top > 0 {
                    let off = (ly - grab - (LIST_Y + SB_W)).clamp(0, span);
                    self.top = ((off * max_top + span / 2) / span) as usize;
                }
            }
            Drag::Slider(i) => {
                let Some((lx, _)) = geom.to_logical(m) else { return };
                self.set_index(i, slider_index(ITEMS[i].values.len(), lx));
            }
        }
    }

    fn mouse_event(&mut self, m: Mouse) {
        match m.what {
            Click::Wheel(travel) => {
                let steps = (travel / 120).clamp(-3, 3);
                let steps = if steps == 0 { travel.signum() } else { steps };
                self.scroll(-steps as isize);
            }
            Click::Move => {
                self.drag_to(&m);
                let (target, row) = match self.geom.and_then(|g| g.to_logical(&m)) {
                    Some((lx, ly)) if self.drag == Drag::None => (self.target_at(lx, ly), self.row_at(lx, ly)),
                    _ => (None, None),
                };
                if self.drag == Drag::None && (target, row) != (self.hover, self.hover_row) {
                    self.hover = target;
                    self.hover_row = row;
                    self.changed = true;
                }
                if self.drag != Drag::None {
                    self.changed = true;
                }
                return;
            }
            Click::LeftUp => self.drag = Drag::None,
            _ if self.capture.is_some() => return,
            Click::Left => self.press(&m),
            Click::Right => {
                let Some((lx, ly)) = self.geom.and_then(|g| g.to_logical(&m)) else { return };
                match self.target_at(lx, ly) {
                    Some(Target::Pill(a, slot)) => self.set_key(a, slot, 0),
                    Some(Target::Check(i) | Target::Minus(i) | Target::Track(i, _) | Target::Plus(i)) => {
                        self.change(i, -1);
                    }
                    _ => {}
                }
            }
        }
        self.changed = true;
    }

    // -- keys

    fn key(&mut self, vk: u16) {
        let all = rows(self.tab);
        let total = all.len();
        match vk {
            VK_UP => self.at = (self.at + total - 1) % total,
            VK_DOWN => self.at = (self.at + 1) % total,
            VK_LEFT | VK_RIGHT => {
                if let Some(&Row::Item(i)) = all.get(self.at) {
                    self.change(i, if vk == VK_LEFT { -1 } else { 1 });
                }
            }
            VK_RETURN => match all.get(self.at) {
                Some(&Row::Item(i)) => self.cycle(i),
                Some(&Row::Preset(p)) => self.apply_preset(p),
                Some(&Row::Action(a)) => self.start_capture(a, 0),
                None => {}
            },
            VK_TAB => self.switch_tab(match self.tab {
                Tab::Graphics => Tab::Presets,
                Tab::Presets => Tab::Controls,
                Tab::Controls => Tab::Graphics,
            }),
            _ => {}
        }
        self.follow(total);
    }

    /// Keeps the selected row inside the visible window of rows.
    fn follow(&mut self, total: usize) {
        if self.at < self.top {
            self.top = self.at;
        } else if self.at >= self.top + VISIBLE {
            self.top = self.at + 1 - VISIBLE;
        }
        self.top = self.top.min(total.saturating_sub(VISIBLE));
    }

    pub(super) fn frame(&mut self) {
        let pressed = std::mem::take(&mut *keys().lock().unwrap_or_else(|e| e.into_inner()));
        let clicks = std::mem::take(&mut *mouse().lock().unwrap_or_else(|e| e.into_inner()));
        if pressed.is_empty() && clicks.is_empty() && self.capture.is_none() {
            return;
        }
        let quiet = self.quiet_until.is_some_and(|t| Instant::now() < t);
        for vk in pressed {
            let open = Self::open();
            if vk == VK_F1 {
                crate::SETTINGS_MENU_OPEN.store(!open, Ordering::Relaxed);
                refresh_cursor();
                self.drag = Drag::None;
                self.capture = None;
                self.note.clear();
                self.changed = true;
                continue;
            }
            if !open {
                continue;
            }
            if vk == VK_ESCAPE {
                if self.capture.is_some() {
                    self.cancel_capture();
                } else {
                    self.close_menu();
                    controls::SUPPRESS_ESCAPE_UNTIL_UP.store(true, Ordering::Release);
                }
                continue;
            }
            if quiet || self.capture.is_some() {
                continue;
            }
            self.key(vk);
            self.changed = true;
        }
        if !Self::open() {
            self.drag = Drag::None;
            return;
        }
        for m in clicks {
            if quiet && matches!(m.what, Click::Left | Click::Right) {
                continue;
            }
            self.mouse_event(m);
        }
        if self.capture.is_some() && ours_foreground() {
            // SAFETY: a plain query.
            self.poll_capture(&|vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0);
            self.changed = true;
        }
    }

    // -- painting

    fn status(&self) -> (String, u32) {
        if let Some(cap) = &self.capture {
            let which = if cap.slot == 0 { "PRIMARY" } else { "SECONDARY" };
            return (
                format!("PRESS KEY OR MOUSE... (ESC CANCEL)  {which}: {}", Action::ALL[cap.action].label()),
                GOLD,
            );
        }
        if self.note.is_empty() {
            return ("CYAN DOT = CHANGED  -  APPLY SAVES  -  RESTART-TAGGED NEEDS A RESTART".to_owned(), DIM);
        }
        let colour = if self.note.starts_with("COULD NOT") {
            RED_TEXT
        } else if self.note.starts_with("SAVED") {
            GREEN_TEXT
        } else {
            CYAN
        };
        (self.note.clone(), colour)
    }

    fn button(&self, c: &mut Canvas, r: R, label: &str, target: Target, base: u32, hot: u32, ink: u32) {
        let bg = if self.hover == Some(target) { hot } else { base };
        c.pill(r.x, r.y, r.w, r.h, bg);
        c.text_centred(r.x, r.w, r.y + (r.h - 7) / 2, label, ink);
    }

    fn paint(&self, c: &mut Canvas) {
        c.clear(BG);
        c.frame(0, 0, WIN_W, WIN_H, FRAME);
        c.fill(1, 1, WIN_W - 2, HEADER_H - 1, HEADER_BG);
        c.fill(1, HEADER_H, WIN_W - 2, 1, BLUE_DIM);
        let x = c.text(10, 8, "VICTORY-HYDRA SETTINGS", CYAN);
        c.text(x + 12, 8, "F1 / ESC CLOSES", DIM);
        self.button(c, close_rect(), "[ X ]", Target::Close, RED, RED_HOT, WHITE);
        self.button(c, apply_top_rect(), "[ APPLY ]", Target::ApplyTop, BLUE, 0x3B82F6, WHITE);

        for (t, label) in TABS {
            let r = tab_rect(t);
            let active = t == self.tab;
            let bg = if active { ROW_HI } else if self.hover == Some(Target::Tab(t)) { BTN } else { HEADER_BG };
            c.pill(r.x, r.y, r.w, r.h, bg);
            if active {
                c.fill(r.x + 1, r.y + r.h - 2, r.w - 2, 2, CYAN);
            }
            c.text_centred(r.x, r.w, r.y + 5, label, if active { CYAN } else { DIM });
        }

        let line1 = match self.hw {
            Some(hw) => format!("PC: {} | {}T CPU | {}GB RAM", hw.summary(), hw.threads, hw.ram_gb),
            None => "PC: DETECTING...".to_owned(),
        };
        c.text(10, LEGEND_Y, &line1, TEXT);
        let y2 = LEGEND_Y + 10;
        match self.tab {
            Tab::Graphics => {
                let mut x = c.text(10, y2, "* = RECOMMENDED GOLDEN MIDDLE", GOLD);
                x = c.text(x, y2, "   ", DIM);
                x = c.text(x, y2, "[LIVE]", GREEN_TEXT);
                x = c.text(x, y2, " = INSTANT   ", DIM);
                x = c.text(x, y2, "[RESTART]", AMBER_TEXT);
                c.text(x, y2, " = NEXT LAUNCH", DIM);
            }
            Tab::Presets => {
                c.text(10, y2, "OPTIONAL GRAPHICS PRESETS - DOES NOT CHANGE YOUR SETTINGS UNLESS YOU CLICK ONE", GOLD);
            }
            Tab::Controls => {
                c.text(10, y2, "CLICK A KEY TO REBIND   RIGHT-CLICK = CLEAR   ESC = CANCEL   CHANGES SAVE AT ONCE", DIM);
            }
        }

        let all = rows(self.tab);
        for vis in 0..VISIBLE {
            let row = self.top + vis;
            let Some(&kind) = all.get(row) else { break };
            let ry = LIST_Y + vis as i32 * ROW_H;
            let selected = row == self.at;
            if selected || self.hover_row == Some(row) {
                c.fill(LIST_X, ry, LIST_R - LIST_X, ROW_H, ROW_HI);
            }
            if selected {
                c.fill(LIST_X, ry, 2, ROW_H, CYAN);
            }
            match kind {
                Row::Item(i) => self.paint_item(c, i, ry),
                Row::Preset(p) => self.paint_preset(c, p, ry),
                Row::Action(a) => self.paint_action(c, a, ry),
            }
        }
        self.paint_scrollbar(c, all.len());

        let (note, colour) = self.status();
        c.text(LIST_X, STATUS_Y, &clip(&note, ((WIN_W - 2 * LIST_X) / 6) as usize), colour);
        for (f, label, r) in foot_buttons(self.tab) {
            let (base, hot, ink) = match f {
                Foot::Default | Foot::ResetKeys => (GOLD, 0xFBBF24, DARK),
                Foot::UndoPreset => (RED, RED_HOT, WHITE),
                Foot::Apply => (BLUE, 0x3B82F6, WHITE),
                Foot::Restart => (AMBER, 0xF59E0B, WHITE),
            };
            self.button(c, r, label, Target::Foot(f), base, hot, ink);
        }
        c.text_centred(0, WIN_W, REPO_Y, REPO, DIM);
    }

    fn paint_item(&self, c: &mut Canvas, i: usize, ry: i32) {
        let item = &ITEMS[i];
        let value = &self.values[i];
        if *value != self.started[i] {
            c.fill(LIST_X + 6, ry + 6, 3, 3, CYAN);
        }
        c.text(LABEL_X, ry + 4, item.label, TEXT);
        let (badge, name) = if live(item) { (GREEN, "LIVE") } else { (AMBER, "RESTART") };
        c.pill(BADGE_X, ry + 2, BADGE_W, BADGE_H, badge);
        c.text_centred(BADGE_X, BADGE_W, ry + 4, name, WHITE);

        let idx = index_of(item, value);
        let shown = clip(&shown_value(item, value), 22);
        let rec_idx = self.rec_for(item.var).and_then(|rv| index_of(item, rv));
        if is_bool(item) {
            let on = idx == Some(checked_idx(item));
            let hot = self.hover == Some(Target::Check(i));
            let (edge, fill) = if on { (CYAN, BLUE) } else if hot { (CYAN, DARK) } else { (0x4B5B7A, DARK) };
            c.fill(WIDGET_X, ry + 2, CHECK, CHECK, edge);
            c.fill(WIDGET_X + 1, ry + 3, CHECK - 2, CHECK - 2, fill);
            if on {
                for (dx, dy) in [
                    (2, 5), (2, 6), (3, 6), (3, 7), (4, 7), (4, 8), (5, 7), (5, 6),
                    (6, 6), (6, 5), (7, 5), (7, 4), (8, 4), (8, 3),
                ] {
                    c.dot(WIDGET_X + dx, ry + 2 + dy, WHITE);
                }
            }
            c.text(WIDGET_X + CHECK + 5, ry + 4, &shown, if on { TEXT } else { DIM });
        } else {
            for (x, label, target) in [
                (WIDGET_X, "-", Target::Minus(i)),
                (PLUS_X, "+", Target::Plus(i)),
            ] {
                let bg = if self.hover == Some(target) { BTN_HOT } else { BTN };
                c.pill(x, ry + 2, STEP_W, CHECK, bg);
                c.text_centred(x, STEP_W, ry + 4, label, TEXT);
            }
            let n = item.values.len();
            let span = TRACK_W - THUMB_W;
            let pos = |k: usize| TRACK_X + span * k as i32 / (n - 1) as i32;
            c.fill(TRACK_X, ry + 5, TRACK_W, 5, TRACK);
            if let Some(k) = idx {
                c.fill(TRACK_X, ry + 6, pos(k) - TRACK_X + 1, 3, BLUE);
            }
            if let Some(k) = rec_idx {
                c.fill(pos(k) + THUMB_W / 2, ry + 11, 1, 3, GOLD);
            }
            let active = matches!(self.drag, Drag::Slider(d) if d == i);
            let ink = if idx.is_none() { DIM } else if active { WHITE } else { CYAN };
            c.fill(pos(idx.unwrap_or(0)), ry + 2, THUMB_W, CHECK, ink);
            c.text(VALUE_X, ry + 4, &shown, TEXT);
        }
        if item.var == "VICTORY_MENU_FG_TYPE" && self.show_unlocker_check() {
            let ux = REC_X - 4;
            let uy = ry + 3;
            let box_sz = 9;
            let hot = self.hover == Some(Target::UnlockerCheck);
            let (edge, fill) = if self.unlocker {
                (CYAN, GREEN)
            } else if hot {
                (CYAN, DARK)
            } else {
                (0x4B5B7A, DARK)
            };
            c.fill(ux, uy, box_sz, box_sz, edge);
            c.fill(ux + 1, uy + 1, box_sz - 2, box_sz - 2, fill);
            if self.unlocker {
                for (dx, dy) in [
                    (2, 4), (2, 5), (3, 5), (3, 6), (4, 6), (5, 5), (6, 4), (6, 3), (7, 3), (7, 2),
                ] {
                    c.dot(ux + dx, uy + dy, WHITE);
                }
            }
            let lbl = if self.unlocker {
                "RTX 20/30 UNLOCK (ON)"
            } else {
                "RTX 20/30 UNLOCK (6X)"
            };
            c.text(ux + box_sz + 4, ry + 4, lbl, if self.unlocker { GREEN_TEXT } else { CYAN });
        } else if let (Some(k), Some(_)) = (rec_idx, self.rec_for(item.var)) {
            let tag = format!("* REC: {}", short_label(item.values[k].1));
            if idx == Some(k) {
                c.pill(REC_X - 3, ry + 2, Canvas::text_width(&tag) + 7, BADGE_H, GOLD);
                c.text(REC_X, ry + 4, &tag, DARK);
            } else {
                c.text(REC_X, ry + 4, &tag, GOLD_DIM);
            }
        }
    }

    fn paint_preset(&self, c: &mut Canvas, p: usize, ry: i32) {
        let preset = &PRESETS[p];
        let active = self.preset_matches(p);
        let hot = self.hover == Some(Target::Preset(p));
        c.text(LABEL_X, ry + 4, preset.name, if active { GOLD } else { TEXT });
        let (badge_bg, badge_fg, badge_txt) = if active {
            (GREEN, WHITE, "ACTIVE")
        } else if hot {
            (BLUE, WHITE, "APPLY")
        } else {
            (BTN, CYAN, "APPLY")
        };
        c.pill(BADGE_X, ry + 2, BADGE_W, BADGE_H, badge_bg);
        c.text_centred(BADGE_X, BADGE_W, ry + 4, badge_txt, badge_fg);
        c.text(WIDGET_X, ry + 4, preset.summary, if active { TEXT } else { DIM });
    }

    fn paint_action(&self, c: &mut Canvas, a: usize, ry: i32) {
        let action = Action::ALL[a];
        c.text(LABEL_X, ry + 4, action.label(), TEXT);
        let (first, second) = controls::get_binding(action);
        for (slot, vk) in [first, second].into_iter().enumerate() {
            let r = pill_rect(ry, slot);
            let capturing = self.capture.is_some_and(|k| k.action == a && k.slot == slot);
            let bg = if capturing {
                0x4A3510
            } else if self.hover == Some(Target::Pill(a, slot)) {
                BTN_HOT
            } else {
                BTN
            };
            c.pill(r.x, r.y, r.w, r.h, bg);
            if capturing {
                c.frame(r.x, r.y, r.w, r.h, GOLD);
                c.text_centred(r.x, r.w, r.y + 2, "PRESS KEY...", GOLD);
            } else {
                let label = format!("[ {} ]", controls::vk_name(vk));
                c.text_centred(r.x, r.w, r.y + 2, &label, if vk == 0 { DIM } else if slot == 0 { CYAN } else { TEXT });
            }
        }
    }

    fn paint_scrollbar(&self, c: &mut Canvas, total: usize) {
        c.fill(SB_X, LIST_Y, SB_W, LIST_H, SB_BG);
        for (y, target, down) in [
            (LIST_Y, Target::Up, false),
            (LIST_Y + LIST_H - SB_W, Target::Down, true),
        ] {
            let bg = if self.hover == Some(target) { BTN_HOT } else { BTN };
            c.fill(SB_X + 1, y + 1, SB_W - 2, SB_W - 2, bg);
            let (cx, cy) = (SB_X + SB_W / 2, y + SB_W / 2);
            for k in 0..4 {
                let ty = if down { cy + 2 - k } else { cy - 2 + k };
                c.fill(cx - k, ty, 2 * k + 1, 1, TEXT);
            }
        }
        let (ty, th) = thumb(total, self.top);
        if total > VISIBLE {
            let active = self.hover == Some(Target::Thumb) || matches!(self.drag, Drag::Thumb { .. });
            c.pill(SB_X + 2, ty, SB_W - 4, th, if active { CYAN } else { BLUE });
            for k in -1..=1 {
                c.fill(SB_X + 4, ty + th / 2 + k * 3, SB_W - 8, 1, WHITE);
            }
        } else {
            c.pill(SB_X + 2, ty, SB_W - 4, th, TRACK);
        }
    }

    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        if self.failed {
            return;
        }
        let open = Self::open();
        let line = if open { None } else { fps_line() };
        if !open && line.is_none() {
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = ui_scale(width, height);
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.format, b.scale) != (format, scale))
        {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, (WIN_W as u32, WIN_H as u32), format, scale);
            self.failed = self.buffers.is_none();
            self.changed = true;
        }
        if open && self.hw.is_none() {
            self.set_hw(hw(host));
        }
        if self.painted != line {
            self.painted = line.clone();
            self.changed = true;
        }
        let mut fresh = None;
        if self.changed {
            self.changed = false;
            fresh = Some(match &line {
                Some(l) => line_canvas(l),
                None => {
                    let mut canvas = std::mem::take(&mut self.canvas);
                    if canvas.w == 0 {
                        canvas = Canvas::new(WIN_W as u32, WIN_H as u32);
                    }
                    self.paint(&mut canvas);
                    canvas
                }
            });
        }
        let Some(buffers) = &mut self.buffers else {
            return;
        };
        if let Some(canvas) = fresh {
            buffers.write(&canvas);
            if line.is_none() {
                self.canvas = canvas;
            }
        }
        let (w, h) = match &line {
            Some(l) => ((Canvas::text_width(l) as u32 + 10) * scale, 13 * scale),
            None => (WIN_W as u32 * scale, WIN_H as u32 * scale),
        };
        let (w, h) = (w.min(width), h.min(height));
        let at = if line.is_some() {
            (0, 0)
        } else {
            let max = Geom { at: (0, 0), scale, back: (width, height) }.max_at();
            let p = self.pos.unwrap_or((max.0 / 2, max.1 / 2));
            (p.0.min(max.0), p.1.min(max.1))
        };
        self.geom = line.is_none().then_some(Geom { at, scale, back: (width, height) });
        buffers.copy(&list.list, back, at, (w, h), (width, height));
    }
}

/// Whether a virtual key can be bound: the generic modifiers (the left/right ones are
/// polled instead), Esc (cancels) and F1 (the menu) cannot.
fn bindable(vk: u8) -> bool {
    !matches!(vk, 0x10..=0x12 | 0x15..=0x1B | 0x70 | 0xE5)
}

#[allow(dead_code)]
const NOTICE_FOR: Duration = Duration::from_secs(20);
#[allow(dead_code)]
const NOTICE_COLUMNS: usize = 54;

/// Top-center startup notice showing active GPU / Frame Generation engine for 20s.
#[allow(dead_code)]
pub(super) struct Notice {
    canvas: Canvas,
    since: Option<Instant>,
    buffers: Option<Buffers>,
    written: bool,
    done: bool,
}

#[allow(dead_code)]
impl Notice {
    pub(super) fn new() -> Notice {
        let lines: Vec<String> = crate::streamline::notice_at_start()
            .into_iter()
            .map(|l| clip(&l.to_ascii_uppercase(), NOTICE_COLUMNS))
            .collect();
        let columns = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u32;
        let mut canvas = Canvas::new(columns * 6 + 14, lines.len() as u32 * 10 + 8);
        if !lines.is_empty() {
            canvas.clear(BG);
            canvas.frame(0, 0, canvas.w as i32, canvas.h as i32, FRAME);
            canvas.fill(1, 1, 2, canvas.h as i32 - 2, BLUE);
            for (i, l) in lines.iter().enumerate() {
                canvas.text(8, 4 + i as i32 * 10, l, if i == 0 { CYAN } else { TEXT });
            }
        }
        Notice {
            done: lines.is_empty(),
            canvas,
            since: None,
            buffers: None,
            written: false,
        }
    }

    pub(super) fn draw(
        &mut self,
        host: &Host,
        list: &HostList,
        back: &ID3D12Resource,
        (width, height): (u32, u32),
        format: DXGI_FORMAT,
    ) {
        if self.done {
            return;
        }
        let since = *self.since.get_or_insert_with(Instant::now);
        if since.elapsed() > NOTICE_FOR {
            std::mem::forget(self.buffers.take());
            self.done = true;
            return;
        }
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = ui_scale(width, height);
        if self
            .buffers
            .as_ref()
            .is_none_or(|b| (b.format, b.scale) != (format, scale))
        {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, (self.canvas.w, self.canvas.h), format, scale);
            self.written = false;
            if self.buffers.is_none() {
                self.done = true;
                return;
            }
        }
        let Some(buffers) = &mut self.buffers else {
            return;
        };
        if !std::mem::replace(&mut self.written, true) {
            buffers.write(&self.canvas);
        }
        let (w, h) = (self.canvas.w * scale, self.canvas.h * scale);
        let at = (width.saturating_sub(w) / 2, 24 * scale);
        buffers.copy(&list.list, back, at, (w, h), (width, height));
    }
}

/// Atomically writes `data` to `path` via a sibling `.tmp` file + `MoveFileExW`
/// so a crash or kill mid-save can never truncate `victory-settings.txt`.
fn write_settings_atomic(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("txt.tmp");
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
        const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn MoveFileExW(src: *const u16, dst: *const u16, flags: u32) -> i32;
        }
        let src: Vec<u16> = tmp.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let dst: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: both pointers are NUL-terminated UTF-16 paths.
        if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
            let err = std::io::Error::last_os_error();
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&tmp, path)
    }
}

/// Applies one live-editable setting without calling `std::env::set_var`
/// (safe for both the F1 menu and the Hydra Control pipe thread).
/// Returns `Err("restart-only")` for startup-only `OnceLock` knobs and
/// `Err("unknown-var")` for unrecognized variables.
pub(crate) fn apply_live_var(var: &str, value: &str) -> Result<(), &'static str> {
    match var {
        "VICTORY_MENU_FPS" => {
            let fps: f64 = value.trim().parse().unwrap_or(0.0);
            let ms = if fps > 0.0 { 1000.0 / fps } else { 0.0 };
            crate::frame::set_interval_live(ms);
        }
        "VICTORY_REFLEX" => {
            if !crate::streamline::reflex_live() {
                return Err("restart-only");
            }
            let _ = crate::streamline::set_reflex_live(value);
        }
        "VICTORY_MENU_DLSS" => {
            if !crate::streamline::dlss_live() {
                return Err("restart-only");
            }
            crate::streamline::set_dlss_mode_live(value);
        }
        "VICTORY_DLSS_PRESET" => {
            if !crate::streamline::dlss_live() {
                return Err("restart-only");
            }
            crate::streamline::set_dlss_preset_live(value);
        }
        "VICTORY_MENU_FRAMEGEN" => {
            if !crate::streamline::framegen_live() {
                return Err("restart-only");
            }
            crate::streamline::set_framegen(value.parse().unwrap_or(0));
        }
        "VICTORY_AMBIENT" => crate::ambient::set_live(value),
        "VICTORY_AMBIENT_SPECULAR" => crate::ambient::set_specular_live(value),
        "VICTORY_AMBIENT_SPECULAR_ALPHA" => crate::ambient::set_specular_alpha_live(value != "0"),
        "VICTORY_AMBIENT_ONCE" => crate::ambient::set_once_live(value == "1"),
        "VICTORY_AMBIENT_AIR" => crate::ambient::set_air_live(value),
        "VICTORY_AMBIENT_CHROMA_SCRUB" => crate::ambient::set_chroma_scrub_live(value == "1"),
        "VICTORY_FPS_LINE" => {
            fps_line_on().store(value != "0", Ordering::Relaxed);
        }
        "VICTORY_PANEL" => {
            super::panel::shown().store(value == "1", Ordering::Relaxed);
        }
        "VICTORY_WC_NO_BACK" => crate::shadow::set_wc_no_back_live(value == "1"),
        "VICTORY_TEXTURE_NO_WAIT" => crate::texture::set_no_wait_live(value == "1"),
        "VICTORY_GPU_DETILE" => crate::gpudetile::set_live(value == "1"),
        "VICTORY_VRS" => {
            crate::vrs::set_live(value);
        }
        "VICTORY_KBM_GTA" => controls::set_kbm_gta_live(value != "0"),
        "VICTORY_MOUSE_AUTOLOCK" => controls::set_mouse_auto_lock_live(value != "0"),
        "VICTORY_MOUSE_SENS" => controls::set_mouse_sens_live(value),
        "VICTORY_MOUSE_INVERT_Y" => controls::set_mouse_invert_y_live(value == "1"),
        other => {
            if ITEMS.iter().any(|item| item.var == other)
                || matches!(
                    other,
                    "VICTORY_SHADER_OPT"
                        | "VICTORY_LDS_ANALYZE"
                        | "VICTORY_CARD_COMPARE_EVERY"
                        | "VICTORY_PORT_CONSTANTS"
                        | "VICTORY_CARD_TOUCHED"
                        | "VICTORY_LOAD_DLLS"
                        | "VICTORY_MODS_DIR"
                )
            {
                return Err("restart-only");
            }
            return Err("unknown-var");
        }
    }
    Ok(())
}

/// Lists all F1-tracked settings and whether each applies live without restart.
#[allow(dead_code)]
pub(crate) fn list_vars() -> Vec<(&'static str, bool)> {
    ITEMS.iter().map(|item| (item.var, live(item))).collect()
}

#[cfg(test)]
mod tests {
    use super::super::font::known;
    use super::*;

    const BACK: (u32, u32) = (1920, 1080);

    fn menu() -> Menu {
        let mut m = Menu::blank();
        m.geom = Some(Geom { at: (280, 230), scale: 2, back: BACK });
        m.pos = Some((280, 230));
        m
    }

    fn profile(name: &str, vendor: Vendor, vram_mb: u64, threads: u32) -> &'static HwProfile {
        Box::leak(Box::new(HwProfile::new(name, vendor, vram_mb, threads, 32)))
    }

    fn at(m: &Menu, lx: i32, ly: i32, what: Click) -> Mouse {
        let g = m.geom.unwrap();
        Mouse {
            what,
            x: (g.at.0 as i32) + lx * g.scale as i32 + 1,
            y: (g.at.1 as i32) + ly * g.scale as i32 + 1,
            w: BACK.0 as i32,
            h: BACK.1 as i32,
        }
    }

    fn click(m: &mut Menu, lx: i32, ly: i32) {
        let down = at(m, lx, ly, Click::Left);
        m.mouse_event(down);
        m.mouse_event(Mouse { what: Click::LeftUp, ..down });
    }

    fn row_y(vis: usize) -> i32 {
        LIST_Y + vis as i32 * ROW_H + 5
    }

    fn rect_centre(r: R) -> (i32, i32) {
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    fn value_of(m: &Menu, var: &str) -> String {
        m.values[ITEMS.iter().position(|i| i.var == var).unwrap()].clone()
    }

    #[test]
    fn every_label_and_glyph_has_a_picture() {
        let mut m = menu();
        m.set_hw(profile("NVIDIA GeForce RTX 3060", Vendor::Nvidia, 12288, 12));
        m.note = "APPLIED RECOMMENDED PROFILE FOR YOUR PC - CLICK APPLY TO SAVE".to_owned();
        for tab in [Tab::Graphics, Tab::Controls] {
            m.switch_tab(tab);
            let total = rows(tab).len();
            for top in 0..=total.saturating_sub(VISIBLE) {
                m.top = top;
                m.at = top;
                m.start_capture(0, 1);
                let mut canvas = Canvas::new(WIN_W as u32, WIN_H as u32);
                m.paint(&mut canvas);
                assert_eq!(canvas.missing, 0, "{tab:?} top {top}");
                m.capture = None;
            }
        }
        for item in ITEMS {
            for s in std::iter::once(item.label).chain(item.values.iter().map(|v| v.1)) {
                assert!(s.bytes().all(|c| c == b' ' || known(c)), "{s}");
            }
        }
        for action in Action::ALL {
            assert!(action.label().bytes().all(|c| c == b' ' || known(c)), "{}", action.label());
        }
        for vk in 0..=255u8 {
            assert!(controls::vk_name(vk).bytes().all(known), "{vk:#x}");
        }
        for (_, l) in TABS {
            assert!(l.bytes().all(|c| c == b' ' || known(c)));
        }
        assert!(controls::vk_name(0).bytes().all(known));
    }

    #[test]
    fn window_drag_moves_and_clamps() {
        let mut m = menu();
        let g = m.geom.unwrap();
        let press = at(&m, 300, 8, Click::Left);
        m.mouse_event(press);
        assert!(matches!(m.drag, Drag::Window { .. }));
        m.mouse_event(Mouse { x: press.x + 100, y: press.y + 50, what: Click::Move, ..press });
        assert_eq!(m.geom.unwrap().at, (380, 280));
        assert_eq!(m.pos, Some((380, 280)));
        let max = g.max_at();
        m.mouse_event(Mouse { x: 5000, y: 5000, what: Click::Move, ..press });
        assert_eq!(m.geom.unwrap().at, max);
        m.mouse_event(Mouse { x: -3000, y: -3000, what: Click::Move, ..press });
        assert_eq!(m.geom.unwrap().at, (0, 0));
        m.mouse_event(Mouse { what: Click::LeftUp, ..press });
        assert_eq!(m.drag, Drag::None);
    }

    #[test]
    fn clicks_follow_the_client_scaling() {
        let m = menu();
        let full = at(&m, 40, row_y(2), Click::Left);
        let half = Mouse { x: full.x / 2, y: full.y / 2, w: 960, h: 540, ..full };
        let g = m.geom.unwrap();
        let (a, b) = (g.to_logical(&full).unwrap(), g.to_logical(&half).unwrap());
        assert!((a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1);
    }

    #[test]
    fn scrollbar_works_without_a_wheel() {
        let mut m = menu();
        let total = rows(Tab::Graphics).len();
        assert!(total > VISIBLE);
        let max_top = total - VISIBLE;
        // Arrows.
        click(&mut m, SB_X + 5, LIST_Y + LIST_H - 4);
        assert_eq!(m.top, 1);
        click(&mut m, SB_X + 5, LIST_Y + 4);
        assert_eq!(m.top, 0);
        click(&mut m, SB_X + 5, LIST_Y + 4);
        assert_eq!(m.top, 0);
        // The empty track pages.
        click(&mut m, SB_X + 5, LIST_Y + LIST_H - SB_W - 2);
        assert_eq!(m.top, VISIBLE.min(max_top));
        click(&mut m, SB_X + 5, LIST_Y + SB_W + 1);
        assert_eq!(m.top, 0);
        // Dragging the thumb.
        let (ty, th) = thumb(total, 0);
        let press = at(&m, SB_X + 6, ty + 3, Click::Left);
        m.mouse_event(press);
        assert!(matches!(m.drag, Drag::Thumb { .. }));
        m.mouse_event(Mouse { y: press.y + 2000, what: Click::Move, ..press });
        assert_eq!(m.top, max_top);
        m.mouse_event(Mouse { y: press.y + 2 * (LIST_H - 2 * SB_W - th) / 2, what: Click::Move, ..press });
        assert!(m.top > 0 && m.top < max_top, "{}", m.top);
        m.mouse_event(Mouse { y: 0, what: Click::Move, ..press });
        assert_eq!(m.top, 0);
        m.mouse_event(Mouse { what: Click::LeftUp, ..press });
        assert_eq!(m.drag, Drag::None);
        // The wheel still scrolls.
        m.mouse_event(Mouse { what: Click::Wheel(-120), ..press });
        assert_eq!(m.top, 1);
    }

    #[test]
    fn checkboxes_toggle_on_click() {
        let mut m = menu();
        let (vis, i) = rows(Tab::Graphics)
            .iter()
            .take(VISIBLE)
            .enumerate()
            .find_map(|(v, r)| match r {
                Row::Item(i) if is_bool(&ITEMS[*i]) => Some((v, *i)),
                _ => None,
            })
            .expect("a visible checkbox");
        let before = m.values[i].clone();
        click(&mut m, WIDGET_X + 4, row_y(vis));
        assert_ne!(m.values[i], before);
        assert_eq!(index_of(&ITEMS[i], &m.values[i]), Some(checked_idx(&ITEMS[i])));
        click(&mut m, WIDGET_X + 20, row_y(vis));
        assert_eq!(index_of(&ITEMS[i], &m.values[i]), Some(1 - checked_idx(&ITEMS[i])));
        m.mouse_event(at(&m, WIDGET_X + 4, row_y(vis), Click::Right));
        assert_eq!(index_of(&ITEMS[i], &m.values[i]), Some(checked_idx(&ITEMS[i])));
    }

    #[test]
    fn sliders_step_and_jump() {
        let mut m = menu();
        let (vis, i) = rows(Tab::Graphics)
            .iter()
            .take(VISIBLE)
            .enumerate()
            .find_map(|(v, r)| match r {
                Row::Item(i) if !is_bool(&ITEMS[*i]) => Some((v, *i)),
                _ => None,
            })
            .expect("a visible slider");
        let n = ITEMS[i].values.len();
        m.values[i] = ITEMS[i].values[0].0.to_owned();
        let idx = |m: &Menu| index_of(&ITEMS[i], &m.values[i]).unwrap();
        click(&mut m, PLUS_X + 5, row_y(vis));
        assert_eq!(idx(&m), 1);
        click(&mut m, WIDGET_X + 5, row_y(vis));
        assert_eq!(idx(&m), 0);
        click(&mut m, WIDGET_X + 5, row_y(vis));
        assert_eq!(idx(&m), 0, "stops at the start");
        click(&mut m, TRACK_X + TRACK_W - 1, row_y(vis));
        assert_eq!(idx(&m), n - 1, "the end of the track");
        click(&mut m, PLUS_X + 5, row_y(vis));
        assert_eq!(idx(&m), n - 1, "stops at the end");
        // Dragging along the track.
        let press = at(&m, TRACK_X, row_y(vis), Click::Left);
        m.mouse_event(press);
        assert_eq!(idx(&m), 0);
        m.mouse_event(Mouse { x: press.x + 2 * (TRACK_W + 20), what: Click::Move, ..press });
        assert_eq!(idx(&m), n - 1);
        m.mouse_event(Mouse { what: Click::LeftUp, ..press });
        assert_eq!(m.drag, Drag::None);
    }

    #[test]
    fn buttons_tabs_and_defaults_work() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = menu();
        m.dir = Some(dir.path().to_path_buf());
        m.set_hw(profile("NVIDIA GeForce RTX 3060", Vendor::Nvidia, 12288, 12));

        let (_, label, r) = foot_buttons(Tab::Graphics)[0];
        assert!(label.contains("DEFAULT FOR YOUR PC"));
        let (x, y) = rect_centre(r);
        click(&mut m, x, y);
        assert!(m.note.starts_with("APPLIED RECOMMENDED"));
        assert_eq!(value_of(&m, "VICTORY_MENU_DLSS"), "performance");
        assert_eq!(value_of(&m, "VICTORY_LOW_SHADOWS"), "1");

        let (x, y) = rect_centre(apply_top_rect());
        click(&mut m, x, y);
        assert_eq!(m.note, "SAVED (RESTART NEEDED FOR RAGE9/DLSS)");
        let saved = std::fs::read_to_string(dir.path().join("victory-settings.txt")).unwrap();
        assert!(saved.contains("VICTORY_LOW_SHADOWS=1"), "{saved}");
        assert!(dir.path().join("victory-controls.txt").exists());
        click(&mut m, x, y);
        assert_eq!(m.note, "SAVED SETTINGS + CONTROLS");

        let (x, y) = rect_centre(tab_rect(Tab::Controls));
        click(&mut m, x, y);
        assert_eq!(m.tab, Tab::Controls);
        assert_eq!(rows(Tab::Controls).len(), 4 + Action::COUNT);
        assert!(foot_buttons(Tab::Controls)[0].1.contains("GTA 5 DEFAULTS"));
        let (x, y) = rect_centre(tab_rect(Tab::Graphics));
        click(&mut m, x, y);
        assert_eq!(m.tab, Tab::Graphics);

        crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        let (x, y) = rect_centre(close_rect());
        click(&mut m, x, y);
        assert!(!Menu::open());
    }

    #[test]
    fn rebinding_captures_clears_and_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = menu();
        m.dir = Some(dir.path().to_path_buf());
        m.switch_tab(Tab::Controls);
        let jump = Action::Jump as usize;
        // Row of the action on the Controls tab, scrolled into view.
        let row = rows(Tab::Controls).iter().position(|r| *r == Row::Action(jump)).unwrap();
        m.top = row.min(rows(Tab::Controls).len() - VISIBLE);
        let ry = LIST_Y + (row - m.top) as i32 * ROW_H;
        let (x, y) = rect_centre(pill_rect(ry, 1));
        click(&mut m, x, y);
        let cap = m.capture.expect("capture started");
        assert_eq!((cap.action, cap.slot), (jump, 1));

        // The click's own LMB is still down: nothing binds until it is released.
        m.poll_capture(&|vk| vk == 0x01);
        m.poll_capture(&|vk| vk == 0x01);
        assert!(m.capture.is_some());
        m.poll_capture(&|_| false);
        m.poll_capture(&|vk| vk == 0x10 || vk == 0x70 || vk == 0x1B);
        assert!(m.capture.is_some(), "generic shift, F1 and Esc never bind");
        m.poll_capture(&|_| false);
        m.poll_capture(&|vk| vk == 0x05);
        assert!(m.capture.is_none());
        assert_eq!(controls::get_binding(Action::Jump).1, 0x05, "mouse 4 bound");
        assert!(dir.path().join("victory-controls.txt").exists());

        // Right-click clears.
        m.mouse_event(at(&m, x, y, Click::Right));
        assert_eq!(controls::get_binding(Action::Jump).1, 0);

        // Cancelling keeps the binding and asks the game to swallow Esc.
        let (px, py) = rect_centre(pill_rect(ry, 0));
        click(&mut m, px, py);
        controls::SUPPRESS_ESCAPE_UNTIL_UP.store(false, Ordering::Release);
        m.cancel_capture();
        assert!(m.capture.is_none());
        assert!(controls::SUPPRESS_ESCAPE_UNTIL_UP.load(Ordering::Acquire));
        assert_eq!(controls::get_binding(Action::Jump).0, 0x20);
        controls::SUPPRESS_ESCAPE_UNTIL_UP.store(false, Ordering::Release);

        controls::reset_gta5_defaults();
        assert_eq!(controls::get_binding(Action::Jump), (0x20, 0));
    }

    #[test]
    fn recommendations_are_sensible_and_valid() {
        let rec = |p: &HwProfile, var: &str| p.recommended().into_iter().find(|e| e.0 == var).map(|e| e.1);
        let rtx3060 = HwProfile::new("NVIDIA GeForce RTX 3060", Vendor::Nvidia, 12288, 12, 32);
        assert_eq!(rtx3060.tier(), Tier::Mid);
        for (var, want) in [
            ("VICTORY_MENU_DLSS", "performance"),
            ("VICTORY_DLSS_PRESET", "e"),
            ("VICTORY_MENU_FRAMEGEN", "0"),
            ("VICTORY_REFLEX", "boost"),
            ("VICTORY_VRS", "soft"),
            ("VICTORY_LOW_SHADOWS", "1"),
            ("VICTORY_LOW_VOLUMETRIC", "1"),
            ("VICTORY_LOD_SCALE", "0.35"),
            ("VICTORY_SMALL_CULL", "2.0"),
            ("VICTORY_VEHICLE_LOD_BIAS", "0.5"),
            ("VICTORY_AMBIENT", "0.8"),
            ("VICTORY_GPU_DETILE", "1"),
        ] {
            assert_eq!(rec(&rtx3060, var), Some(want), "{var}");
        }

        let rtx4080 = HwProfile::new("NVIDIA GeForce RTX 4080", Vendor::Nvidia, 16376, 24, 64);
        assert_eq!(rtx4080.tier(), Tier::High);
        assert_eq!(rec(&rtx4080, "VICTORY_DLSS_PRESET"), Some("k"));
        assert_eq!(rec(&rtx4080, "VICTORY_MENU_FG_TYPE"), Some("dlss"));
        assert_eq!(rec(&rtx4080, "VICTORY_REFLEX"), Some("boost"));
        assert_eq!(rec(&rtx4080, "VICTORY_MENU_DLSS"), Some("balanced"));
        assert_eq!(rec(&rtx4080, "VICTORY_LOW_SHADOWS"), Some("1536"));
        assert_eq!(rec(&rtx4080, "VICTORY_MENU_OUTPUT"), Some("2560x1440"));

        let amd = HwProfile::new("AMD Radeon RX 6600", Vendor::Amd, 8176, 12, 16);
        assert_eq!(amd.tier(), Tier::Mid);
        assert_eq!(rec(&amd, "VICTORY_REFLEX"), Some("off"));
        assert_eq!(rec(&amd, "VICTORY_MENU_FG_TYPE"), Some("fsr"));
        assert_eq!(rec(&amd, "VICTORY_MENU_FRAMEGEN"), Some("0"));
        assert_eq!(rec(&amd, "VICTORY_VRS"), Some("soft"));
        assert_eq!(rec(&amd, "VICTORY_LOW_SHADOWS"), Some("1"));
        assert_eq!(rec(&amd, "VICTORY_MENU_DLSS"), None, "no DLSS advice off NVIDIA");

        let low = HwProfile::new("NVIDIA GeForce RTX 2060", Vendor::Nvidia, 6144, 8, 16);
        assert_eq!(low.tier(), Tier::Low);
        assert_eq!(rec(&low, "VICTORY_LOW_SHADOWS"), Some("2"));
        assert_eq!(rec(&low, "VICTORY_LOD_SCALE"), Some("0.25"));
        assert_eq!(rec(&low, "VICTORY_SMALL_CULL"), Some("3.0"));
        assert_eq!(rec(&low, "VICTORY_MENU_DLSS"), Some("performance"));
        assert!(matches!(rec(&low, "VICTORY_MENU_OUTPUT"), Some("1280x720" | "1920x1080")));

        let intel = HwProfile::new("Intel Arc A770", Vendor::Intel, 16256, 16, 32);
        assert_eq!(rec(&intel, "VICTORY_REFLEX"), Some("off"));

        // Every recommended value is one the menu can show.
        for p in [&rtx3060, &rtx4080, &amd, &low, &intel] {
            for (var, value) in p.recommended() {
                let item = ITEMS.iter().find(|i| i.var == var).unwrap_or_else(|| panic!("{var}"));
                assert!(index_of(item, value).is_some(), "{var}={value}");
            }
        }
    }

    #[test]
    fn dlss_unlocker_checkbox_only_shows_for_dlss_on_rtx_20_30() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = menu();
        m.dir = Some(dir.path().to_path_buf());
        let rtx3060: &'static HwProfile = Box::leak(Box::new(HwProfile::new(
            "NVIDIA GeForce RTX 3060",
            Vendor::Nvidia,
            12288,
            12,
            32,
        )));
        m.set_hw(rtx3060);
        let fg_i = ITEMS.iter().position(|it| it.var == "VICTORY_MENU_FG_TYPE").unwrap();
        m.values[fg_i] = "fsr".to_owned();
        assert!(!m.show_unlocker_check(), "hidden when FSR is chosen");
        m.values[fg_i] = "auto".to_owned();
        assert!(!m.show_unlocker_check(), "hidden when Auto is chosen");
        m.values[fg_i] = "dlss".to_owned();
        assert!(m.show_unlocker_check(), "visible when DLSS is chosen on RTX 3060");
        m.toggle_unlocker();
        assert!(m.unlocker);
        assert!(m.save());
        let saved = std::fs::read_to_string(dir.path().join("victory-settings.txt")).unwrap();
        assert!(saved.contains("VICTORY_DLSS_UNLOCKER=1"));
    }

    #[test]
    fn every_item_var_is_listed_and_live_vars_are_wired() {
        let vars = list_vars();
        for item in ITEMS {
            assert!(vars.iter().any(|(v, _)| *v == item.var));
        }
        for var in [
            "VICTORY_KBM_GTA",
            "VICTORY_MOUSE_AUTOLOCK",
            "VICTORY_MOUSE_SENS",
            "VICTORY_MOUSE_INVERT_Y",
            "VICTORY_MENU_FPS",
            "VICTORY_VRS",
            "VICTORY_AMBIENT",
            "VICTORY_AMBIENT_SPECULAR",
            "VICTORY_AMBIENT_SPECULAR_ALPHA",
            "VICTORY_AMBIENT_ONCE",
            "VICTORY_AMBIENT_AIR",
            "VICTORY_AMBIENT_CHROMA_SCRUB",
            "VICTORY_FPS_LINE",
            "VICTORY_PANEL",
            "VICTORY_WC_NO_BACK",
            "VICTORY_TEXTURE_NO_WAIT",
            "VICTORY_GPU_DETILE",
        ] {
            assert!(vars.iter().any(|(v, live)| *v == var && *live), "{var}");
        }
        for var in [
            "VICTORY_MENU_DLSS",
            "VICTORY_MENU_OUTPUT",
            "VICTORY_LOW_SHADOWS",
            "VICTORY_WATER_LIGHT",
            "VICTORY_LEAVE_OUT",
            "VICTORY_RT_SKIP_DEAD",
            "VICTORY_EARLY_DEPTH",
        ] {
            assert!(vars.iter().any(|(v, live)| *v == var && !*live), "{var} must be restart-only");
        }
        let sens = ITEMS.iter().find(|i| i.var == "VICTORY_MOUSE_SENS").unwrap();
        assert_eq!(
            sens.values.iter().map(|v| v.0).collect::<Vec<_>>(),
            ["0.2", "0.3", "0.4", "0.5", "0.75", "1.0", "1.25", "1.5", "2.0", "2.5", "3.0"]
        );
    }
}
