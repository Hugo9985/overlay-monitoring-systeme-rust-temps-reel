//! Configuration : chargement / validation / sauvegarde de `config.toml`.
//!
//! La lecture passe par serde (tolérante : champs manquants = valeurs par défaut,
//! champs inconnus ignorés). L'écriture passe par un gabarit commenté
//! (`to_toml`) pour que le fichier reste lisible même après une sauvegarde auto.
//! `config/default.toml` est généré par ce même gabarit (vérifié par un test).

use serde::Deserialize;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Preset {
    Minimal,
    #[default]
    Full,
    Bar,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Minimal, Preset::Full, Preset::Bar];

    pub fn next(self) -> Self {
        match self {
            Preset::Minimal => Preset::Full,
            Preset::Full => Preset::Bar,
            Preset::Bar => Preset::Minimal,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Preset::Minimal => "minimal",
            Preset::Full => "full",
            Preset::Bar => "bar",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Preset::Minimal => "Discret (minimal)",
            Preset::Full => "Complet (graphes)",
            Preset::Bar => "Barre / bandeau",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Anchor {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Custom,
}

impl Anchor {
    pub const ALL: [Anchor; 5] =
        [Anchor::TopLeft, Anchor::TopRight, Anchor::BottomLeft, Anchor::BottomRight, Anchor::Custom];
    pub fn as_str(self) -> &'static str {
        match self {
            Anchor::TopLeft => "top-left",
            Anchor::TopRight => "top-right",
            Anchor::BottomLeft => "bottom-left",
            Anchor::BottomRight => "bottom-right",
            Anchor::Custom => "custom",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Anchor::TopLeft => "Haut gauche",
            Anchor::TopRight => "Haut droite",
            Anchor::BottomLeft => "Bas gauche",
            Anchor::BottomRight => "Bas droite",
            Anchor::Custom => "Personnalisé",
        }
    }
    pub fn is_bottom(self) -> bool {
        matches!(self, Anchor::BottomLeft | Anchor::BottomRight)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SensorProvider {
    #[default]
    Auto,
    Hwinfo,
    Lhm,
    None,
}

impl SensorProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            SensorProvider::Auto => "auto",
            SensorProvider::Hwinfo => "hwinfo",
            SensorProvider::Lhm => "lhm",
            SensorProvider::None => "none",
        }
    }
}

// ---------------------------------------------------------------------------
// Sections
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct General {
    pub preset: Preset,
    pub visible: bool,
    pub locked: bool,
    pub monitor: u32,
    pub anchor: Anchor,
    pub offset_x: i32,
    pub offset_y: i32,
    pub margin: i32,
    pub opacity: f32,
    pub render_hz: u32,
    pub metrics_interval_ms: u32,
    pub topmost_reassert_ms: u32,
}

