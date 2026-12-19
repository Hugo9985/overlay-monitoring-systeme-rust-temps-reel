//! Thread collecteur : lit les capteurs à `metrics_interval_ms`, publie un
//! `Snapshot` via le triple buffer puis réveille l'UI (PostMessage).
//!
//! Cadences (multiples de l'intervalle de base) :
//! - CPU / RAM / GPU / débit réseau : à chaque tick
//! - température CPU (HWiNFO / LHM) : toutes les ~1 s
//! - audio : toutes les ~5 s
//! - processus cible (premier plan) : à chaque tick (coût ~1 µs)
//! - surveillance de config.toml (mtime) : ~1 s

pub mod audio;
pub mod cpu;
pub mod fps_etw;
pub mod gpu;
pub mod memory;
pub mod network;
pub mod pdh;
pub mod sensors;

use crate::config::Config;
use crate::shared::{NA, Shared, Snapshot};
use crate::util::{instant_ago, wide};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId, PostMessageW};

/// Message posté à l'overlay : nouveau snapshot disponible.
pub const WM_APP_METRICS: u32 = 0x8000 + 1;
/// Message posté à l'overlay : config.toml modifié sur disque.
pub const WM_APP_CONFIG_CHANGED: u32 = 0x8000 + 2;

struct Collectors {
    cpu: Option<cpu::Cpu>,
    gpu: gpu::Gpu,
    sensors: Option<sensors::Sensors>,
    net: Option<network::Throughput>,
    audio: Option<audio::Audio>,
    ping_ip: Option<std::net::Ipv4Addr>,
}

impl Collectors {
    fn build(cfg: &Config) -> Self {
        let m = &cfg.metrics;
        Self {
            cpu: m.cpu.then(|| cpu::Cpu::new(m.cpu_per_core)).flatten(),
            gpu: if m.gpu || m.vram { gpu::Gpu::detect(m.gpu, m.vram) } else { gpu::Gpu::None },
            sensors: (m.cpu && m.cpu_temp).then(|| {
                sensors::Sensors::new(cfg.sensors.provider, &cfg.sensors.cpu_temp_label, cfg.sensors.lhm_port)
            }),
            net: m.network.then(network::Throughput::new),
            audio: m.audio.then(audio::Audio::new),
            ping_ip: m.ping_host.trim().parse().ok(),
        }
    }
}

pub fn spawn_collector(
    shared: Arc<Shared>,
    mut out: triple_buffer::Input<Snapshot>,
    config_path: PathBuf,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("collector".into())
        .spawn(move || {
            let mut cfg = shared.config_snapshot();
            let mut gen_seen = shared.config_gen.load(Ordering::Acquire);
            let mut c = Collectors::build(&cfg);
            let mut snap = Snapshot::default();
            let mut target = TargetTracker::new(&cfg.fps.target_process);
            let mut cfg_mtime = mtime(&config_path);
            let mut tick: u64 = 0;
            let mut last_temp = instant_ago(Duration::from_secs(10));
            let mut last_audio = instant_ago(Duration::from_secs(60));
            let mut last_cfg_check = Instant::now();

            while !shared.should_quit() {
                let t0 = Instant::now();

                // Changement de config publié par l'UI -> reconstruire les collecteurs.
                let g = shared.config_gen.load(Ordering::Acquire);
                if g != gen_seen {
                    gen_seen = g;
                    let new_cfg = shared.config_snapshot();
                    if new_cfg.metrics != cfg.metrics || new_cfg.sensors != cfg.sensors {
                        c = Collectors::build(&new_cfg);
                        snap = Snapshot::default();
                    }
                    if new_cfg.fps.target_process != cfg.fps.target_process {
                        target = TargetTracker::new(&new_cfg.fps.target_process);
                    }
                    cfg = new_cfg;
                }

                // Processus cible des FPS.
                let pid = target.update();
                shared.target_pid.store(pid, Ordering::Relaxed);

                snap.seq = snap.seq.wrapping_add(1);
                if let Some(cpu) = c.cpu.as_mut() {
                    cpu.sample(&mut snap);
                }
                if cfg.metrics.ram {
                    memory::sample(&mut snap);
                }
                c.gpu.sample(&mut snap, cfg.metrics.vram);
                if let Some(s) = c.sensors.as_mut() {
                    if last_temp.elapsed() >= Duration::from_millis(1000) {
                        snap.cpu_temp_c = s.cpu_temp();
                        last_temp = Instant::now();
                    }
                } else {
                    snap.cpu_temp_c = NA;
                }
                if let Some(n) = c.net.as_mut() {
                    n.sample(&mut snap, c.ping_ip);
                }
                if let Some(a) = c.audio.as_mut()
                    && last_audio.elapsed() >= Duration::from_secs(5)
                {
                    a.sample(&mut snap);
                    last_audio = Instant::now();
                }

                out.write(snap);
                post(&shared, WM_APP_METRICS);

                // Rechargement à chaud de config.toml.
                if last_cfg_check.elapsed() >= Duration::from_secs(1) {
                    last_cfg_check = Instant::now();
                    let m = mtime(&config_path);
                    if m != cfg_mtime {
                        cfg_mtime = m;
                        if tick > 0 {
                            post(&shared, WM_APP_CONFIG_CHANGED);
                        }
                    }
                }

                tick += 1;
                let interval = Duration::from_millis(cfg.general.metrics_interval_ms as u64);
                if let Some(rest) = interval.checked_sub(t0.elapsed()) {
                    std::thread::park_timeout(rest);
                }
            }
        })
        .map_err(|e| crate::log_error!("Thread collecteur impossible à créer : {e}"))
        .ok()
}

fn post(shared: &Shared, msg: u32) {
    let h = shared.hwnd.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut _)), msg, WPARAM(0), LPARAM(0));
        }
    }
}

fn mtime(p: &std::path::Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Détermine le PID dont on mesure les FPS : fenêtre au premier plan, ou
/// processus nommé dans la config (recherché toutes les 2 s).
struct TargetTracker {
    exe: Vec<u16>, // nom d'exe recherché (vide = premier plan)
    own_pid: u32,
    last: u32,
    next_scan: Instant,
}

impl TargetTracker {
    fn new(exe: &str) -> Self {
        let exe = exe.trim();
        let mut w = if exe.is_empty() { Vec::new() } else { wide(exe) };
        w.pop(); // retire le nul final
        Self { exe: w, own_pid: std::process::id(), last: 0, next_scan: Instant::now() }
    }

    fn update(&mut self) -> u32 {
        if self.exe.is_empty() {
            let mut pid = 0u32;
            unsafe {
                let hwnd = GetForegroundWindow();
                if !hwnd.0.is_null() {
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                }
            }
            // Notre propre fenêtre (menu, glisser) ne doit pas voler la cible.
            if pid != 0 && pid != self.own_pid {
                self.last = pid;
            }
            return self.last;
        }
        if Instant::now() >= self.next_scan {
            self.next_scan = Instant::now() + Duration::from_secs(2);
            self.last = find_process(&self.exe).unwrap_or(0);
        }
        self.last
    }
}

fn find_process(exe: &[u16]) -> Option<u32> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                let name = &e.szExeFile[..n];
                if name.len() == exe.len()
                    && name
                        .iter()
                        .zip(exe)
                        .all(|(&a, &b)| a < 128 && b < 128 && (a as u8).eq_ignore_ascii_case(&(b as u8)) || a == b)
                {
                    found = Some(e.th32ProcessID);
                    break;
                }
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}
