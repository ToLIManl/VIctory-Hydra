//! Shared plumbing for every VIctory crate and tool.
//!
//! * [`config`]: where the user's files live (never inside the repository).
//! * [`dirty_hints`]: lock-free 64 KiB-chunk CPU->GPU dirty-range bitmap shared across crates.
//! * [`policy`]: the runtime half of rule #1, refusing to write
//!   game-derived data into the source tree.
//! * [`logging`]: one tracing setup for all binaries.
//! * [`pad`]: the keys of the keyboard's stand-in gamepad.
//! * [`input_prompts`]: lock-free live input-device tracker (`KeyboardMouse` <-> `Gamepad`)
//!   and active KBM prompt-bindings bus shared between `victory-hle` and `victory-game`.

pub mod config;
pub mod dirty_hints;
pub mod fed_heap;
pub mod larp_bus;
pub mod logging;
pub mod ls_buf_hooks;
pub mod ls_copyback_hooks;
pub mod ls_heap_events;
pub mod ls_streaming_hooks;
pub mod ls_tex_hooks;
pub mod pad;
pub mod policy;
pub mod subrender;

pub use config::Config;
pub use policy::{PolicyError, ensure_outside_repo};

/// Lock-free input-device state (`KeyboardMouse` <-> `Gamepad`) and active
/// keyboard/mouse prompt-bindings bus shared between `victory-hle::modules::gameinput`
/// and `victory-game::prompts`.
pub mod input_prompts {
    use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
    use std::sync::{PoisonError, RwLock};

    use crate::pad::{PadControl, VK_ESCAPE, VK_TAB, fallback_key};

    /// Standard Win32 virtual-key codes (Microsoft `WinUser.h`) used in GTA/PC bindings
    /// beyond the keys already named in [`crate::pad`].
    pub const VK_LBUTTON: u8 = 0x01;
    pub const VK_RBUTTON: u8 = 0x02;
    pub const VK_MBUTTON: u8 = 0x04;
    pub const VK_XBUTTON1: u8 = 0x05;
    pub const VK_XBUTTON2: u8 = 0x06;
    pub const VK_SPACE: u8 = 0x20;
    pub const VK_LSHIFT: u8 = 0xA0;
    pub const VK_RSHIFT: u8 = 0xA1;
    pub const VK_LCONTROL: u8 = 0xA2;
    pub const VK_RCONTROL: u8 = 0xA3;
    pub const VK_LMENU: u8 = 0xA4;
    pub const VK_RMENU: u8 = 0xA5;

    /// Total number of [`PadControl`] variants.
    pub const CONTROL_COUNT: usize = 24;

    const _: () = assert!(PadControl::ALL.len() == CONTROL_COUNT);

    /// Input family most recently observed with real (non-idle) user input.
    #[repr(u8)]
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum InputDevice {
        KeyboardMouse = 0,
        Gamepad = 1,
    }

    const DEVICE_UNSET: u8 = 0;
    const DEVICE_KBM: u8 = 1;
    const DEVICE_GAMEPAD: u8 = 2;

    static LAST_INPUT_DEVICE: AtomicU8 = AtomicU8::new(DEVICE_UNSET);

    /// Default active input device before any live user input arrives:
    /// `KeyboardMouse` when `VICTORY_CONTROLS=keyboard` or `VICTORY_MNK=1`
    /// (unless `VICTORY_CONTROLS` explicitly forces `gamepad`/`dualsense`),
    /// otherwise `Gamepad`.
    #[must_use]
    pub fn default_input_device(controls: Option<&str>, mnk: Option<&str>) -> InputDevice {
        if let Some(c) = controls.map(str::trim) {
            if c.eq_ignore_ascii_case("gamepad") || c.eq_ignore_ascii_case("dualsense") {
                return InputDevice::Gamepad;
            }
            if c.eq_ignore_ascii_case("keyboard") {
                return InputDevice::KeyboardMouse;
            }
        }
        if mnk.is_some_and(|v| v.trim() == "1") {
            InputDevice::KeyboardMouse
        } else {
            InputDevice::Gamepad
        }
    }

