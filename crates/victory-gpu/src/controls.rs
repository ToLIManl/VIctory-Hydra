//! GTA 5 PC keyboard + mouse bindings, live KBM settings, and persistent
//! `victory-controls.txt` profile storage (separate from `victory-settings.txt`
//! and git-ignored so git updates never overwrite custom user controls).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

/// All remappable GTA 5 / GTA 6 PC actions shown in the `F1 -> Controls` tab
/// and polled by `victory-hle::modules::gameinput`.
#[repr(usize)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Action {
    MoveForward = 0,
    MoveBack = 1,
    MoveLeft = 2,
    MoveRight = 3,
    Sprint = 4,
    Jump = 5,
    Crouch = 6,
    EnterVehicle = 7,
    ShootGas = 8,
    AimBrake = 9,
    ReloadMelee = 10,
    CoverHandbrake = 11,
    WeaponWheel = 12,
    Interact = 13,
    PhoneUp = 14,
    ThrowLeft = 15,
    RadarDown = 16,
    CameraView = 17,
    LookBehind = 18,
    PauseMenu = 19,
    WorldMap = 20,
    MenuConfirm = 21,
    MouseLockToggle = 22,
}

impl Action {
    pub const COUNT: usize = 23;

    pub const ALL: [Action; Self::COUNT] = [
        Self::MoveForward,
        Self::MoveBack,
        Self::MoveLeft,
        Self::MoveRight,
        Self::Sprint,
        Self::Jump,
        Self::Crouch,
        Self::EnterVehicle,
        Self::ShootGas,
        Self::AimBrake,
        Self::ReloadMelee,
        Self::CoverHandbrake,
        Self::WeaponWheel,
        Self::Interact,
        Self::PhoneUp,
        Self::ThrowLeft,
        Self::RadarDown,
        Self::CameraView,
        Self::LookBehind,
        Self::PauseMenu,
        Self::WorldMap,
        Self::MenuConfirm,
        Self::MouseLockToggle,
    ];

