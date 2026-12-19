//! Fenêtre overlay Win32 : layered (alpha par pixel), toujours au premier plan,
//! sans bordure, sans activation (ne vole jamais le focus du jeu), click-through
//! quand elle est verrouillée.
//!
//! Boucle : `GetMessageW` bloquant + un timer à `render_hz`. Le thread UI dort
//! entre deux ticks. À chaque tick : vidage du ring de frames, calcul des stats,
//! redessin uniquement si quelque chose a changé, puis `UpdateLayeredWindow`.
//!
//! Ré-entrance : l'état vit dans un `RefCell` thread-local. Les messages envoyés
//! de façon synchrone pendant qu'on le tient (ex. `SetWindowPos`) tombent sur
//! `try_borrow_mut` qui échoue -> `DefWindowProc`. Les actions qui pompent des
//! messages (menu, quitter, ouvrir un fichier) sont exécutées hors emprunt.

use crate::config::{self, Anchor, Config, Preset};
use crate::hotkeys::{self, HotkeyAction};
use crate::metrics::{self, WM_APP_CONFIG_CHANGED, WM_APP_METRICS, fps_etw};
use crate::render::Theme;
use crate::render::canvas::Canvas;
use crate::render::text::{Fonts, load_font};
use crate::shared::{FRAME_RING_CAPACITY, FpsStatus, FrameSample, Shared, Snapshot};
use crate::stats::{FrameStats, History};
use crate::tray::{self, MenuAction, MenuState, Tray, WM_APP_TRAY};
use crate::ui::{self, HIST, View};
use crate::util::{qpc_freq, qpc_now, wide, wide_os};
use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

const TIMER_RENDER: usize = 1;
const SAVE_DEBOUNCE: Duration = Duration::from_millis(800);
/// Overlay masqué : on ne fait que vider le ring de frames, 4 fois par seconde.
const HIDDEN_TICK_MS: u32 = 250;
/// Nouvel essai de démarrage ETW après une erreur (session tuée, quota...).
const ETW_RETRY: Duration = Duration::from_secs(30);
/// Message interne : la fenêtre au premier plan a changé (Alt-Tab, lancement d'un jeu).
/// (WM_APP + 1/2 : metrics, + 10 : icône de notification.)
const WM_APP_FOREGROUND: u32 = 0x8000 + 11;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
/// HWND de l'overlay pour le callback WinEvent (qui n'a pas de contexte).
static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);

/// Hook WinEvent "hors contexte" : aucune DLL injectée, Windows nous rappelle
/// sur notre propre thread UI, pendant `GetMessageW`. Coût nul hors Alt-Tab.
unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, fg: HWND, _: i32, _: i32, _: u32, _: u32) {
    let h = OVERLAY_HWND.load(Ordering::Relaxed);
    if h != 0 && fg.0 as isize != h {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_FOREGROUND, WPARAM(0), LPARAM(0));
        }
    }
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

// ---------------------------------------------------------------------------
// Surface (DIB section 32 bits)
// ---------------------------------------------------------------------------

struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl Surface {
    fn new(w: i32, h: i32) -> Option<Self> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bmp.into());
            Some(Self { dc, bmp, old, bits: bits as *mut u32, w, h })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

// ---------------------------------------------------------------------------
// Écrans
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Monitor {
    handle: HMONITOR,
    rect: RECT,
    primary: bool,
}

fn enumerate_monitors() -> Vec<Monitor> {
    unsafe extern "system" fn cb(hm: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<Monitor>) };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(hm, &mut mi) }.as_bool() {
            list.push(Monitor { handle: hm, rect: mi.rcMonitor, primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0 });
        }
        BOOL(1)
    }
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut list as *mut _ as isize));
    }
    // Écran principal = 0, puis de gauche à droite.
    list.sort_by_key(|m| (!m.primary, m.rect.left, m.rect.top));
    list
}