    fn env_default_input_device() -> InputDevice {
        default_input_device(
            std::env::var("VICTORY_CONTROLS").ok().as_deref(),
            std::env::var("VICTORY_MNK").ok().as_deref(),
        )
    }

    /// Returns the most recently active input device (lock-free).
    #[must_use]
    pub fn last_input_device() -> InputDevice {
        match LAST_INPUT_DEVICE.load(Ordering::Acquire) {
            DEVICE_KBM => InputDevice::KeyboardMouse,
            DEVICE_GAMEPAD => InputDevice::Gamepad,
            _ => env_default_input_device(),
        }
    }

    /// Updates the most recently active input device (lock-free).
    /// Returns `true` when the stored value changed.
    pub fn set_last_input_device(device: InputDevice) -> bool {
        let encoded = match device {
            InputDevice::KeyboardMouse => DEVICE_KBM,
            InputDevice::Gamepad => DEVICE_GAMEPAD,
        };
        LAST_INPUT_DEVICE.swap(encoded, Ordering::AcqRel) != encoded
    }

    /// Resets the stored input device to unset so [`last_input_device`] uses the
    /// environment default again (intended for tests).
    pub fn reset_last_input_device() {
        LAST_INPUT_DEVICE.store(DEVICE_UNSET, Ordering::Release);
    }

