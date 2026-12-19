//! Fenêtre overlay Win32 : layered (alpha par pixel), toujours au premier plan,
//! sans bordure, sans activation (ne vole jamais le focus du jeu), click-through
//! quand elle est verrouillée.
//!
//! Boucle : `MsgWaitForMultipleObjectsEx` avec un délai calé sur la prochaine
//! échéance de rendu (`render_hz`). Le thread UI dort entre deux ticks, mais le
//! tick est appelé DIRECTEMENT par la boucle : il ne dépend plus de `WM_TIMER`,
//! message de plus basse priorité que Windows ne génère que si la file est vide
//! et qu'il peut retarder (power throttling / EcoQoS d'un processus en arrière-plan).
//! Un `SetTimer` reste en secours pour les boucles modales (menu, glisser).
//! À chaque tick : vidage du ring de frames, calcul des stats, redessin si
//! nécessaire (au moins 1 fois/s), puis `UpdateLayeredWindow`.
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
use crate::shared::{FRAME_RING_CAPACITY, FpsStatus, FrameSample, MAX_CANDIDATES, Shared, Snapshot};
use crate::stats::{FrameStats, History, RenderPicker};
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
/// Sans snapshot du collecteur depuis ce délai, CPU/GPU/RAM passent à "--".
const METRICS_SILENT: Duration = Duration::from_secs(5);
/// Redessin forcé au moins à cette cadence (l'affichage ne peut pas rester figé
/// même si aucune donnée ne change).
const FORCED_REDRAW: Duration = Duration::from_secs(1);
/// ETW vivant mais muet depuis ce délai alors que le jeu affichait des FPS :
/// la session est recréée (au plus une fois par `ETW_SILENT_COOLDOWN`).
const ETW_SILENT: Duration = Duration::from_secs(15);
const ETW_SILENT_COOLDOWN: Duration = Duration::from_secs(60);
const ETW_LOST_CHECK: Duration = Duration::from_secs(30);
const DEBUG_EVERY: Duration = Duration::from_secs(10);
/// Cadence de mise à jour des CHIFFRES FPS / frametime (4 fois par seconde,
/// comme RTSS) : lisibles, sans scintillement. Le graphe reste à `render_hz`.
const FPS_TEXT_PERIOD: Duration = Duration::from_millis(250);
/// Écart anormal entre deux ticks : signalé dans le journal (diagnostic).
const TICK_STALL: Duration = Duration::from_secs(2);
/// Tolérance : un WM_TIMER (secours) arrivé un peu en avance compte quand même.
const TICK_SLACK: Duration = Duration::from_millis(5);
/// Messages traités au plus entre deux vérifications de l'échéance de rendu :
/// une rafale de messages ne peut pas affamer le rendu.
const MAX_MSGS_PER_TURN: u32 = 64;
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
    /// Choix du processus qui dessine (fenêtre au premier plan ou enfant de launcher).
    picker: RenderPicker,
    /// Processus dont les Present alimentent les stats.
    render_pid: u32,
    candidates: [u32; MAX_CANDIDATES],
    // ---- chiens de garde ----
    etw_seen: u64,
    etw_changed_at: Instant,
    etw_silent_restart: Option<Instant>,
    etw_lost: (u32, u32),
    last_etw_lost_check: Instant,
    last_fps_valid_at: Option<Instant>,
    last_metrics_at: Instant,
    metrics_silent: bool,
    last_draw: Instant,
    surface_retry_at: Instant,
    ulw_failures: u32,
    force_reposition: bool,
    last_debug: Instant,
    // ---- cadence de rendu (indépendante de WM_TIMER) ----
    tick_every: Duration,
    next_tick: Instant,
    last_tick: Instant,
    ticks: u64,
    ticks_at_debug: u64,
    max_tick_gap: Duration,
    closed: bool,
    /// Valeurs FPS affichées (mises à jour tous les FPS_TEXT_PERIOD).
    fps_shown: crate::stats::Computed,
    fps_text_due: Instant,
    last_fps_debug: Instant,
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
            // Secours pendant les boucles modales (menu, glisser) : hors de
            // celles-ci, c'est la boucle principale qui appelle tick_if_due().
            WM_TIMER if wp.0 == TIMER_RENDER => {
                self.tick_if_due();
                Some(Post::None)
            }
            WM_APP_METRICS => {
                self.last_metrics_at = Instant::now();
                if self.metrics_silent {
                    self.metrics_silent = false;
                    crate::log_info!("Collecteur: mises à jour rétablies");
                }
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

    /// Millisecondes avant la prochaine échéance de rendu (délai d'attente de
    /// la boucle de messages).
    fn ms_until_tick(&self) -> u32 {
        self.next_tick.saturating_duration_since(Instant::now()).as_millis().min(1000) as u32
    }

    /// Appelé par la boucle principale après chaque lot de messages, et par le
    /// WM_TIMER de secours : exécute un tick si l'échéance est atteinte.
    fn tick_if_due(&mut self) {
        if self.closed {
            return;
        }
        let now = Instant::now();
        if now + TICK_SLACK < self.next_tick {
            return;
        }
        let gap = now.duration_since(self.last_tick);
        if gap >= TICK_STALL {
            crate::log_warn!("Rendu: aucun tick pendant {:.1} s (thread UI retardé), reprise", gap.as_secs_f32());
        }
        self.max_tick_gap = self.max_tick_gap.max(gap);
        self.last_tick = now;
        self.next_tick = now + self.tick_every;
        self.ticks += 1;
        self.tick();
    }

    fn tick(&mut self) {
        // 1) Frames ETW -> stats (le ring est vidé même si l'overlay est masqué).
        //    Tri par horodatage : robustesse si des événements arrivent décalés.
        self.batch.clear();
        while self.batch.len() < self.batch.capacity()
            && let Ok(s) = self.frames_in.pop()
        {
            self.batch.push(s);
        }
        self.batch.sort_unstable_by_key(|s| s.qpc);
        let now_qpc = qpc_now();
        for s in &self.batch {
            self.picker.observe(s.pid, s.qpc);
        }
        // Processus qui dessine réellement : la fenêtre au premier plan, ou un
        // enfant de celle-ci (launcher) s'il est seul à présenter des images.
        self.candidates = self.shared.candidates();
        let rp = self.picker.choose(&self.candidates, now_qpc);
        if rp != self.render_pid {
            if self.cfg.general.debug_log {
                crate::log_info!(
                    "[debug] FPS: processus mesuré {} -> {rp} (candidats {:?})",
                    self.render_pid,
                    self.candidates
                );
            }
            self.render_pid = rp;
            // Alt-Tab / changement de cible : l'écart avant la prochaine image
            // du jeu n'est pas un frametime.
            self.stats.mark_gap();
        }
        let mut got = 0usize;
        for &s in &self.batch {
            if s.pid == rp {
                self.stats.push(s);
                got += 1;
            }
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
            } else {
                self.etw_silence_watchdog();
            }
        }
        self.metrics_watchdog();
        if self.cfg.general.debug_log && self.last_debug.elapsed() >= DEBUG_EVERY {
            self.last_debug = Instant::now();
            self.debug_report();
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
            // Chiffres affichés : rafraîchis tous les 250 ms, ou tout de suite
            // si la mesure devient valide / invalide (jamais de valeur périmée).
            let now = Instant::now();
            if c.valid != self.fps_shown.valid || now >= self.fps_text_due {
                self.fps_shown = c;
                self.fps_text_due = now + FPS_TEXT_PERIOD;
            }
            // Diagnostic FPS seconde par seconde (option debug_log) : permet de
            // voir, en mouvement, si une autre swapchain prend la main.
            if self.cfg.general.debug_log && self.last_fps_debug.elapsed() >= Duration::from_secs(1) {
                self.last_fps_debug = now;
                let (main, list) = self.stats.swapchains(now_qpc);
                let mut chains: heapless::String<160> = heapless::String::new();
                for (id, n) in list.iter().filter(|(id, _)| *id != 0) {
                    use std::fmt::Write;
                    let mark = if *id == main { "*" } else { "" };
                    let _ = write!(chains, " {mark}{id:x}={n}");
                }
                crate::log_info!(
                    "[debug] FPS 1s: pid {} affiché {:.0} (frametime {:.2} ms), Present/s par swapchain [*=mesurée]:{chains}, bascules {}",
                    self.render_pid,
                    c.fps_now,
                    c.frametime_ms,
                    self.stats.swapchain_switches
                );
            }
            if c.valid {
                self.last_fps_valid_at = Some(Instant::now());
            }
            self.last_valid = c.valid;
        }
        // Redessin périodique garanti : aucune valeur ne peut rester affichée
        // indéfiniment sans être réévaluée.
        if self.last_draw.elapsed() >= FORCED_REDRAW {
            self.dirty = true;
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

    /// ETW vivant mais plus aucun événement (tampons perdus, fournisseur
    /// désactivé par un autre outil...) alors que le jeu affichait des FPS :
    /// on recrée la session. Signale aussi les pertes d'événements.
    fn etw_silence_watchdog(&mut self) {
        let Some(e) = self.etw.as_ref() else { return };
        let n = e.event_count();
        if n != self.etw_seen {
            self.etw_seen = n;
            self.etw_changed_at = Instant::now();
        } else if self.etw_changed_at.elapsed() >= ETW_SILENT
            && self.last_fps_valid_at.is_some_and(|t| t.elapsed() < ETW_SILENT_COOLDOWN)
            && self.etw_silent_restart.is_none_or(|t| t.elapsed() >= ETW_SILENT_COOLDOWN)
        {
            crate::log_warn!(
                "ETW: aucun événement depuis {:.0} s alors que le jeu affichait des FPS -> session recréée",
                self.etw_changed_at.elapsed().as_secs_f32()
            );
            self.etw_silent_restart = Some(Instant::now());
            self.etw = None;
            self.start_etw();
            return;
        }
        if self.last_etw_lost_check.elapsed() >= ETW_LOST_CHECK {
            self.last_etw_lost_check = Instant::now();
            if let Some((ev, buf)) = e.lost_counts()
                && (ev, buf) != self.etw_lost
            {
                if ev > self.etw_lost.0 || buf > self.etw_lost.1 {
                    crate::log_warn!("ETW: {ev} événements et {buf} tampons perdus depuis le démarrage de la session");
                }
                self.etw_lost = (ev, buf);
            }
        }
    }

    /// Collecteur muet (ne devrait plus arriver : il ne fait aucun appel
    /// bloquant) : on n'affiche pas de valeurs figées.
    fn metrics_watchdog(&mut self) {
        if !self.metrics_silent && self.last_metrics_at.elapsed() >= METRICS_SILENT {
            self.metrics_silent = true;
            crate::log_error!(
                "Collecteur: aucun snapshot depuis {:.0} s -> CPU/GPU/RAM affichés \"--\"",
                self.last_metrics_at.elapsed().as_secs_f32()
            );
            let cores = self.snap.cpu_core_count;
            self.snap = Snapshot { cpu_core_count: cores, ..Snapshot::default() };
            self.dirty = true;
        }
    }

    fn debug_report(&mut self) {
        let secs = DEBUG_EVERY.as_secs_f32();
        crate::log_info!(
            "[debug] Rendu: {:.1} ticks/s (attendu {:.1}), écart max {} ms",
            (self.ticks - self.ticks_at_debug) as f32 / secs,
            1.0 / self.tick_every.as_secs_f32(),
            self.max_tick_gap.as_millis()
        );
        self.ticks_at_debug = self.ticks;
        if let Some(e) = self.etw.as_ref() {
            let (c, start_only) = e.present_counts();
            crate::log_info!(
                "[debug] Present: {} images comptées, {} sans image (échec/réessai/occlusion), {} imbriqués ignorés, {} Stop perdus{}",
                c.frames,
                c.failed,
                c.nested,
                c.lost_stop,
                if start_only { " — MODE REPLI Present_Start seul" } else { "" }
            );
        }
        self.max_tick_gap = Duration::ZERO;
        let etw = self
            .etw
            .as_ref()
            .map_or("arrêtée".to_owned(), |e| format!("{} événements, vivante={}", e.event_count(), e.is_alive()));
        crate::log_info!(
            "[debug] UI: dernier rendu il y a {} ms, échecs affichage {}, snapshot il y a {} ms, FPS pid {} (candidats {:?}, valides={}), ETW {etw} ({:?})",
            self.last_draw.elapsed().as_millis(),
            self.ulw_failures,
            self.last_metrics_at.elapsed().as_millis(),
            self.render_pid,
            self.candidates,
            self.last_valid,
            self.shared.fps_status()
        );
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
        if self.surface.is_none() {
            // Surface perdue (création ratée pendant un changement de mode
            // d'affichage) : on réessaie chaque seconde au lieu de rester figé.
            if Instant::now() >= self.surface_retry_at {
                self.surface_retry_at = Instant::now() + Duration::from_secs(1);
                self.relayout();
            }
            return;
        }
        // Position et taille toujours explicites (sauf pendant un glisser, où
        // Windows déplace la fenêtre) : un UpdateLayeredWindow sans elles peut
        // réussir sans que DWM n'affiche le nouveau contenu si la fenêtre a été
        // redimensionnée ou déplacée par un tiers (changement de mode du jeu).
        let reposition = reposition || self.force_reposition || !self.dragging;
        let Some(surface) = self.surface.as_mut() else { return };
        let (w, h) = (surface.w, surface.h);
        {
            let view = View {
                cfg: &self.cfg,
                theme: &self.theme,
                fonts: &self.fonts,
                scale: self.scale,
                fps: self.fps_shown,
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
        let r = unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                None,
                reposition.then_some(&pos as *const _),
                reposition.then_some(&size as *const _),
                Some(surface.dc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        };
        match r {
            Ok(()) => {
                if self.ulw_failures > 0 {
                    crate::log_info!("Affichage rétabli après {} échecs", self.ulw_failures);
                }
                self.ulw_failures = 0;
                self.force_reposition = false;
                self.last_draw = Instant::now();
            }
            Err(e) => {
                self.ulw_failures += 1;
                if self.ulw_failures == 1 || self.ulw_failures % 100 == 0 {
                    crate::log_warn!("UpdateLayeredWindow a échoué ({} fois) : {e}", self.ulw_failures);
                }
                // Prochain essai : position + taille explicites ; si ça persiste,
                // surface recréée (DC / bitmap invalidés par un changement de mode).
                self.force_reposition = true;
                if self.ulw_failures % 10 == 0 {
                    self.surface = None;
                }
                // Évite de marteler : on retentera au prochain redessin forcé.
                self.last_draw = Instant::now();
            }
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
            if self.surface.is_none() {
                crate::log_warn!("Surface {w}x{h} impossible à créer, nouvel essai dans 1 s");
                self.surface_retry_at = Instant::now() + Duration::from_secs(1);
            }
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
                self.fps_text_due = Instant::now();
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
        self.etw_seen = 0;
        self.etw_changed_at = Instant::now();
        self.etw_lost = (0, 0);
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
        self.tick_every = Duration::from_millis(ms as u64);
        self.next_tick = self.next_tick.min(Instant::now() + self.tick_every);
        unsafe {
            // Secours uniquement (boucles modales) ; voir tick_if_due().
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
        self.closed = true;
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
    opt_out_of_throttling();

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
        render_pid: 0,
        picker: RenderPicker::new(qpc_freq()),
        candidates: [0; MAX_CANDIDATES],
        etw_seen: 0,
        etw_changed_at: Instant::now(),
        etw_silent_restart: None,
        etw_lost: (0, 0),
        last_etw_lost_check: Instant::now(),
        last_fps_valid_at: None,
        last_metrics_at: Instant::now(),
        metrics_silent: false,
        last_draw: Instant::now(),
        surface_retry_at: Instant::now(),
        ulw_failures: 0,
        force_reposition: false,
        last_debug: Instant::now(),
        tick_every: Duration::from_millis(100),
        next_tick: Instant::now(),
        last_tick: Instant::now(),
        ticks: 0,
        ticks_at_debug: 0,
        max_tick_gap: Duration::ZERO,
        closed: false,
        fps_shown: Default::default(),
        fps_text_due: Instant::now(),
        last_fps_debug: Instant::now(),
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

    // ---- boucle de messages + rendu ----
    // Plus de GetMessageW : on attend « un message OU l'échéance du prochain
    // rendu », puis on appelle le tick nous-mêmes. Le rendu ne dépend donc plus
    // de WM_TIMER (basse priorité, retardable) ni de l'arrivée d'un message.
    let mut msg = MSG::default();
    'run: loop {
        let wait = APP.with(|c| c.try_borrow().ok().and_then(|a| a.as_ref().map(App::ms_until_tick))).unwrap_or(50);
        if wait > 0 {
            unsafe {
                MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
        let mut n = 0;
        while n < MAX_MSGS_PER_TURN && unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == WM_QUIT {
                break 'run;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            n += 1;
        }
        APP.with(|c| {
            if let Ok(mut g) = c.try_borrow_mut()
                && let Some(app) = g.as_mut()
            {
                app.tick_if_due();
            }
        });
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

/// Windows 11 bride (EcoQoS : cœurs lents, minuteries ralenties) les processus
/// qui n'ont pas de fenêtre au premier plan — exactement le cas d'un overlay
/// pendant qu'un jeu tourne. On s'en exclut, et le thread UI (quelques
/// dizaines de µs de travail par tick) passe en priorité « au-dessus de la
/// normale » pour ne pas être affamé quand le jeu sature tous les cœurs.
fn opt_out_of_throttling() {
    use windows::Win32::System::Threading::*;
    let set = |mask: u32| {
        let st = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: mask,
            StateMask: 0, // 0 = bridage désactivé pour les bits de ControlMask
        };
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                &st as *const _ as *const core::ffi::c_void,
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
    };
    // IGNORE_TIMER_RESOLUTION n'existe qu'à partir de Windows 11 : repli sans.
    let full = PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION;
    if let Err(e) = set(full).or_else(|_| set(PROCESS_POWER_THROTTLING_EXECUTION_SPEED)) {
        crate::log_warn!("Exclusion du bridage d'énergie impossible : {e}");
    }
    unsafe {
        if let Err(e) = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) {
            crate::log_warn!("Priorité du thread UI inchangée : {e}");
        }
    }
}

pub fn message_box(text: &str) {
    let t = wide(text);
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("PerfOverlay"), MB_OK | MB_ICONWARNING);
    }
}