    /// Key used in `victory-controls.txt`.
    pub const fn config_key(self) -> &'static str {
        match self {
            Self::MoveForward => "MOVE_FORWARD",
            Self::MoveBack => "MOVE_BACK",
            Self::MoveLeft => "MOVE_LEFT",
            Self::MoveRight => "MOVE_RIGHT",
            Self::Sprint => "SPRINT",
            Self::Jump => "JUMP_CLIMB",
            Self::Crouch => "CROUCH_STEALTH",
            Self::EnterVehicle => "ENTER_VEHICLE",
            Self::ShootGas => "SHOOT_ACCELERATE",
            Self::AimBrake => "AIM_BRAKE",
            Self::ReloadMelee => "RELOAD_MELEE",
            Self::CoverHandbrake => "COVER_HANDBRAKE",
            Self::WeaponWheel => "WEAPON_WHEEL",
            Self::Interact => "INTERACT_TALK",
            Self::PhoneUp => "PHONE_UP",
            Self::ThrowLeft => "GRENADE_LEFT",
            Self::RadarDown => "MINIMAP_DOWN",
            Self::CameraView => "CAMERA_VIEW",
            Self::LookBehind => "LOOK_BEHIND",
            Self::PauseMenu => "PAUSE_MENU",
            Self::WorldMap => "WORLD_MAP",
            Self::MenuConfirm => "MENU_CONFIRM",
            Self::MouseLockToggle => "MOUSE_LOCK_TOGGLE",
        }
    }

    /// Clean uppercase label displayed in the F1 Controls tab (compatible with `font.rs`).
    pub const fn label(self) -> &'static str {
        match self {
            Self::MoveForward => "MOVE FORWARD / DRIVE",
            Self::MoveBack => "MOVE BACK / REVERSE",
            Self::MoveLeft => "STRAFE / STEER LEFT",
            Self::MoveRight => "STRAFE / STEER RIGHT",
            Self::Sprint => "SPRINT (HOLD/TAP)",
            Self::Jump => "JUMP / CLIMB / VAULT",
            Self::Crouch => "CROUCH / STEALTH / HORN",
            Self::EnterVehicle => "ENTER / EXIT VEHICLE",
            Self::ShootGas => "SHOOT / ACCELERATE",
            Self::AimBrake => "AIM / BRAKE",
            Self::ReloadMelee => "RELOAD / MELEE / BACK",
            Self::CoverHandbrake => "TAKE COVER / HANDBRAKE",
            Self::WeaponWheel => "WEAPON WHEEL",
            Self::Interact => "INTERACT / CONTEXT",
            Self::PhoneUp => "OPEN PHONE / DPAD UP",
            Self::ThrowLeft => "THROW / DPAD LEFT",
            Self::RadarDown => "EXPAND RADAR / DPAD DOWN",
            Self::CameraView => "CAMERA PERSPECTIVE",
            Self::LookBehind => "LOOK BEHIND / SPECIAL",
            Self::PauseMenu => "PAUSE MENU",
            Self::WorldMap => "WORLD MAP",
            Self::MenuConfirm => "MENU CONFIRM",
            Self::MouseLockToggle => "LOCK/UNLOCK MOUSE LOOK",
        }
    }

    /// Default GTA 5 PC primary and secondary Win32 virtual-key codes (`0` = unbound).
    pub const fn default_keys(self) -> (u8, u8) {
        match self {
            Self::MoveForward => (b'W', 0),
            Self::MoveBack => (b'S', 0),
            Self::MoveLeft => (b'A', 0),
            Self::MoveRight => (b'D', 0),
            Self::Sprint => (0xA0, 0xA1),         // LShift, RShift -> Xbox A
            Self::Jump => (0x20, 0),              // Space -> Xbox X
            Self::Crouch => (0xA2, 0xA3),         // LCtrl, RCtrl -> Xbox L3
            Self::EnterVehicle => (b'F', 0),      // F -> Xbox Y
            Self::ShootGas => (0x01, 0),          // LMB -> Xbox RT
            Self::AimBrake => (0x02, 0),          // RMB -> Xbox LT
            Self::ReloadMelee => (b'R', 0x08),    // R, Backspace -> Xbox B
            Self::CoverHandbrake => (b'Q', 0),    // Q -> Xbox RB
            Self::WeaponWheel => (0x09, 0),       // Tab -> Xbox LB
            Self::Interact => (b'E', 0x27),       // E, Right Arrow -> DPad Right
            Self::PhoneUp => (b'T', 0x26),        // T, Up Arrow -> DPad Up
            Self::ThrowLeft => (b'G', 0x25),      // G, Left Arrow -> DPad Left
            Self::RadarDown => (b'Z', 0x28),      // Z, Down Arrow -> DPad Down
            Self::CameraView => (b'V', 0),        // V -> Xbox View
            Self::LookBehind => (b'C', 0x04),     // C, MMB -> Xbox R3
            Self::PauseMenu => (0x1B, b'P'),      // Esc, P -> Xbox Menu
            Self::WorldMap => (b'M', 0),          // M -> Map / Menu
            Self::MenuConfirm => (0x0D, 0),       // Enter -> Xbox A
            Self::MouseLockToggle => (0x71, 0xC0), // F2, ~ -> Toggle Mouse Lock
        }
    }

    pub fn from_config_key(key: &str) -> Option<Self> {
        let k = key.trim();
        Self::ALL
            .into_iter()
            .find(|a| a.config_key().eq_ignore_ascii_case(k))
    }
}

pub type BindingsTable = [(u8, u8); Action::COUNT];

pub fn default_bindings() -> BindingsTable {
    std::array::from_fn(|i| Action::ALL[i].default_keys())
}

static GENERATION: AtomicU64 = AtomicU64::new(1);
static LOADED_ONCE: OnceLock<()> = OnceLock::new();
static TABLE: OnceLock<RwLock<BindingsTable>> = OnceLock::new();

fn table_lock() -> &'static RwLock<BindingsTable> {
    TABLE.get_or_init(|| RwLock::new(default_bindings()))
}

fn ensure_loaded() {
    LOADED_ONCE.get_or_init(|| {
        let path = controls_path();
        if let Ok(text) = std::fs::read_to_string(&path) {
            let parsed = parse_controls_text(&text);
            let mut guard = table_lock().write().unwrap_or_else(|e| e.into_inner());
            *guard = parsed;
            GENERATION.fetch_add(1, Ordering::Release);
            tracing::info!(path = %path.display(), "loaded custom GTA controls profile");
        }
    });
}

/// Monotonic generation counter incremented whenever bindings change.
/// `gameinput` checks this atomic on each poll to avoid locking `RwLock` unless changed.
pub fn bindings_generation() -> u64 {
    ensure_loaded();
    GENERATION.load(Ordering::Acquire)
}

/// Returns a full copy of the current `(primary_vk, secondary_vk)` bindings table.
pub fn snapshot_bindings() -> BindingsTable {
    ensure_loaded();
    *table_lock().read().unwrap_or_else(|e| e.into_inner())
}

/// Returns `(primary_vk, secondary_vk)` for one action.
pub fn get_binding(action: Action) -> (u8, u8) {
    ensure_loaded();
    table_lock().read().unwrap_or_else(|e| e.into_inner())[action as usize]
}