    /// Built-in keyboard/mouse prompt presets matching `gameinput.rs`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum PromptPreset {
        /// Stock stand-in pad (`VICTORY_KBM_GTA=0`, `pad::fallback_key`).
        Stock,
        /// GTA PC preset (`VICTORY_KBM_GTA=1`, `hydra_kbm_pad` + `victory_gpu::controls`).
        Gta,
    }

    /// Parses `VICTORY_KBM_GTA` with the same default-ON semantics as
    /// `victory_gpu::controls::kbm_gta_enabled`.
    #[must_use]
    pub fn kbm_gta_from_env_str(raw: Option<&str>) -> bool {
        raw.is_none_or(|s| {
            !matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        })
    }

    /// Stable slot index (`0..24`) for a [`PadControl`] in [`PromptBindings`].
    #[must_use]
    pub const fn control_index(control: PadControl) -> usize {
        match control {
            PadControl::Menu => 0,
            PadControl::View => 1,
            PadControl::A => 2,
            PadControl::B => 3,
            PadControl::X => 4,
            PadControl::Y => 5,
            PadControl::Up => 6,
            PadControl::Down => 7,
            PadControl::Left => 8,
            PadControl::Right => 9,
            PadControl::LeftShoulder => 10,
            PadControl::RightShoulder => 11,
            PadControl::LeftStick => 12,
            PadControl::RightStick => 13,
            PadControl::LeftTrigger => 14,
            PadControl::RightTrigger => 15,
            PadControl::LeftStickUp => 16,
            PadControl::LeftStickDown => 17,
            PadControl::LeftStickLeft => 18,
            PadControl::LeftStickRight => 19,
            PadControl::RightStickUp => 20,
            PadControl::RightStickDown => 21,
            PadControl::RightStickLeft => 22,
            PadControl::RightStickRight => 23,
        }
    }

    /// Primary Win32 virtual key for `control` under the default `VICTORY_KBM_GTA=1`
    /// preset (`hydra_kbm_pad` + `victory_gpu::controls::default_bindings` + mouse overlay).
    #[must_use]
    pub const fn gta_default_key(control: PadControl) -> u8 {
        match control {
            PadControl::Menu => VK_ESCAPE,
            PadControl::View => b'V',
            PadControl::A => VK_SPACE,
            PadControl::B => VK_LCONTROL,
            PadControl::X => b'R',
            PadControl::Y => b'F',
            PadControl::Up => b'T',
            PadControl::Down => b'Z',
            PadControl::Left => b'G',
            PadControl::Right => b'E',
            PadControl::LeftShoulder => VK_TAB,
            PadControl::RightShoulder => b'Q',
            PadControl::LeftStick => VK_LSHIFT,
            PadControl::RightStick => b'C',
            PadControl::LeftTrigger => VK_RBUTTON,
            PadControl::RightTrigger => VK_LBUTTON,
            PadControl::LeftStickUp => b'W',
            PadControl::LeftStickDown => b'S',
            PadControl::LeftStickLeft => b'A',
            PadControl::LeftStickRight => b'D',
            PadControl::RightStickUp => b'I',
            PadControl::RightStickDown => b'K',
            PadControl::RightStickLeft => b'J',
            PadControl::RightStickRight => b'L',
        }
    }

    /// Complete 24-control mapping from each [`PadControl`] to the active Win32
    /// virtual-key code (`0` = unbound) shown on its prompt key cap.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct PromptBindings {
        keys: [u8; CONTROL_COUNT],
    }

    impl PromptBindings {
        /// Stock VIctory stand-in gamepad bindings (`VICTORY_KBM_GTA=0`).
        #[must_use]
        pub const fn stock() -> Self {
            let mut keys = [0u8; CONTROL_COUNT];
            let mut i = 0;
            while i < CONTROL_COUNT {
                let c = PadControl::ALL[i];
                keys[control_index(c)] = fallback_key(c);
                i += 1;
            }
            Self { keys }
        }

        /// Default GTA PC preset bindings (`VICTORY_KBM_GTA=1`).
        #[must_use]
        pub const fn gta_default() -> Self {
            let mut keys = [0u8; CONTROL_COUNT];
            let mut i = 0;
            while i < CONTROL_COUNT {
                let c = PadControl::ALL[i];
                keys[control_index(c)] = gta_default_key(c);
                i += 1;
            }
            Self { keys }
        }

        /// Builds bindings for a named preset.
        #[must_use]
        pub const fn from_preset(preset: PromptPreset) -> Self {
            match preset {
                PromptPreset::Stock => Self::stock(),
                PromptPreset::Gta => Self::gta_default(),
            }
        }

        /// Returns the bound Win32 virtual key for `control` (`0` when unbound).
        #[must_use]
        pub const fn key_for(&self, control: PadControl) -> u8 {
            self.keys[control_index(control)]
        }

        /// Sets the Win32 virtual key for `control` (`0` to mark unbound).
        pub fn set_key(&mut self, control: PadControl, vk: u8) {
            self.keys[control_index(control)] = vk;
        }

        /// Raw 24-entry array indexed by [`control_index`].
        #[must_use]
        pub const fn raw(&self) -> &[u8; CONTROL_COUNT] {
            &self.keys
        }
    }

    static BINDINGS_GENERATION: AtomicU64 = AtomicU64::new(0);
    static PUBLISHED_BINDINGS: RwLock<Option<PromptBindings>> = RwLock::new(None);

    /// Publishes the active KBM bindings snapshot from `gameinput` into the shared
    /// bus. No-op when `bindings` already matches the currently published snapshot.
    pub fn publish_prompt_bindings(bindings: PromptBindings) {
        let mut guard = PUBLISHED_BINDINGS
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if *guard == Some(bindings) {
            return;
        }
        *guard = Some(bindings);
        BINDINGS_GENERATION.fetch_add(1, Ordering::Release);
    }

    /// Clears published bindings so [`active_prompt_bindings`] reverts to the
    /// env-derived preset (intended for tests).
    pub fn reset_prompt_bindings() {
        let mut guard = PUBLISHED_BINDINGS
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = None;
        BINDINGS_GENERATION.fetch_add(1, Ordering::Release);
    }

    /// Monotonic generation counter incremented whenever published bindings change.
    #[must_use]
    pub fn prompt_bindings_generation() -> u64 {
        BINDINGS_GENERATION.load(Ordering::Acquire)
    }

    /// Returns the currently active KBM prompt bindings:
    /// - The live snapshot published by `gameinput` (reflecting `VICTORY_KBM_GTA`,
    ///   `victory-controls.txt`, and live F1 Controls rebinds), when published;
    /// - Otherwise the env-derived default (`Gta` when `VICTORY_KBM_GTA` is unset
    ///   or enabled, `Stock` when `VICTORY_KBM_GTA=0`).
    #[must_use]
    pub fn active_prompt_bindings() -> PromptBindings {
        let guard = PUBLISHED_BINDINGS
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(bindings) = *guard {
            return bindings;
        }
        if kbm_gta_from_env_str(std::env::var("VICTORY_KBM_GTA").ok().as_deref()) {
            PromptBindings::gta_default()
        } else {
            PromptBindings::stock()
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::Mutex;

        use super::*;

        static BUS_LOCK: Mutex<()> = Mutex::new(());

        #[test]
        fn control_indices_are_dense_and_unique() {
            let mut seen = [false; CONTROL_COUNT];
            for &c in PadControl::ALL {
                let idx = control_index(c);
                assert!(!seen[idx], "duplicate index {idx} for {c:?}");
                seen[idx] = true;
            }
            assert!(seen.into_iter().all(|v| v));
        }

        #[test]
        fn default_input_device_respects_controls_and_mnk() {
            assert_eq!(default_input_device(None, Some("1")), InputDevice::KeyboardMouse);
            assert_eq!(default_input_device(None, Some("0")), InputDevice::Gamepad);
            assert_eq!(default_input_device(None, None), InputDevice::Gamepad);
            assert_eq!(default_input_device(Some("keyboard"), None), InputDevice::KeyboardMouse);
            assert_eq!(default_input_device(Some("gamepad"), Some("1")), InputDevice::Gamepad);
            assert_eq!(default_input_device(Some("dualsense"), Some("1")), InputDevice::Gamepad);
        }

        #[test]
        fn kbm_gta_env_parser_defaults_on() {
            assert!(kbm_gta_from_env_str(None));
            assert!(kbm_gta_from_env_str(Some("1")));
            assert!(kbm_gta_from_env_str(Some("true")));
            assert!(!kbm_gta_from_env_str(Some("0")));
            assert!(!kbm_gta_from_env_str(Some("off")));
            assert!(!kbm_gta_from_env_str(Some("false")));
            assert!(!kbm_gta_from_env_str(Some("no")));
        }

        #[test]
        fn gta_and_stock_presets_differ_on_rebound_controls_and_have_no_zeros() {
            let stock = PromptBindings::stock();
            let gta = PromptBindings::gta_default();
            for &c in PadControl::ALL {
                assert_ne!(stock.key_for(c), 0, "stock {c:?}");
                assert_ne!(gta.key_for(c), 0, "gta {c:?}");
            }
            // Pedestal LT bug: Stock had Z, GTA binds RMB (0x02) to LT and Z to D-Pad Down.
            assert_eq!(stock.key_for(PadControl::LeftTrigger), b'Z');
            assert_eq!(gta.key_for(PadControl::LeftTrigger), VK_RBUTTON);
            assert_eq!(gta.key_for(PadControl::Down), b'Z');
            assert_eq!(gta.key_for(PadControl::RightTrigger), VK_LBUTTON);
            assert_eq!(gta.key_for(PadControl::Right), b'E');
        }

        #[test]
        fn atomic_device_and_bindings_bus_roundtrip() {
            let _g = BUS_LOCK.lock().unwrap();
            reset_last_input_device();
            assert!(set_last_input_device(InputDevice::KeyboardMouse));
            assert!(!set_last_input_device(InputDevice::KeyboardMouse));
            assert_eq!(last_input_device(), InputDevice::KeyboardMouse);
            assert!(set_last_input_device(InputDevice::Gamepad));
            assert_eq!(last_input_device(), InputDevice::Gamepad);
            assert!(set_last_input_device(InputDevice::KeyboardMouse));
            assert_eq!(last_input_device(), InputDevice::KeyboardMouse);
            reset_last_input_device();

            reset_prompt_bindings();
            let g0 = prompt_bindings_generation();
            let mut custom = PromptBindings::gta_default();
            custom.set_key(PadControl::Right, b'H');
            publish_prompt_bindings(custom);
            let g1 = prompt_bindings_generation();
            assert_eq!(g1, g0 + 1);
            assert_eq!(active_prompt_bindings(), custom);
            // Re-publishing identical bindings does not bump generation.
            publish_prompt_bindings(custom);
            assert_eq!(prompt_bindings_generation(), g1);
            reset_prompt_bindings();
        }
    }
}
