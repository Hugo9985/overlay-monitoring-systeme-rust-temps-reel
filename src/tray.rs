//! Icône de la zone de notification + menu contextuel (seul moyen de
//! quitter / reconfigurer quand l'overlay est verrouillé en click-through).

use crate::config::{Anchor, Preset};
use crate::util::wide;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::PCWSTR;

pub const WM_APP_TRAY: u32 = 0x8000 + 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    ToggleVisible,
    ToggleLock,
    SetPreset(Preset),
    SetAnchor(Anchor),
    NextMonitor,
    /// Opacité globale, en %
    SetOpacity(u8),
    /// Opacité du fond seul, en %
    SetBackground(u8),
    /// true = AVG/Min/Max/1% Low depuis le reset ; false = fenêtre glissante
    SetCumulative(bool),
    ResetStats,
    OpenConfig,
    ReloadConfig,
    Quit,
}

/// État affiché dans le menu (copié hors de l'App avant l'ouverture du menu).
pub struct MenuState {
    pub visible: bool,
    pub locked: bool,
    pub preset: Preset,
    pub anchor: Anchor,
    pub monitor: u32,
    pub monitor_count: u32,
    pub opacity_pct: u8,
    pub background_pct: u8,
    pub cumulative: bool,
    pub window_seconds: f32,
    pub hk_visible: String,
    pub hk_lock: String,
    pub hk_preset: String,
    pub hk_reset: String,
    pub hk_opacity_up: String,
    pub hk_opacity_down: String,
}

pub const OPACITY_STEPS: [u8; 8] = [100, 90, 80, 70, 60, 50, 40, 30];
pub const BACKGROUND_STEPS: [u8; 6] = [100, 80, 60, 40, 20, 0];

pub struct Tray {
    nid: NOTIFYICONDATAW,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND, icon: HICON) -> Self {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: icon,
            ..Default::default()
        };
        let tip = wide("PerfOverlay — clic droit pour le menu");
        let n = tip.len().min(nid.szTip.len());
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        let mut t = Self { nid, added: false };
        t.add();
        t
    }

    /// (Ré)ajoute l'icône — aussi appelé sur "TaskbarCreated" (explorer relancé).
    pub fn add(&mut self) {
        unsafe {
            self.added = Shell_NotifyIconW(NIM_ADD, &self.nid).as_bool();
        }
    }

    pub fn remove(&mut self) {
        if self.added {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
            }
            self.added = false;
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.remove();
    }
}

const ID_VISIBLE: usize = 1;
const ID_LOCK: usize = 2;
const ID_PRESET: usize = 10;
const ID_ANCHOR: usize = 20;
const ID_MONITOR: usize = 30;
const ID_RESET: usize = 40;
const ID_OPACITY: usize = 60;
const ID_BACKGROUND: usize = 70;
const ID_STATS_WINDOW: usize = 80;
const ID_STATS_CUMUL: usize = 81;
const ID_OPEN_CFG: usize = 50;
const ID_RELOAD: usize = 51;
const ID_QUIT: usize = 99;

fn hint(label: &str, hk: &str) -> Vec<u16> {
    if hk.trim().is_empty() { wide(label) } else { wide(&format!("{label}\t{hk}")) }
}