impl Default for General {
    fn default() -> Self {
        Self {
            preset: Preset::Full,
            visible: true,
            locked: true,
            monitor: 0,
            anchor: Anchor::TopLeft,
            offset_x: 20,
            offset_y: 20,
            margin: 12,
            opacity: 1.0,
            render_hz: 10,
            metrics_interval_ms: 500,
            topmost_reassert_ms: 2000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Fps {
    pub enabled: bool,
    pub window_seconds: f32,
    pub target_process: String,
}

impl Default for Fps {
    fn default() -> Self {
        Self { enabled: true, window_seconds: 10.0, target_process: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Metrics {
    pub frametime_graph: bool,
    pub cpu: bool,
    pub cpu_per_core: bool,
    pub cpu_temp: bool,
    pub gpu: bool,
    pub vram: bool,
    pub ram: bool,
    pub load_graph: bool,
    pub network: bool,
    pub ping_host: String,
    pub ping_interval_ms: u32,
    pub audio: bool,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            frametime_graph: true,
            cpu: true,
            cpu_per_core: false,
            cpu_temp: true,
            gpu: true,
            vram: true,
            ram: true,
            load_graph: true,
            network: false,
            ping_host: "1.1.1.1".into(),
            ping_interval_ms: 2000,
            audio: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Sensors {
    pub provider: SensorProvider,
    pub lhm_port: u16,
    pub cpu_temp_label: String,
}

impl Default for Sensors {
    fn default() -> Self {
        Self { provider: SensorProvider::Auto, lhm_port: 8085, cpu_temp_label: String::new() }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    pub toggle_visible: String,
    pub toggle_lock: String,
    pub next_preset: String,
    pub reset_stats: String,
    pub opacity_up: String,
    pub opacity_down: String,
    pub quit: String,
}

impl Default for Hotkeys {
    fn default() -> Self {
        Self {
            toggle_visible: "Ctrl+Shift+F9".into(),
            toggle_lock: "Ctrl+Shift+F10".into(),
            next_preset: "Ctrl+Shift+F11".into(),
            reset_stats: "Ctrl+Shift+F12".into(),
            opacity_up: "Ctrl+Shift+PageUp".into(),
            opacity_down: "Ctrl+Shift+PageDown".into(),
            quit: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Theme {
    pub font_path: String,
    pub font_size: f32,
    pub background: String,
    pub background_alpha: f32,
    pub text: String,
    pub label: String,
    pub accent: String,
    pub good: String,
    pub warn: String,
    pub bad: String,
    pub graph: String,
    pub corner_radius: u32,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            font_path: String::new(),
            font_size: 14.0,
            background: "#0B0E14".into(),
            background_alpha: 0.60,
            text: "#FFFFFF".into(),
            label: "#9AA4B2".into(),
            accent: "#4FC3F7".into(),
            good: "#81C784".into(),
            warn: "#FFB74D".into(),
            bad: "#E57373".into(),
            graph: "#4FC3F7".into(),
            corner_radius: 4,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: General,
    pub fps: Fps,
    pub metrics: Metrics,
    pub sensors: Sensors,
    pub hotkeys: Hotkeys,
    pub theme: Theme,
}

// ---------------------------------------------------------------------------
// Chargement / validation
// ---------------------------------------------------------------------------

impl Config {
    /// Parse un texte TOML puis borne les valeurs hors plage.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        cfg.sanitize();
        Ok(cfg)
    }

    pub fn sanitize(&mut self) {
        let g = &mut self.general;
        g.opacity = clamp_f(g.opacity, 0.1, 1.0, 1.0);
        g.render_hz = g.render_hz.clamp(1, 60);
        g.metrics_interval_ms = g.metrics_interval_ms.clamp(100, 10_000);
        g.topmost_reassert_ms = g.topmost_reassert_ms.clamp(250, 60_000);
        g.margin = g.margin.clamp(0, 500);
        g.monitor = g.monitor.min(15);
        // 0 = cumulatif depuis le reset ; sinon fenêtre glissante de 1 à 60 s.
        let w = self.fps.window_seconds;
        self.fps.window_seconds = if w.is_finite() && w <= 0.0 { 0.0 } else { clamp_f(w, 1.0, 60.0, 10.0) };
        self.metrics.ping_interval_ms = self.metrics.ping_interval_ms.clamp(250, 60_000);
        let t = &mut self.theme;
        t.font_size = clamp_f(t.font_size, 8.0, 48.0, 14.0);
        t.background_alpha = clamp_f(t.background_alpha, 0.0, 1.0, 0.6);
        t.corner_radius = t.corner_radius.min(16);
    }

    /// Sérialise avec le gabarit commenté (format stable, diff-friendly).
    pub fn to_toml(&self) -> String {
        let g = &self.general;
        let f = &self.fps;
        let m = &self.metrics;
        let s = &self.sensors;
        let h = &self.hotkeys;
        let t = &self.theme;
        format!(
            r#"# =============================================================================
#  PerfOverlay — configuration
#  Ce fichier est relu à chaud (modifications prises en compte en ~1 s) et
#  réécrit automatiquement quand vous changez quelque chose depuis l'overlay
#  (déplacement, preset, verrouillage...). Les commentaires sont conservés.
# =============================================================================

[general]
preset = {preset}            # "minimal" | "full" | "bar"
visible = {visible}
locked = {locked}               # true = verrouillé + click-through (les clics passent au jeu)
monitor = {monitor}                 # 0 = écran principal, 1, 2... = autres écrans
anchor = {anchor}         # "top-left" | "top-right" | "bottom-left" | "bottom-right" | "custom"
offset_x = {offset_x}               # position si anchor = "custom" (px depuis le coin haut-gauche de l'écran)
offset_y = {offset_y}
margin = {margin}                 # marge (px) par rapport au bord de l'écran pour les ancres
opacity = {opacity}               # opacité globale de l'overlay (0.1 à 1.0) — aussi : raccourcis, menu, molette
render_hz = {render_hz}              # fréquence de rafraîchissement de l'affichage (1 à 60)
metrics_interval_ms = {metrics_interval_ms}    # fréquence de lecture des capteurs CPU/GPU/RAM (100 à 10000)
topmost_reassert_ms = {topmost_reassert_ms}   # ré-affirme le "toujours au premier plan" (certains jeux le volent)

[fps]
enabled = {fps_enabled}
window_seconds = {window_seconds}       # AVG / Min / Max / 1% Low : fenêtre glissante de 1 à 60 s, ou 0 = depuis le dernier reset
target_process = {target_process}      # vide = jeu au premier plan ; sinon nom d'exe, ex. "cs2.exe"

[metrics]
frametime_graph = {frametime_graph}
cpu = {cpu}
cpu_per_core = {cpu_per_core}
cpu_temp = {cpu_temp}               # nécessite HWiNFO ou LibreHardwareMonitor (voir [sensors])
gpu = {gpu}
vram = {vram}
ram = {ram}
load_graph = {load_graph}             # courbes de charge CPU/GPU (mode complet)
network = {network}               # ping + débit descendant / montant
ping_host = {ping_host}      # IPv4 ou nom d'hôte
ping_interval_ms = {ping_interval_ms}
audio = {audio}                 # période du périphérique audio par défaut (WASAPI)

[sensors]
provider = {provider}             # "auto" | "hwinfo" | "lhm" | "none"
lhm_port = {lhm_port}              # port du serveur web de LibreHardwareMonitor
cpu_temp_label = {cpu_temp_label}         # libellé exact du capteur (vide = détection auto)

[hotkeys]
# Format : "Ctrl+Shift+F9", "Alt+F10", "Win+O"... (évitez Ctrl+Alt = AltGr en AZERTY)
toggle_visible = {toggle_visible}
toggle_lock = {toggle_lock}
next_preset = {next_preset}
reset_stats = {reset_stats}
opacity_up = {opacity_up}           # opacité +10 %
opacity_down = {opacity_down}       # opacité -10 %
quit = {quit}                     # vide = désactivé (quitter via l'icône de la zone de notification)

[theme]
font_path = {font_path}                # vide = Consolas (C:\Windows\Fonts\consola.ttf)
font_size = {font_size}
background = {background}
background_alpha = {background_alpha}      # opacité du fond seul (0 = texte sans fond)
text = {text}
label = {label}
accent = {accent}
good = {good}
warn = {warn}
bad = {bad}
graph = {graph}
corner_radius = {corner_radius}
"#,
            preset = q(g.preset.as_str()),
            visible = g.visible,
            locked = g.locked,
            monitor = g.monitor,
            anchor = q(g.anchor.as_str()),
            offset_x = g.offset_x,
            offset_y = g.offset_y,
            margin = g.margin,
            opacity = fl(g.opacity),
            render_hz = g.render_hz,
            metrics_interval_ms = g.metrics_interval_ms,
            topmost_reassert_ms = g.topmost_reassert_ms,
            fps_enabled = f.enabled,
            window_seconds = fl(f.window_seconds),
            target_process = q(&f.target_process),
            frametime_graph = m.frametime_graph,
            cpu = m.cpu,
            cpu_per_core = m.cpu_per_core,
            cpu_temp = m.cpu_temp,
            gpu = m.gpu,
            vram = m.vram,
            ram = m.ram,
            load_graph = m.load_graph,
            network = m.network,
            ping_host = q(&m.ping_host),
            ping_interval_ms = m.ping_interval_ms,
            audio = m.audio,
            provider = q(s.provider.as_str()),
            lhm_port = s.lhm_port,
            cpu_temp_label = q(&s.cpu_temp_label),
            toggle_visible = q(&h.toggle_visible),
            toggle_lock = q(&h.toggle_lock),
            next_preset = q(&h.next_preset),
            reset_stats = q(&h.reset_stats),
            opacity_up = q(&h.opacity_up),
            opacity_down = q(&h.opacity_down),
            quit = q(&h.quit),
            font_path = q(&t.font_path),
            font_size = fl(t.font_size),
            background = q(&t.background),
            background_alpha = fl(t.background_alpha),
            text = q(&t.text),
            label = q(&t.label),
            accent = q(&t.accent),
            good = q(&t.good),
            warn = q(&t.warn),
            bad = q(&t.bad),
            graph = q(&t.graph),
            corner_radius = t.corner_radius,
        )
    }
}

fn clamp_f(v: f32, lo: f32, hi: f32, fallback: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { fallback }
}

/// Chaîne TOML correctement échappée (chemins Windows avec `\` notamment).
fn q(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

/// Flottant TOML toujours avec une partie décimale (`1.0` et non `1`).
fn fl(v: f32) -> String {
    let r = (v as f64 * 1000.0).round() / 1000.0;
    if r.fract() == 0.0 { format!("{r:.1}") } else { format!("{r}") }
}

// ---------------------------------------------------------------------------
// Fichier
// ---------------------------------------------------------------------------

/// Emplacement du `config.toml` : à côté de l'exe (mode portable) si le dossier
/// est inscriptible, sinon `%APPDATA%\PerfOverlay\config.toml`.
pub fn resolve_path() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let portable = exe_dir.join("config.toml");
    if portable.exists() || dir_writable(&exe_dir) {
        return portable;
    }
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(exe_dir);
    let dir = appdata.join("PerfOverlay");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.toml")
}

fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(".perfoverlay_write_test");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// Charge la config ; crée le fichier par défaut s'il n'existe pas.
/// En cas d'erreur de syntaxe, garde les valeurs par défaut et renvoie l'erreur
/// (le fichier de l'utilisateur n'est PAS écrasé).
pub fn load_or_create(path: &Path) -> (Config, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => match Config::parse(&text) {
            Ok(cfg) => (cfg, None),
            Err(e) => (Config::default(), Some(format!("config.toml invalide : {e}"))),
        },
        Err(_) => {
            let cfg = Config::default();
            let warn = save(path, &cfg).err();
            (cfg, warn)
        }
    }
}

pub fn load(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    Config::parse(&text)
}

/// Écriture atomique (fichier temporaire + rename).
pub fn save(path: &Path, cfg: &Config) -> Result<(), String> {
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, cfg.to_toml()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_default() {
        let cfg = Config::default();
        let text = cfg.to_toml();
        let back = Config::parse(&text).expect("le gabarit doit être un TOML valide");
        assert_eq!(cfg, back);
    }

    #[test]
    fn roundtrip_custom_values() {
        let mut cfg = Config::default();
        cfg.general.preset = Preset::Bar;
        cfg.general.anchor = Anchor::Custom;
        cfg.general.offset_x = -1200;
        cfg.general.opacity = 0.85;
        cfg.theme.font_path = r"C:\Windows\Fonts\Cascadia Mono.ttf".into();
        cfg.fps.target_process = "cs2.exe".into();
        let back = Config::parse(&cfg.to_toml()).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn default_file_is_in_sync() {
        let shipped = include_str!("../config/default.toml");
        assert_eq!(
            shipped.replace("\r\n", "\n"),
            Config::default().to_toml(),
            "config/default.toml n'est plus synchronisé : lancez `cargo test -- --ignored regenerate_default_file`"
        );
    }

    #[test]
    #[ignore]
    fn regenerate_default_file() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/config/default.toml");
        std::fs::write(path, Config::default().to_toml()).unwrap();
    }

    #[test]
    fn partial_and_out_of_range() {
        let cfg = Config::parse("[general]\nopacity = 7.0\nrender_hz = 0\n[fps]\nwindow_seconds = 999.0\n").unwrap();
        assert_eq!(cfg.general.opacity, 1.0);
        assert_eq!(cfg.general.render_hz, 1);
        assert_eq!(cfg.fps.window_seconds, 60.0);
        let cumul = Config::parse("[fps]\nwindow_seconds = 0.0\n").unwrap();
        assert_eq!(cumul.fps.window_seconds, 0.0);
        assert_eq!(cfg.metrics, Metrics::default());
    }
}
