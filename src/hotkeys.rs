//! Raccourcis globaux via `RegisterHotKey` : aucun hook clavier bas niveau
//! (pas de `SetWindowsHookEx`), donc rien que les anti-cheats puissent
//! considérer comme suspect, et aucun coût CPU en dehors des appuis.

use crate::config::Hotkeys;
use crate::parse::parse_hotkey;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleVisible = 1,
    ToggleLock = 2,
    NextPreset = 3,
    ResetStats = 4,
    Quit = 5,
    OpacityUp = 6,
    OpacityDown = 7,
}

impl HotkeyAction {
    pub fn from_id(id: usize) -> Option<Self> {
        Some(match id {
            1 => Self::ToggleVisible,
            2 => Self::ToggleLock,
            3 => Self::NextPreset,
            4 => Self::ResetStats,
            5 => Self::Quit,
            6 => Self::OpacityUp,
            7 => Self::OpacityDown,
            _ => return None,
        })
    }
}

pub fn register_all(hwnd: HWND, hk: &Hotkeys) {
    unregister_all(hwnd);
    let list = [
        (HotkeyAction::ToggleVisible, &hk.toggle_visible),
        (HotkeyAction::ToggleLock, &hk.toggle_lock),
        (HotkeyAction::NextPreset, &hk.next_preset),
        (HotkeyAction::ResetStats, &hk.reset_stats),
        (HotkeyAction::Quit, &hk.quit),
        (HotkeyAction::OpacityUp, &hk.opacity_up),
        (HotkeyAction::OpacityDown, &hk.opacity_down),
    ];
    for (action, text) in list {
        match parse_hotkey(text) {
            Ok(None) => {}
            Ok(Some(k)) => {
                let mods = HOT_KEY_MODIFIERS(k.mods) | MOD_NOREPEAT;
                if unsafe { RegisterHotKey(Some(hwnd), action as i32, mods, k.vk) }.is_err() {
                    crate::log_warn!("Raccourci « {text} » ({action:?}) déjà utilisé par une autre application");
                }
            }
            Err(e) => crate::log_warn!("{e}"),
        }
    }
}

pub fn unregister_all(hwnd: HWND) {
    for id in 1..=7 {
        unsafe {
            let _ = UnregisterHotKey(Some(hwnd), id);
        }
    }
}