/// Affiche le menu (boucle modale) et renvoie l'action choisie.
/// Doit être appelé SANS emprunt de l'App (le menu pompe des messages).
pub fn show_menu(hwnd: HWND, st: &MenuState) -> Option<MenuAction> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let presets = CreatePopupMenu().ok()?;
        let anchors = CreatePopupMenu().ok()?;
        let opacity = CreatePopupMenu().ok()?;
        let background = CreatePopupMenu().ok()?;
        let stats = CreatePopupMenu().ok()?;
        let mut keep = Vec::new(); // garde les chaînes UTF-16 vivantes
        let mut item = |m: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: Vec<u16>| {
            let _ = AppendMenuW(m, flags, id, PCWSTR(text.as_ptr()));
            keep.push(text);
        };
        let chk = |b: bool| if b { MF_CHECKED } else { MF_UNCHECKED };

        for (i, p) in Preset::ALL.iter().enumerate() {
            item(presets, MF_STRING | chk(*p == st.preset), ID_PRESET + i, wide(p.label()));
        }
        for (i, a) in Anchor::ALL.iter().enumerate() {
            item(anchors, MF_STRING | chk(*a == st.anchor), ID_ANCHOR + i, wide(a.label()));
        }

        // Coche la valeur la plus proche de la valeur actuelle.
        let nearest = |steps: &[u8], v: u8| *steps.iter().min_by_key(|&&s| (s as i32 - v as i32).abs()).unwrap_or(&100);
        let op_sel = nearest(&OPACITY_STEPS, st.opacity_pct);
        for (i, v) in OPACITY_STEPS.iter().enumerate() {
            item(opacity, MF_STRING | chk(*v == op_sel), ID_OPACITY + i, wide(&format!("{v} %")));
        }
        item(opacity, MF_SEPARATOR, 0, wide(""));
        item(opacity, MF_STRING | MF_GRAYED, 0, hint("Plus opaque", &st.hk_opacity_up));
        item(opacity, MF_STRING | MF_GRAYED, 0, hint("Plus transparent", &st.hk_opacity_down));
        item(opacity, MF_STRING | MF_GRAYED, 0, wide("Molette sur l'overlay déverrouillé"));
        let bg_sel = nearest(&BACKGROUND_STEPS, st.background_pct);
        for (i, v) in BACKGROUND_STEPS.iter().enumerate() {
            let label = if *v == 0 { "Aucun (texte seul)".to_owned() } else { format!("{v} %") };
            item(background, MF_STRING | chk(*v == bg_sel), ID_BACKGROUND + i, wide(&label));
        }
        item(background, MF_SEPARATOR, 0, wide(""));
        item(background, MF_STRING | MF_GRAYED, 0, wide("Ctrl + molette sur l'overlay déverrouillé"));
        let win = format!("Fenêtre glissante ({:.0} s)", if st.cumulative { 10.0 } else { st.window_seconds });
        item(stats, MF_STRING | chk(!st.cumulative), ID_STATS_WINDOW, wide(&win));
        item(stats, MF_STRING | chk(st.cumulative), ID_STATS_CUMUL, wide("Depuis le dernier reset (type Afterburner)"));

        item(menu, MF_STRING | chk(st.visible), ID_VISIBLE, hint("Afficher l'overlay", &st.hk_visible));
        item(menu, MF_STRING | chk(st.locked), ID_LOCK, hint("Verrouiller (clics traversants)", &st.hk_lock));
        item(menu, MF_STRING | MF_POPUP, presets.0 as usize, hint("Preset", &st.hk_preset));
        item(menu, MF_STRING | MF_POPUP, anchors.0 as usize, wide("Position"));
        item(menu, MF_STRING | MF_POPUP, opacity.0 as usize, wide("Opacité"));
        item(menu, MF_STRING | MF_POPUP, background.0 as usize, wide("Fond"));
        item(menu, MF_STRING | MF_POPUP, stats.0 as usize, wide("Stats FPS (AVG / Min / Max / 1% Low)"));
        let mon = format!("Écran suivant ({}/{})", st.monitor + 1, st.monitor_count.max(1));
        item(menu, MF_STRING, ID_MONITOR, wide(&mon));
        item(menu, MF_STRING, ID_RESET, hint("Réinitialiser les stats FPS", &st.hk_reset));
        item(menu, MF_SEPARATOR, 0, wide(""));
        item(menu, MF_STRING, ID_OPEN_CFG, wide("Ouvrir config.toml"));
        item(menu, MF_STRING, ID_RELOAD, wide("Recharger la configuration"));
        item(menu, MF_SEPARATOR, 0, wide(""));
        item(menu, MF_STRING, ID_QUIT, wide("Quitter"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Nécessaire pour que le menu se ferme quand on clique ailleurs.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, Some(0), hwnd, None);
        let _ = DestroyMenu(menu); // détruit aussi les sous-menus
        drop(keep);

        let id = cmd.0 as usize;
        Some(match id {
            ID_VISIBLE => MenuAction::ToggleVisible,
            ID_LOCK => MenuAction::ToggleLock,
            i if (ID_PRESET..ID_PRESET + Preset::ALL.len()).contains(&i) => {
                MenuAction::SetPreset(Preset::ALL[i - ID_PRESET])
            }
            i if (ID_ANCHOR..ID_ANCHOR + Anchor::ALL.len()).contains(&i) => {
                MenuAction::SetAnchor(Anchor::ALL[i - ID_ANCHOR])
            }
            ID_MONITOR => MenuAction::NextMonitor,
            i if (ID_OPACITY..ID_OPACITY + OPACITY_STEPS.len()).contains(&i) => {
                MenuAction::SetOpacity(OPACITY_STEPS[i - ID_OPACITY])
            }
            i if (ID_BACKGROUND..ID_BACKGROUND + BACKGROUND_STEPS.len()).contains(&i) => {
                MenuAction::SetBackground(BACKGROUND_STEPS[i - ID_BACKGROUND])
            }
            ID_STATS_WINDOW => MenuAction::SetCumulative(false),
            ID_STATS_CUMUL => MenuAction::SetCumulative(true),
            ID_RESET => MenuAction::ResetStats,
            ID_OPEN_CFG => MenuAction::OpenConfig,
            ID_RELOAD => MenuAction::ReloadConfig,
            ID_QUIT => MenuAction::Quit,
            _ => return None,
        })
    }
}