fn monitor_scale(m: &Monitor) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(m.handle, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x.max(48) as f32 / 96.0
}

// ---------------------------------------------------------------------------
// App
// ---------------------------------------------------------------------------

enum Post {
    None,
    Menu(MenuState),
    OpenConfig(PathBuf),
    Quit,
}

pub struct App {
    hwnd: HWND,
    cfg: Config,
    cfg_path: PathBuf,
    shared: Arc<Shared>,

    snap_out: triple_buffer::Output<Snapshot>,
    snap: Snapshot,
    frames_in: rtrb::Consumer<FrameSample>,
    /// Lot pré-alloué : les Present d'un tick sont triés avant d'entrer dans les stats.
    batch: Vec<FrameSample>,
    etw: Option<fps_etw::EtwSession>,
    last_etw_check: Instant,
    last_etw_start: Instant,
    /// Dernier processus ciblé vu par l'UI (détection des Alt-Tab).
    last_target_pid: u32,
    /// Échelle du graphe frametime (ms), lissée pour éviter les sauts.
    ft_scale: f32,
    /// Dernière fenêtre glissante choisie (restaurée en quittant le mode cumulatif).
    last_window_seconds: f32,
    stats: FrameStats,
    cpu_hist: History<HIST>,
    gpu_hist: History<HIST>,

    font: fontdue::Font,
    font_path: String,
    fonts: Fonts,
    font_px: f32,
    theme: Theme,
    scale: f32,

    monitors: Vec<Monitor>,
    surface: Option<Surface>,
    pos: (i32, i32),
    shown: bool,
    dirty: bool,
    dragging: bool,
    last_valid: bool,

    tray: Tray,
    save_due: Option<Instant>,
    last_topmost: Instant,
    fg_hook: HWINEVENTHOOK,
}

impl App {
    fn handle(&mut self, msg: u32, wp: WPARAM, _lp: LPARAM) -> Option<Post> {
        match msg {
            WM_TIMER if wp.0 == TIMER_RENDER => {
                self.tick();
                Some(Post::None)
            }
            WM_APP_METRICS => {
                if self.snap_out.updated() {
                    let cores_before = self.snap.cpu_core_count;
                    self.snap = *self.snap_out.read();
                    self.cpu_hist.push(self.snap.cpu_usage);
                    self.gpu_hist.push(self.snap.gpu_usage);
                    self.dirty = true;
                    // Le nombre de cœurs n'est connu qu'au 1er échantillon : il
                    // détermine la hauteur du mode complet (barres par cœur).
                    if self.snap.cpu_core_count != cores_before && self.cfg.metrics.cpu_per_core {
                        self.relayout();
                    }
                }
                Some(Post::None)
            }
            WM_APP_CONFIG_CHANGED => {
                self.reload_config();
                Some(Post::None)
            }
            // Un jeu (borderless) qui passe au premier plan peut repasser
            // devant nous : on se remet immédiatement au-dessus.
            WM_APP_FOREGROUND => {
                if self.cfg.general.visible {
                    self.assert_topmost();
                }
                Some(Post::None)
            }
            // Fermeture de session / arrêt de Windows : le processus peut être
            // tué juste après -> sauvegarde et arrêt ETW (pas de session orpheline).
            WM_ENDSESSION if wp.0 != 0 => {
                self.flush_save();
                self.etw = None;
                Some(Post::None)
            }
            WM_HOTKEY => {
                let action = HotkeyAction::from_id(wp.0)?;
                Some(match action {
                    HotkeyAction::ToggleVisible => self.menu_action(MenuAction::ToggleVisible),
                    HotkeyAction::ToggleLock => self.menu_action(MenuAction::ToggleLock),
                    HotkeyAction::NextPreset => self.menu_action(MenuAction::SetPreset(self.cfg.general.preset.next())),
                    HotkeyAction::ResetStats => self.menu_action(MenuAction::ResetStats),
                    HotkeyAction::Quit => Post::Quit,
                    HotkeyAction::OpacityUp => self.adjust_background(0.1),
                    HotkeyAction::OpacityDown => self.adjust_background(-0.1),
                })
            }
            WM_APP_TRAY => {
                let ev = (_lp.0 as u32) & 0xFFFF;
                match ev {
                    WM_RBUTTONUP | WM_CONTEXTMENU => Some(Post::Menu(self.menu_state())),
                    WM_LBUTTONDBLCLK => Some(self.menu_action(MenuAction::ToggleVisible)),
                    _ => Some(Post::None),
                }
            }
            WM_NCRBUTTONUP => Some(Post::Menu(self.menu_state())),
            // Overlay déverrouillé : molette = opacité du fond (le texte reste opaque).
            WM_MOUSEWHEEL if !self.cfg.general.locked => {
                let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16;
                let step = if delta > 0 { 0.05 } else { -0.05 };
                Some(self.adjust_background(step))
            }
            WM_ENTERSIZEMOVE => {
                self.dragging = true;
                Some(Post::None)
            }
            WM_EXITSIZEMOVE => {
                self.dragging = false;
                self.on_drag_end();
                Some(Post::None)
            }
            // Pendant un glisser vers un écran d'un autre DPI, on attend la fin
            // du déplacement (on_drag_end refait la mise en page).
            WM_DPICHANGED if self.dragging => Some(Post::None),
            WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE => {
                self.relayout();
                Some(Post::None)
            }
            m if m == TASKBAR_CREATED.load(Ordering::Relaxed) && m != 0 => {
                self.tray.add();
                Some(Post::None)
            }
            _ => None,
        }
    }

