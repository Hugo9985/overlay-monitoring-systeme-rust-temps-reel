//! État partagé entre threads.
//!
//! - `Snapshot` : struct `Copy` de taille fixe, publiée par le collecteur via un
//!   triple buffer (aucun verrou, aucune allocation).
//! - `FrameSample` : timestamps QPC des `Present()` du jeu, poussés par le thread
//!   ETW dans un ring SPSC pré-alloué.
//! - `Shared` : atomiques de contrôle + config courante (verrou pris uniquement
//!   lors d'un changement de config, jamais dans les boucles chaudes).

use crate::config::Config;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, Ordering};

pub const MAX_CORES: usize = 64;
/// Processus candidats pour les FPS : la cible + sa famille (launcher...).
pub const MAX_CANDIDATES: usize = 8;
/// Capacité du ring de frames (ETW -> UI). 16384 frames ≈ 16 s à 1000 FPS.
pub const FRAME_RING_CAPACITY: usize = 16_384;

/// Valeur "non disponible" pour les métriques flottantes.
pub const NA: f32 = f32::NAN;

#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    pub seq: u64,
    // CPU
    pub cpu_usage: f32,
    pub cpu_cores: [f32; MAX_CORES],
    pub cpu_core_count: u8,
    pub cpu_freq_mhz: f32,
    pub cpu_temp_c: f32,
    // Mémoire
    pub ram_used_gb: f32,
    pub ram_total_gb: f32,
    // GPU
    pub gpu_usage: f32,
    pub gpu_temp_c: f32,
    pub gpu_clock_mhz: f32,
    pub vram_used_gb: f32,
    pub vram_total_gb: f32,
    // Réseau / audio
    pub net_down_bps: f32,
    pub net_up_bps: f32,
    pub audio_period_ms: f32,
    pub audio_rate_khz: f32,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            seq: 0,
            cpu_usage: NA,
            cpu_cores: [NA; MAX_CORES],
            cpu_core_count: 0,
            cpu_freq_mhz: NA,
            cpu_temp_c: NA,
            ram_used_gb: NA,
            ram_total_gb: NA,
            gpu_usage: NA,
            gpu_temp_c: NA,
            gpu_clock_mhz: NA,
            vram_used_gb: NA,
            vram_total_gb: NA,
            net_down_bps: NA,
            net_up_bps: NA,
            audio_period_ms: NA,
            audio_rate_khz: NA,
        }
    }
}

/// Un `Present()` du processus cible : PID, swapchain, timestamp QPC brut (horloge ETW).
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameSample {
    pub pid: u32,
    /// Adresse de la swapchain dans le jeu : distingue l'image principale des
    /// fenêtres secondaires (launcher, overlay intégré...) qui fausseraient les FPS.
    pub swapchain: u64,
    pub qpc: i64,
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpsStatus {
    Starting = 0,
    Running = 1,
    AccessDenied = 2,
    Error = 3,
    Disabled = 4,
}

impl FpsStatus {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Running,
            2 => Self::AccessDenied,
            3 => Self::Error,
            4 => Self::Disabled,
            _ => Self::Starting,
        }
    }
}

pub struct Shared {
    pub quit: AtomicBool,
    /// HWND de l'overlay (pour PostMessage depuis les threads de collecte).
    pub hwnd: AtomicIsize,
    /// Processus candidats pour les FPS : [0] = fenêtre au premier plan (ou
    /// `target_process`), puis sa famille. 0 = case vide. Écrits par le
    /// collecteur seul ; une lecture "à cheval" sur une mise à jour est sans
    /// conséquence (corrigée au tick suivant).
    candidates: [AtomicU32; MAX_CANDIDATES],
    /// Ping en dixièmes de ms ; `u32::MAX` = indisponible / timeout.
    pub ping_ms_x10: AtomicU32,
    fps_status: AtomicU8,
    /// Config courante + numéro de génération (incrémenté à chaque changement).
    pub config: Mutex<Config>,
    pub config_gen: AtomicU64,
}

impl Shared {
    pub fn new(cfg: Config) -> Self {
        Self {
            quit: AtomicBool::new(false),
            hwnd: AtomicIsize::new(0),
            candidates: [const { AtomicU32::new(0) }; MAX_CANDIDATES],
            ping_ms_x10: AtomicU32::new(u32::MAX),
            fps_status: AtomicU8::new(FpsStatus::Starting as u8),
            config: Mutex::new(cfg),
            config_gen: AtomicU64::new(1),
        }
    }

    pub fn fps_status(&self) -> FpsStatus {
        FpsStatus::from_u8(self.fps_status.load(Ordering::Relaxed))
    }
    pub fn set_fps_status(&self, s: FpsStatus) {
        self.fps_status.store(s as u8, Ordering::Relaxed);
    }

    pub fn set_candidates(&self, list: &[u32; MAX_CANDIDATES]) {
        for (slot, &pid) in self.candidates.iter().zip(list) {
            slot.store(pid, Ordering::Relaxed);
        }
    }

    pub fn candidates(&self) -> [u32; MAX_CANDIDATES] {
        std::array::from_fn(|i| self.candidates[i].load(Ordering::Relaxed))
    }

    pub fn ping_ms(&self) -> f32 {
        match self.ping_ms_x10.load(Ordering::Relaxed) {
            u32::MAX => NA,
            v => v as f32 / 10.0,
        }
    }

    pub fn publish_config(&self, cfg: &Config) {
        *self.config.lock().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
        self.config_gen.fetch_add(1, Ordering::Release);
    }

    /// Clone la config (appelé seulement quand `config_gen` a changé).
    pub fn config_snapshot(&self) -> Config {
        self.config.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn should_quit(&self) -> bool {
        self.quit.load(Ordering::Relaxed)
    }
}