/// Updates `primary` (`slot = 0`) or `secondary` (`slot = 1`) VK for `action` live in memory.
pub fn set_binding_slot(action: Action, slot: usize, vk: u8) {
    ensure_loaded();
    let mut guard = table_lock().write().unwrap_or_else(|e| e.into_inner());
    // If another action uses this non-zero vk in the same primary/secondary role, keep menu/confirm safe
    // unless it's an explicit conflict on movement/combat keys; leave non-destructive so user has full freedom,
    // except avoid duplicating within the exact same action's other slot.
    let entry = &mut guard[action as usize];
    if slot == 0 {
        entry.0 = vk;
        if vk != 0 && entry.1 == vk {
            entry.1 = 0;
        }
    } else {
        entry.1 = vk;
        if vk != 0 && entry.0 == vk {
            entry.0 = 0;
        }
    }
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Resets all bindings in memory to GTA 5 PC defaults.
pub fn reset_gta5_defaults() {
    ensure_loaded();
    let mut guard = table_lock().write().unwrap_or_else(|e| e.into_inner());
    *guard = default_bindings();
    GENERATION.fetch_add(1, Ordering::Release);
}

/// Resolves the path of `victory-controls.txt` (next to `VICTORY_MENU_FILE` or the executable).
pub fn controls_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("VICTORY_CONTROLS_FILE") {
        let t = explicit.trim();
        if !t.is_empty() {
            return PathBuf::from(t);
        }
    }
    if let Ok(menu_file) = std::env::var("VICTORY_MENU_FILE") {
        let p = PathBuf::from(menu_file.trim());
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
        {
            return parent.join("victory-controls.txt");
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("victory-controls.txt")))
        .unwrap_or_else(|| PathBuf::from("victory-controls.txt"))
}

pub fn parse_controls_text(text: &str) -> BindingsTable {
    let mut out = default_bindings();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let Some(action) = Action::from_config_key(k) else {
            continue;
        };
        let mut parts = v.split(',').map(str::trim);
        let p1 = parts.next().and_then(parse_vk).unwrap_or(0);
        let p2 = parts.next().and_then(parse_vk).unwrap_or(0);
        out[action as usize] = (p1, p2);
    }
    out
}

pub fn format_controls_text(table: &BindingsTable) -> String {
    let mut s = String::from(
        "# Saved by the VIctory-Hydra F1 Controls menu (GTA 5 PC layout).\n\
         # Kept separate from victory-settings.txt and ignored by git.\n",
    );
    for action in Action::ALL {
        let (p1, p2) = table[action as usize];
        s.push_str(action.config_key());
        s.push('=');
        s.push_str(vk_name(p1));
        if p2 != 0 {
            s.push(',');
            s.push_str(vk_name(p2));
        }
        s.push('\n');
    }
    s
}

/// Atomically saves current bindings to `victory-controls.txt`.
pub fn save_controls_file() -> Result<PathBuf, String> {
    let path = controls_path();
    save_controls_to(&path)?;
    Ok(path)
}