    // ---- boucle de rendu ----------------------------------------------------

    fn tick(&mut self) {
        // 1) Frames ETW -> stats (le ring est vidé même si l'overlay est masqué).
        //    Tri par horodatage : robustesse si des événements arrivent décalés.
        self.batch.clear();
        while self.batch.len() < self.batch.capacity()
            && let Ok(s) = self.frames_in.pop()
        {
            self.batch.push(s);
        }
        let got = self.batch.len();
        self.batch.sort_unstable_by_key(|s| s.qpc);
        // Changement de cible (Alt-Tab) : l'écart avant la prochaine image du
        // jeu n'est pas un frametime.
        let pid = self.shared.target_pid.load(Ordering::Relaxed);
        if pid != self.last_target_pid {
            self.last_target_pid = pid;
            self.stats.mark_gap();
        }
        for &s in &self.batch {
            self.stats.push(s);
        }

        // 1b) Chien de garde : si la session ETW s'est arrêtée (stoppée par un
        //     autre outil, par exemple) ou n'a pas pu démarrer, on la relance.
        if self.last_etw_check.elapsed() >= Duration::from_secs(2) {
            self.last_etw_check = Instant::now();
            if self.etw.as_ref().is_some_and(|e| !e.is_alive()) {
                crate::log_warn!("ETW: session arrêtée de l'extérieur, redémarrage");
                self.etw = None;
                self.start_etw();
            } else if self.etw.is_none()
                && self.cfg.fps.enabled
                && self.shared.fps_status() == FpsStatus::Error
                && self.last_etw_start.elapsed() >= ETW_RETRY
            {
                self.start_etw();
            }
        }

        // Masqué : rien à calculer ni à dessiner (le ring est déjà vidé).
        if !self.cfg.general.visible {
            self.flush_due_save();
            return;
        }
        if self.cfg.fps.enabled {
            let c = self.stats.compute(qpc_now());
            if got > 0 || c.valid != self.last_valid {
                self.dirty = true;
            }
            self.last_valid = c.valid;
        }

        // 2) Sauvegarde différée de la config
        self.flush_due_save();

        // 3) Certains jeux se remettent "topmost" : on réaffirme périodiquement
        //    (en plus du hook premier plan).
        if self.last_topmost.elapsed() >= Duration::from_millis(self.cfg.general.topmost_reassert_ms as u64) {
            self.assert_topmost();
        }

        // 4) Redessin seulement si nécessaire
        if self.dirty {
            self.dirty = false;
            self.update_ft_scale();
            self.present(false);
        }
    }

