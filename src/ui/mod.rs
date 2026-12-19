//! Les trois presets visuels. Chaque preset est une fonction de mise en page
//! unique qui sert à la fois à mesurer (taille de fenêtre) et à dessiner.

mod bar;
pub mod fmt;
mod full;
mod minimal;

use crate::config::{Config, Preset};
use crate::parse::Rgba;
use crate::render::canvas::Canvas;
use crate::render::text::Fonts;
use crate::render::{Painter, Theme};
use crate::shared::{FpsStatus, MAX_CORES, Snapshot};
use crate::stats::{Computed, FrameStats, History};

/// Nombre d'échantillons conservés pour les courbes de charge CPU/GPU.
pub const HIST: usize = 256;
/// Frames examinées pour l'échelle du graphe frametime (≥ largeur du graphe).
pub const FT_GRAPH_COLS: usize = 640;

pub struct View<'a> {
    pub cfg: &'a Config,
    pub theme: &'a Theme,
    pub fonts: &'a Fonts,
    pub scale: f32,
    pub fps: Computed,
    pub fps_status: FpsStatus,
    pub snap: &'a Snapshot,
    pub ping_ms: f32,
    pub frames: Option<&'a FrameStats>,
    /// Échelle verticale du graphe frametime (ms), lissée par l'App.
    pub ft_scale: f32,
    pub cpu_hist: Option<&'a History<HIST>>,
    pub gpu_hist: Option<&'a History<HIST>>,
    pub unlocked: bool,
    /// Largeur imposée (mode barre = largeur de l'écran).
    pub bar_width: i32,
}

impl View<'_> {
    pub fn px(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    pub fn temp_color(&self, t: f32) -> Rgba {
        if !t.is_finite() || t < 80.0 {
            self.theme.text
        } else if t < 90.0 {
            self.theme.warn
        } else {
            self.theme.bad
        }
    }

    pub fn load_color(&self, v: f32) -> Rgba {
        if v.is_finite() && v >= 95.0 { self.theme.warn } else { self.theme.accent }
    }

    pub fn fps_available(&self) -> bool {
        self.cfg.fps.enabled && self.fps_status == FpsStatus::Running
    }

    /// Message court expliquant pourquoi les FPS sont absents.
    pub fn fps_reason(&self) -> Option<&'static str> {
        if !self.cfg.fps.enabled {
            return None;
        }
        match self.fps_status {
            FpsStatus::AccessDenied => Some("FPS: droits ETW manquants"),
            FpsStatus::Error => Some("FPS: erreur ETW (voir log)"),
            FpsStatus::Starting => Some("FPS: démarrage..."),
            FpsStatus::Running if !self.fps.valid => Some("FPS: aucun rendu détecté"),
            _ => None,
        }
    }

    fn background(&self, p: &mut Painter, w: i32, h: i32) {
        let mut bg = self.theme.bg;
        if self.unlocked {
            // Alpha non nul pour pouvoir attraper la fenêtre partout, mais assez
            // faible pour voir le réglage d'opacité du fond en direct.
            bg.a = bg.a.max(0x10);
        }
        p.background(w, h, self.theme.radius, bg);
        // Fond (presque) transparent : ombre sous le texte pour rester lisible.
        if bg.a < 0x60 {
            p.set_text_shadow(Some(Rgba::new(0, 0, 0, 0xB0)));
        }
        if self.unlocked {
            p.outline(w, h, self.theme.accent);
        }
    }
}

/// Dessine (ou mesure si `cv` est `None`) et renvoie la taille (w, h).
pub fn render(preset: Preset, cv: Option<&mut Canvas>, v: &View) -> (i32, i32) {
    match preset {
        Preset::Minimal => minimal::draw(cv, v),
        Preset::Full => full::draw(cv, v),
        Preset::Bar => bar::draw(cv, v),
    }
}

/// Données "pire cas" (valeurs les plus larges) pour dimensionner la fenêtre
/// une fois pour toutes : la taille ne varie pas avec les valeurs affichées.
pub fn worst_case(core_count: u8) -> (Snapshot, Computed) {
    let snap = Snapshot {
        seq: 0,
        cpu_usage: 100.0,
        cpu_cores: [100.0; MAX_CORES],
        cpu_core_count: core_count,
        cpu_freq_mhz: 9999.0,
        cpu_temp_c: 105.0,
        ram_used_gb: 999.9,
        ram_total_gb: 999.9,
        gpu_usage: 100.0,
        gpu_temp_c: 105.0,
        gpu_clock_mhz: 9999.0,
        vram_used_gb: 99.9,
        vram_total_gb: 99.9,
        net_down_bps: 999_000.0,
        net_up_bps: 999_000.0,
        audio_period_ms: 99.9,
        audio_rate_khz: 192.0,
    };
    let fps = Computed {
        valid: true,
        fps_now: 9999.0,
        frametime_ms: 999.9,
        avg: 9999.0,
        min: 9999.0,
        max: 9999.0,
        low1: 9999.0,
        frames: 0,
    };
    (snap, fps)
}