pub fn save_controls_to(path: &Path) -> Result<(), String> {
    let table = snapshot_bindings();
    let data = format_controls_text(&table);
    let tmp = path.with_extension("txt.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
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
        let src: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: NUL-terminated UTF-16 paths.
        if unsafe {
            MoveFileExW(
                src.as_ptr(),
                dst.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } == 0
        {
            let err = std::io::Error::last_os_error().to_string();
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

/// Human-readable uppercase name for a Win32 virtual-key code (`0` -> `"NONE"`).
/// Uses only characters supported by `host::font::glyph`.
pub fn vk_name(vk: u8) -> &'static str {
    match vk {
        0 => "NONE",
        0x01 => "LMB",
        0x02 => "RMB",
        0x04 => "MMB",
        0x05 => "MOUSE4",
        0x06 => "MOUSE5",
        0x08 => "BACKSPACE",
        0x09 => "TAB",
        0x0D => "ENTER",
        0x10 | 0xA0 => "LSHIFT",
        0xA1 => "RSHIFT",
        0x11 | 0xA2 => "LCTRL",
        0xA3 => "RCTRL",
        0x12 | 0xA4 => "LALT",
        0xA5 => "RALT",
        0x14 => "CAPSLOCK",
        0x1B => "ESC",
        0x20 => "SPACE",
        0x21 => "PGUP",
        0x22 => "PGDN",
        0x23 => "END",
        0x24 => "HOME",
        0x25 => "LEFT",
        0x26 => "UP",
        0x27 => "RIGHT",
        0x28 => "DOWN",
        0x2D => "INSERT",
        0x2E => "DELETE",
        b'0' => "0",
        b'1' => "1",
        b'2' => "2",
        b'3' => "3",
        b'4' => "4",
        b'5' => "5",
        b'6' => "6",
        b'7' => "7",
        b'8' => "8",
        b'9' => "9",
        b'A' => "A",
        b'B' => "B",
        b'C' => "C",
        b'D' => "D",
        b'E' => "E",
        b'F' => "F",
        b'G' => "G",
        b'H' => "H",
        b'I' => "I",
        b'J' => "J",
        b'K' => "K",
        b'L' => "L",
        b'M' => "M",
        b'N' => "N",
        b'O' => "O",
        b'P' => "P",
        b'Q' => "Q",
        b'R' => "R",
        b'S' => "S",
        b'T' => "T",
        b'U' => "U",
        b'V' => "V",
        b'W' => "W",
        b'X' => "X",
        b'Y' => "Y",
        b'Z' => "Z",
        0x60 => "NUM0",
        0x61 => "NUM1",
        0x62 => "NUM2",
        0x63 => "NUM3",
        0x64 => "NUM4",
        0x65 => "NUM5",
        0x66 => "NUM6",
        0x67 => "NUM7",
        0x68 => "NUM8",
        0x69 => "NUM9",
        0x71 => "F2",
        0x72 => "F3",
        0x73 => "F4",
        0x74 => "F5",
        0x75 => "F6",
        0x76 => "F7",
        0x77 => "F8",
        0x78 => "F9",
        0x79 => "F10",
        0x7A => "F11",
        0x7B => "F12",
        0xBA => "SEMICOLON",
        0xBB => "EQUALS",
        0xBC => "COMMA",
        0xBD => "MINUS",
        0xBE => "PERIOD",
        0xBF => "SLASH",
        0xC0 => "TILDE",
        0xDB => "LBRACKET",
        0xDC => "BACKSLASH",
        0xDD => "RBRACKET",
        0xDE => "QUOTE",
        _ => "KEY",
    }
}

pub fn parse_vk(token: &str) -> Option<u8> {
    let t = token.trim().to_ascii_uppercase();
    if t.is_empty() || t == "NONE" || t == "-" {
        return Some(0);
    }
    if let Some(hex) = t.strip_prefix("0X") {
        return u8::from_str_radix(hex, 16).ok();
    }
    if t.len() == 1 {
        let b = t.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b);
        }
    }
    Some(match t.as_str() {
        "LMB" | "MOUSE1" => 0x01,
        "RMB" | "MOUSE2" => 0x02,
        "MMB" | "MOUSE3" => 0x04,
        "MOUSE4" | "XBUTTON1" => 0x05,
        "MOUSE5" | "XBUTTON2" => 0x06,
        "BACKSPACE" | "BACK" => 0x08,
        "TAB" => 0x09,
        "ENTER" | "RETURN" => 0x0D,
        "SHIFT" | "LSHIFT" => 0xA0,
        "RSHIFT" => 0xA1,
        "CTRL" | "LCTRL" => 0xA2,
        "RCTRL" => 0xA3,
        "ALT" | "LALT" => 0xA4,
        "RALT" => 0xA5,
        "CAPSLOCK" | "CAPS" => 0x14,
        "ESC" | "ESCAPE" => 0x1B,
        "SPACE" => 0x20,
        "PGUP" => 0x21,
        "PGDN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "NUM0" => 0x60,
        "NUM1" => 0x61,
        "NUM2" => 0x62,
        "NUM3" => 0x63,
        "NUM4" => 0x64,
        "NUM5" => 0x65,
        "NUM6" => 0x66,
        "NUM7" => 0x67,
        "NUM8" => 0x68,
        "NUM9" => 0x69,
        "F2" => 0x71,
        "F3" => 0x72,
        "F4" => 0x73,
        "F5" => 0x74,
        "F6" => 0x75,
        "F7" => 0x76,
        "F8" => 0x77,
        "F9" => 0x78,
        "F10" => 0x79,
        "F11" => 0x7A,
        "F12" => 0x7B,
        "SEMICOLON" => 0xBA,
        "EQUALS" => 0xBB,
        "COMMA" => 0xBC,
        "MINUS" => 0xBD,
        "PERIOD" => 0xBE,
        "SLASH" => 0xBF,
        "TILDE" | "GRAVE" | "`" | "~" => 0xC0,
        "LBRACKET" => 0xDB,
        "BACKSLASH" => 0xDC,
        "RBRACKET" => 0xDD,
        "QUOTE" => 0xDE,
        _ => return None,
    })
}

// --- Live atomic KBM runtime settings (shared between F1 menu & gameinput) ---

// 0 = uninitialized, 1 = off, 2 = on
static KBM_GTA_STATE: AtomicU8 = AtomicU8::new(0);
static MOUSE_INVERT_Y_STATE: AtomicU8 = AtomicU8::new(0);
static MOUSE_AUTOLOCK_STATE: AtomicU8 = AtomicU8::new(0);
// f32 bits, 0 = uninitialized
static MOUSE_SENS_BITS: AtomicU32 = AtomicU32::new(0);

fn parse_default_on(v: Option<&str>) -> bool {
    v.is_none_or(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"))
}

fn parse_default_off(v: Option<&str>) -> bool {
    v.is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

pub fn kbm_gta_enabled() -> bool {
    match KBM_GTA_STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = parse_default_on(std::env::var("VICTORY_KBM_GTA").ok().as_deref());
            KBM_GTA_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

pub fn set_kbm_gta_live(on: bool) {
    KBM_GTA_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

pub fn mouse_invert_y() -> bool {
    match MOUSE_INVERT_Y_STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = parse_default_off(std::env::var("VICTORY_MOUSE_INVERT_Y").ok().as_deref());
            MOUSE_INVERT_Y_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

pub fn set_mouse_invert_y_live(on: bool) {
    MOUSE_INVERT_Y_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

pub fn mouse_auto_lock() -> bool {
    match MOUSE_AUTOLOCK_STATE.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let on = parse_default_on(std::env::var("VICTORY_MOUSE_AUTOLOCK").ok().as_deref());
            MOUSE_AUTOLOCK_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

pub fn set_mouse_auto_lock_live(on: bool) {
    MOUSE_AUTOLOCK_STATE.store(if on { 2 } else { 1 }, Ordering::Relaxed);
}

pub fn mouse_sens() -> f32 {
    let bits = MOUSE_SENS_BITS.load(Ordering::Relaxed);
    if bits != 0 {
        return f32::from_bits(bits);
    }
    let parsed = std::env::var("VICTORY_MOUSE_SENS")
        .ok()
        .and_then(|s| s.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v.clamp(0.05, 10.0))
        .unwrap_or(1.0);
    MOUSE_SENS_BITS.store(parsed.to_bits(), Ordering::Relaxed);
    parsed
}

pub fn set_mouse_sens_live(value: &str) {
    if let Ok(v) = value.trim().parse::<f32>()
        && v.is_finite()
        && v > 0.0
    {
        MOUSE_SENS_BITS.store(v.clamp(0.05, 10.0).to_bits(), Ordering::Relaxed);
    }
}

/// True when `Menu::frame` closed `F1` via `Esc` so `gameinput` swallows that
/// `Esc` press until physically released, preventing accidental in-game Pause.
pub static SUPPRESS_ESCAPE_UNTIL_UP: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gta5_defaults_match_pc_expectations() {
        let d = default_bindings();
        assert_eq!(d[Action::Jump as usize].0, 0x20, "Space jumps");
        assert_eq!(d[Action::Sprint as usize].0, 0xA0, "Left Shift sprints");
        assert_eq!(d[Action::Crouch as usize].0, 0xA2, "Left Ctrl crouches");
        assert_eq!(d[Action::EnterVehicle as usize].0, b'F', "F enters vehicle");
        assert_eq!(d[Action::ShootGas as usize].0, 0x01, "LMB shoots/accelerates");
        assert_eq!(d[Action::AimBrake as usize].0, 0x02, "RMB aims/brakes");
        assert_eq!(d[Action::WeaponWheel as usize].0, 0x09, "Tab opens weapon wheel");
        assert_eq!(d[Action::CoverHandbrake as usize].0, b'Q', "Q takes cover/handbrake");
        assert_eq!(d[Action::ReloadMelee as usize].0, b'R', "R reloads/melees");
    }

    #[test]
    fn controls_text_roundtrips_cleanly() {
        let mut table = default_bindings();
        table[Action::Jump as usize] = (b'J', 0x20);
        table[Action::ShootGas as usize] = (0x05, 0x01);
        let text = format_controls_text(&table);
        let parsed = parse_controls_text(&text);
        assert_eq!(parsed, table);
    }

    #[test]
    fn vk_names_roundtrip_for_all_defaults() {
        for action in Action::ALL {
            let (p1, p2) = action.default_keys();
            assert_eq!(parse_vk(vk_name(p1)), Some(p1), "{action:?} primary");
            assert_eq!(parse_vk(vk_name(p2)), Some(p2), "{action:?} secondary");
        }
    }
}