    fn flush_due_save(&mut self) {
        if let Some(due) = self.save_due
            && Instant::now() >= due
        {
            self.save_due = None;
            if let Err(e) = config::save(&self.cfg_path, &self.cfg) {
                crate::log_warn!("Sauvegarde config impossible : {e}");
            }
        }
    }

    fn assert_topmost(&mut self) {
        self.last_topmost = Instant::now();
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOSENDCHANGING,
            );
        }
    }

    /// Échelle du graphe frametime : paliers fixes (33, 50, 66, 100, 200,
    /// 500, 1000 ms). Monte immédiatement pour montrer un pic, redescend en
    /// douceur (~3 s) : plus de "sauts" de la courbe à chaque saccade.
    fn update_ft_scale(&mut self) {
        const STEPS: [f32; 7] = [33.3, 50.0, 66.7, 100.0, 200.0, 500.0, 1000.0];
        let worst = self.stats.recent(ui::FT_GRAPH_COLS).fold(0.0f32, f32::max) * 1.15;
        let target = STEPS.iter().copied().find(|&s| s >= worst).unwrap_or(1000.0);
        self.ft_scale = if target >= self.ft_scale || !self.ft_scale.is_finite() {
            target
        } else {
            // Décroissance par tick, bornée par le palier cible.
            let decay = 1.0 - 0.35 / self.cfg.general.render_hz.max(1) as f32;
            (self.ft_scale * decay).max(target)
        };
    }

    /// Dessine dans la DIB puis pousse vers DWM. `reposition` : applique aussi
    /// position/taille (après un relayout), sinon garde la position actuelle
    /// (important pendant un glisser-déposer).
    fn present(&mut self, reposition: bool) {
        let Some(surface) = self.surface.as_mut() else { return };
        let (w, h) = (surface.w, surface.h);
        {
            let view = View {
                cfg: &self.cfg,
                theme: &self.theme,
                fonts: &self.fonts,
                scale: self.scale,
                fps: self.stats.cur,
                fps_status: self.shared.fps_status(),
                snap: &self.snap,
                ping_ms: self.shared.ping_ms(),
                frames: Some(&self.stats),
                ft_scale: self.ft_scale,
                cpu_hist: Some(&self.cpu_hist),
                gpu_hist: Some(&self.gpu_hist),
                unlocked: !self.cfg.general.locked,
                bar_width: w,
            };
            let mut canvas = Canvas::new(surface.pixels(), w, h);
            ui::render(self.cfg.general.preset, Some(&mut canvas), &view);
        }
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            // Pas d'opacité globale : seul le fond est translucide (alpha par pixel).
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let pos = POINT { x: self.pos.0, y: self.pos.1 };
        let size = SIZE { cx: w, cy: h };
        let src = POINT::default();
        unsafe {
            let _ = UpdateLayeredWindow(
                self.hwnd,
                None,
                reposition.then_some(&pos as *const _),
                reposition.then_some(&size as *const _),
                Some(surface.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
        }
        if !self.shown {
            self.shown = true;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
        }
    }

    // ---- mise en page -------------------------------------------------------

    fn relayout(&mut self) {
        self.monitors = enumerate_monitors();
        let Some(&mon) = self.monitors.get(self.cfg.general.monitor as usize).or_else(|| self.monitors.first()) else {
            return;
        };

        // Échelle DPI de l'écran cible -> tailles de police et marges.
        self.scale = monitor_scale(&mon);
        let px = self.cfg.theme.font_size * self.scale;
        if self.cfg.theme.font_path != self.font_path {
            match load_font(&self.cfg.theme.font_path) {
                Ok(f) => self.font = f,
                Err(e) => crate::log_warn!("Police « {} » : {e}", self.cfg.theme.font_path),
            }
            self.font_path = self.cfg.theme.font_path.clone();
            self.font_px = 0.0;
        }
        if (px - self.font_px).abs() > 0.01 {
            self.fonts = Fonts::new(&self.font, px);
            self.font_px = px;
        }
        self.theme = Theme::from_config(&self.cfg.theme, self.scale);

        // Taille calculée sur des valeurs "pire cas" : elle ne bouge plus ensuite.
        let r = mon.rect;
        let mon_w = r.right - r.left;
        let mon_h = r.bottom - r.top;
        let (wsnap, wfps) = ui::worst_case(self.snap.cpu_core_count);
        let view = View {
            cfg: &self.cfg,
            theme: &self.theme,
            fonts: &self.fonts,
            scale: self.scale,
            fps: wfps,
            fps_status: FpsStatus::Running,
            snap: &wsnap,
            ping_ms: 999.0,
            frames: None,
            ft_scale: 33.3,
            cpu_hist: None,
            gpu_hist: None,
            unlocked: false,
            bar_width: mon_w,
        };
        let (w, h) = ui::render(self.cfg.general.preset, None, &view);
        let (w, h) = (w.clamp(16, mon_w), h.clamp(8, mon_h));

        let g = &self.cfg.general;
        let m = (g.margin as f32 * self.scale).round() as i32;
        let (x, y) = if g.preset == Preset::Bar {
            let y = if g.anchor.is_bottom() { r.bottom - h } else { r.top };
            (r.left, y)
        } else {
            match g.anchor {
                Anchor::TopLeft => (r.left + m, r.top + m),
                Anchor::TopRight => (r.right - w - m, r.top + m),
                Anchor::BottomLeft => (r.left + m, r.bottom - h - m),
                Anchor::BottomRight => (r.right - w - m, r.bottom - h - m),
                Anchor::Custom => {
                    ((r.left + g.offset_x).clamp(r.left, r.right - w), (r.top + g.offset_y).clamp(r.top, r.bottom - h))
                }
            }
        };
        self.pos = (x, y);

        if self.surface.as_ref().is_none_or(|s| s.w != w || s.h != h) {
            self.surface = Surface::new(w, h);
        }
        self.apply_window_flags();
        if self.cfg.general.visible {
            self.present(true);
        }
    }

    fn apply_window_flags(&mut self) {
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            let want = if self.cfg.general.locked { ex | WS_EX_TRANSPARENT.0 } else { ex & !WS_EX_TRANSPARENT.0 };
            if want != ex {
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, want as isize);
            }
            if !self.cfg.general.visible && self.shown {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                self.shown = false;
            }
        }
    }

    // ---- actions -------------------------------------------------------------

    fn menu_state(&self) -> MenuState {
        let g = &self.cfg.general;
        let h = &self.cfg.hotkeys;
        MenuState {
            visible: g.visible,
            locked: g.locked,
            preset: g.preset,
            anchor: g.anchor,
            monitor: g.monitor.min(self.monitors.len().saturating_sub(1) as u32),
            monitor_count: self.monitors.len() as u32,
            background_pct: (self.cfg.theme.background_alpha * 100.0).round() as u8,
            cumulative: self.cfg.fps.window_seconds <= 0.0,
            window_seconds: self.last_window_seconds,
            hk_visible: h.toggle_visible.clone(),
            hk_lock: h.toggle_lock.clone(),
            hk_preset: h.next_preset.clone(),
            hk_reset: h.reset_stats.clone(),
            hk_opacity_up: h.opacity_up.clone(),
            hk_opacity_down: h.opacity_down.clone(),
        }
    }

    fn menu_action(&mut self, a: MenuAction) -> Post {
        let g = &mut self.cfg.general;
        match a {
            MenuAction::ToggleVisible => g.visible = !g.visible,
            MenuAction::ToggleLock => g.locked = !g.locked,
            MenuAction::SetPreset(p) => g.preset = p,
            MenuAction::SetAnchor(an) => g.anchor = an,
            MenuAction::NextMonitor => {
                let n = self.monitors.len().max(1) as u32;
                g.monitor = (g.monitor.min(n - 1) + 1) % n;
            }
            MenuAction::SetBackground(pct) => self.cfg.theme.background_alpha = (pct as f32 / 100.0).clamp(0.0, 1.0),
            MenuAction::SetCumulative(on) => {
                if on {
                    if self.cfg.fps.window_seconds > 0.0 {
                        self.last_window_seconds = self.cfg.fps.window_seconds;
                    }
                    self.cfg.fps.window_seconds = 0.0;
                } else {
                    self.cfg.fps.window_seconds = self.last_window_seconds;
                }
            }
            MenuAction::ResetStats => {
                self.stats.reset();
                self.dirty = true;
                return Post::None;
            }
            MenuAction::OpenConfig => {
                self.flush_save();
                return Post::OpenConfig(self.cfg_path.clone());
            }
            MenuAction::ReloadConfig => {
                self.reload_config();
                return Post::None;
            }
            MenuAction::Quit => return Post::Quit,
        }
        self.config_changed();
        Post::None
    }

    fn adjust_background(&mut self, delta: f32) -> Post {
        let t = &mut self.cfg.theme;
        t.background_alpha = ((t.background_alpha + delta) * 20.0).round().clamp(0.0, 20.0) / 20.0;
        self.config_changed();
        Post::None
    }

    fn start_etw(&mut self) {
        self.last_etw_start = Instant::now();
        let (p, c) = rtrb::RingBuffer::new(FRAME_RING_CAPACITY);
        self.frames_in = c;
        self.etw = fps_etw::start_with_status(p, &self.shared);
    }

    fn on_drag_end(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            if GetWindowRect(self.hwnd, &mut rc).is_err() {
                return;
            }
        }
        self.monitors = enumerate_monitors();
        let hm = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) };
        let idx = self.monitors.iter().position(|m| m.handle == hm).unwrap_or(0);
        let mon = self.monitors.get(idx).copied();
        let g = &mut self.cfg.general;
        g.monitor = idx as u32;
        if let Some(m) = mon {
            if g.preset == Preset::Bar {
                // La barre se colle en haut ou en bas selon la moitié d'écran.
                let mid = (m.rect.top + m.rect.bottom) / 2;
                g.anchor = if (rc.top + rc.bottom) / 2 > mid { Anchor::BottomLeft } else { Anchor::TopLeft };
            } else {
                g.anchor = Anchor::Custom;
                g.offset_x = rc.left - m.rect.left;
                g.offset_y = rc.top - m.rect.top;
            }
        }
        self.config_changed();
    }

    /// Après toute modification de `self.cfg` faite depuis l'overlay.
    fn config_changed(&mut self) {
        self.shared.publish_config(&self.cfg);
        self.save_due = Some(Instant::now() + SAVE_DEBOUNCE);
        self.apply_runtime_settings();
        self.relayout();
        self.dirty = true;
    }

    fn flush_save(&mut self) {
        if self.save_due.take().is_some() {
            let _ = config::save(&self.cfg_path, &self.cfg);
        }
    }

    fn reload_config(&mut self) {
        match config::load(&self.cfg_path) {
            Ok(new) if new == self.cfg => {}
            Ok(new) => {
                if new.fps.window_seconds > 0.0 {
                    self.last_window_seconds = new.fps.window_seconds;
                }
                crate::log_info!("Configuration rechargée");
                let hotkeys_changed = new.hotkeys != self.cfg.hotkeys;
                self.cfg = new;
                self.shared.publish_config(&self.cfg);
                if hotkeys_changed {
                    hotkeys::register_all(self.hwnd, &self.cfg.hotkeys);
                }
                self.apply_runtime_settings();
                self.relayout();
                self.dirty = true;
            }
            Err(e) => crate::log_warn!("config.toml invalide, ignoré : {e}"),
        }
    }

    /// Réglages qui ne passent pas par la mise en page.
    fn apply_runtime_settings(&mut self) {
        self.stats.set_window(self.cfg.fps.window_seconds);
        let ms = if self.cfg.general.visible { 1000 / self.cfg.general.render_hz.max(1) } else { HIDDEN_TICK_MS };
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_RENDER, ms, None);
        }
        // Démarre / arrête la capture ETW selon la config.
        if self.cfg.fps.enabled && self.etw.is_none() && self.shared.fps_status() != FpsStatus::AccessDenied {
            self.start_etw();
        } else if !self.cfg.fps.enabled && self.etw.is_some() {
            self.etw = None;
            self.shared.set_fps_status(FpsStatus::Disabled);
        }
    }
}