/// Aperçu visuel hors Windows : `cargo test -- --ignored render_previews`
/// avec PERFOVERLAY_PREVIEW_FONT=<ttf> et PERFOVERLAY_PREVIEW_DIR=<dossier>.
/// Écrit un fichier BGRA brut par preset (+ largeur/hauteur dans le nom).
#[cfg(test)]
mod preview {
    use super::*;
    use crate::shared::FrameSample;

    #[test]
    #[ignore]
    fn render_previews() {
        let font_path = std::env::var("PERFOVERLAY_PREVIEW_FONT").expect("PERFOVERLAY_PREVIEW_FONT");
        let out = std::path::PathBuf::from(std::env::var("PERFOVERLAY_PREVIEW_DIR").expect("PERFOVERLAY_PREVIEW_DIR"));
        let font = fontdue::Font::from_bytes(std::fs::read(font_path).unwrap(), Default::default()).unwrap();

        let mut cfg = Config::default();
        cfg.metrics.network = true;
        cfg.metrics.audio = true;
        cfg.metrics.cpu_per_core = true;
        if let Ok(v) = std::env::var("PERFOVERLAY_PREVIEW_BG") {
            cfg.theme.background_alpha = v.parse().unwrap();
        }
        let scale = 1.25;
        let fonts = Fonts::new(&font, cfg.theme.font_size * scale);
        let theme = Theme::from_config(&cfg.theme, scale);

        // Frames synthétiques : ~144 FPS avec quelques saccades.
        let freq = 10_000_000i64;
        let mut stats = FrameStats::new(freq, 10.0);
        let mut t = 1_000_000i64;
        stats.push(FrameSample { pid: 1, swapchain: 1, qpc: t });
        for i in 0..1500u32 {
            let ft = 6.94 + ((i as f32) * 0.37).sin() * 0.6 + if i % 97 == 0 { 9.0 } else { 0.0 };
            t += (ft as f64 * freq as f64 / 1000.0) as i64;
            stats.push(FrameSample { pid: 1, swapchain: 1, qpc: t });
        }
        let fps = stats.compute(t);

        let mut snap = Snapshot {
            cpu_usage: 37.0,
            cpu_core_count: 16,
            cpu_freq_mhz: 4625.0,
            cpu_temp_c: 64.0,
            ram_used_gb: 14.2,
            ram_total_gb: 31.9,
            gpu_usage: 96.0,
            gpu_temp_c: 71.0,
            gpu_clock_mhz: 2610.0,
            vram_used_gb: 9.4,
            vram_total_gb: 16.0,
            net_down_bps: 1_240_000.0,
            net_up_bps: 85_000.0,
            audio_period_ms: 10.0,
            audio_rate_khz: 48.0,
            ..Snapshot::default()
        };
        for i in 0..16 {
            snap.cpu_cores[i] = (20.0 + 70.0 * ((i as f32 * 1.7).sin().abs())).min(100.0);
        }
        let mut cpu_hist = History::<HIST>::new();
        let mut gpu_hist = History::<HIST>::new();
        for i in 0..HIST {
            cpu_hist.push(35.0 + 12.0 * (i as f32 * 0.11).sin());
            gpu_hist.push(90.0 + 8.0 * (i as f32 * 0.07).cos());
        }

        for preset in Preset::ALL {
            cfg.general.preset = preset;
            let (ws, wf) = worst_case(16);
            let measure = View {
                cfg: &cfg,
                theme: &theme,
                fonts: &fonts,
                scale,
                fps: wf,
                fps_status: FpsStatus::Running,
                snap: &ws,
                ping_ms: 999.0,
                frames: None,
                ft_scale: 33.3,
                cpu_hist: None,
                gpu_hist: None,
                unlocked: false,
                bar_width: 1600,
            };
            let (w, h) = render(preset, None, &measure);
            for unlocked in [false, true] {
                let view = View {
                    snap: &snap,
                    fps,
                    ping_ms: 12.0,
                    frames: Some(&stats),
                    cpu_hist: Some(&cpu_hist),
                    gpu_hist: Some(&gpu_hist),
                    unlocked,
                    ..measure
                };
                let mut px = vec![0u32; (w * h) as usize];
                let mut cv = Canvas::new(&mut px, w, h);
                render(preset, Some(&mut cv), &view);
                let bytes: Vec<u8> = px.iter().flat_map(|p| p.to_le_bytes()).collect();
                let name = format!("{}{}_{}x{}.bgra", preset.as_str(), if unlocked { "_unlocked" } else { "" }, w, h);
                std::fs::write(out.join(name), bytes).unwrap();
            }
        }
    }
}