impl App {
    /// Libère ce qui est lié à la fenêtre (appelé sur WM_DESTROY, et par Drop).
    fn shutdown(&mut self) {
        self.flush_save();
        hotkeys::unregister_all(self.hwnd);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_RENDER);
            if !self.fg_hook.is_invalid() {
                let _ = UnhookWinEvent(self.fg_hook);
                self.fg_hook = HWINEVENTHOOK::default();
            }
        }
        OVERLAY_HWND.store(0, Ordering::Relaxed);
        self.tray.remove();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// WndProc
// ---------------------------------------------------------------------------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            APP.with(|cell| {
                if let Ok(mut g) = cell.try_borrow_mut()
                    && let Some(app) = g.as_mut()
                {
                    app.shutdown();
                }
            });
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        // Ne jamais prendre le focus du jeu, même quand on clique dessus.
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            let unlocked = APP.with(|a| a.try_borrow().ok().and_then(|a| a.as_ref().map(|a| !a.cfg.general.locked)));
            return LRESULT(if unlocked == Some(true) { HTCAPTION as isize } else { HTTRANSPARENT as isize });
        }
        _ => {}
    }

    let post = APP.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut()?.handle(msg, wp, lp)
    });

    match post {
        None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        Some(p) => {
            run_post(hwnd, p);
            LRESULT(0)
        }
    }
}

/// Actions qui pompent des messages : exécutées sans tenir l'App.
fn run_post(hwnd: HWND, p: Post) {
    match p {
        Post::None => {}
        Post::Menu(state) => {
            if let Some(action) = tray::show_menu(hwnd, &state) {
                let next = APP.with(|cell| {
                    let mut guard = cell.try_borrow_mut().ok()?;
                    Some(guard.as_mut()?.menu_action(action))
                });
                if let Some(next) = next {
                    run_post(hwnd, next);
                }
            }
        }
        Post::OpenConfig(path) => {
            let file = wide_os(path.as_os_str());
            unsafe {
                ShellExecuteW(Some(hwnd), w!("open"), PCWSTR(file.as_ptr()), None, None, SW_SHOWNORMAL);
            }
        }
        Post::Quit => unsafe {
            let _ = DestroyWindow(hwnd);
        },
    }
}

// ---------------------------------------------------------------------------
// Point d'entrée
// ---------------------------------------------------------------------------

pub fn run(cfg_path: PathBuf) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let (cfg, warn) = config::load_or_create(&cfg_path);
    if let Some(w) = warn {
        crate::log_warn!("{w}");
    }
    crate::log_info!("Config : {}", cfg_path.display());

    let shared = Arc::new(Shared::new(cfg.clone()));
    let (snap_in, snap_out) = triple_buffer::TripleBuffer::new(&Snapshot::default()).split();
    let (producer, frames_in) = rtrb::RingBuffer::new(FRAME_RING_CAPACITY);
    let etw = if cfg.fps.enabled {
        fps_etw::start_with_status(producer, &shared)
    } else {
        shared.set_fps_status(FpsStatus::Disabled);
        None
    };

    let font = load_font(&cfg.theme.font_path).map_err(|e| format!("Impossible de charger une police : {e}"))?;

    // ---- fenêtre ----
    let hwnd = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).map_err(|e| e.to_string())?.into();
        let class = w!("PerfOverlayWindow");
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: LoadCursorW(None, IDC_SIZEALL).unwrap_or_default(),
            lpszClassName: class,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err("RegisterClassExW a échoué".into());
        }
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);

        let mut ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if cfg.general.locked {
            ex |= WS_EX_TRANSPARENT;
        }
        CreateWindowExW(ex, class, w!("PerfOverlay"), WS_POPUP, 0, 0, 1, 1, None, None, Some(hinst), None)
            .map_err(|e| format!("CreateWindowExW : {e}"))?
    };
    shared.hwnd.store(hwnd.0 as isize, Ordering::Relaxed);
    OVERLAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    let fg_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_foreground),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if fg_hook.is_invalid() {
        crate::log_warn!("Hook premier plan indisponible : réaffirmation périodique seulement");
    }

    let icon = unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        LoadIconW(Some(hinst), PCWSTR(1 as _)).or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default()
    };

    // ---- threads de collecte ----
    let collector = metrics::spawn_collector(shared.clone(), snap_in, cfg_path.clone());
    let ping = metrics::network::spawn_ping(shared.clone());

    hotkeys::register_all(hwnd, &cfg.hotkeys);

    let fonts = Fonts::new(&font, cfg.theme.font_size);
    let theme = Theme::from_config(&cfg.theme, 1.0);
    let app = App {
        hwnd,
        stats: FrameStats::new(qpc_freq(), cfg.fps.window_seconds),
        last_window_seconds: if cfg.fps.window_seconds > 0.0 { cfg.fps.window_seconds } else { 10.0 },
        font_path: cfg.theme.font_path.clone(),
        cfg,
        cfg_path,
        shared: shared.clone(),
        snap_out,
        snap: Snapshot::default(),
        frames_in,
        batch: Vec::with_capacity(FRAME_RING_CAPACITY),
        etw,
        last_etw_check: Instant::now(),
        last_etw_start: Instant::now(),
        last_target_pid: 0,
        ft_scale: 33.3,
        cpu_hist: History::new(),
        gpu_hist: History::new(),
        font,
        fonts,
        font_px: 0.0,
        theme,
        scale: 1.0,
        monitors: Vec::new(),
        surface: None,
        pos: (0, 0),
        shown: false,
        dirty: true,
        dragging: false,
        last_valid: false,
        tray: Tray::new(hwnd, icon),
        save_due: None,
        last_topmost: Instant::now(),
        fg_hook,
    };
    APP.with(|cell| *cell.borrow_mut() = Some(app));
    APP.with(|cell| {
        if let Some(app) = cell.borrow_mut().as_mut() {
            app.apply_runtime_settings();
            app.relayout();
        }
    });
    crate::log_info!("Overlay prêt");

    // ---- boucle de messages ----
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // ---- arrêt propre ----
    shared.quit.store(true, Ordering::Relaxed);
    let workers = [collector, ping];
    for t in workers.iter().flatten() {
        t.thread().unpark();
    }
    let app = APP.with(|cell| cell.borrow_mut().take());
    drop(app); // sauvegarde, retire l'icône, arrête ETW
    for t in workers.into_iter().flatten() {
        if t.join().is_err() {
            crate::log_warn!("Un thread de collecte s'est terminé en erreur");
        }
    }
    crate::log_info!("Arrêt");
    Ok(())
}

pub fn message_box(text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("PerfOverlay"), MB_OK | MB_ICONWARNING);
    }
}
