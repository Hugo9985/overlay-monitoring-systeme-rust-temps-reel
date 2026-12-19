//! Thread collecteur (superviseur) : toutes les `metrics_interval_ms`, assemble
//! un `Snapshot` à partir des sondes isolées (voir `probe.rs`), publie via le
//! triple buffer puis réveille l'UI (PostMessage). Il ne fait lui-même aucun
//! appel bloquant : une sonde figée ne peut plus figer les autres.
//!
//! Cadences :
//! - CPU / GPU / débit réseau : `metrics_interval_ms` (chacun son thread)
//! - température CPU (HWiNFO / LHM) : ~1 s ; audio : ~5 s
//! - RAM, processus cible (premier plan) : à chaque tick (coût ~1 µs)
//! - famille du processus cible (launcher / enfants) : ~3 s
//! - surveillance de config.toml (mtime) : ~1 s

pub mod audio;
pub mod cpu;
pub mod fps_etw;
pub mod gpu;
pub mod memory;
pub mod network;
pub mod pdh;
pub mod probe;
pub mod sensors;

use crate::shared::{MAX_CANDIDATES, NA, Shared, Snapshot};
use crate::util::wide;
use probe::{Kind, MetricProbe};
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

pub fn spawn_collector(
    shared: Arc<Shared>,
    mut out: triple_buffer::Input<Snapshot>,
    config_path: PathBuf,
) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("collector".into())
        .spawn(move || {
            // Ce thread ne fait AUCUN appel potentiellement bloquant : il lit la
            // RAM (~1 µs), suit le processus cible et supervise les sondes, qui
            // mesurent chacune dans leur propre thread (voir probe.rs).
            let mut cfg = shared.config_snapshot();
            let mut gen_seen = shared.config_gen.load(Ordering::Acquire);
            let mut probes: Vec<MetricProbe> = Kind::ALL.iter().map(|&k| MetricProbe::new(k)).collect();
            let mut snap = Snapshot::default();
            let mut target = TargetTracker::new(&cfg.fps.target_process);
            let mut cfg_mtime = mtime(&config_path);
            let mut tick: u64 = 0;
            let mut last_cfg_check = Instant::now();
            let mut last_debug = Instant::now();

            while !shared.should_quit() {
                let t0 = Instant::now();

                // Changement de config publié par l'UI -> sondes concernées recréées.
                let g = shared.config_gen.load(Ordering::Acquire);
                if g != gen_seen {
                    gen_seen = g;
                    let new_cfg = shared.config_snapshot();
                    for p in probes.iter_mut() {
                        p.restart_for_config(&cfg, &new_cfg);
                    }
                    if new_cfg.fps.target_process != cfg.fps.target_process {
                        target = TargetTracker::new(&new_cfg.fps.target_process);
                    }
                    cfg = new_cfg;
                }

                // Processus cible des FPS (+ sa famille : launcher / enfants).
                target.update(&shared);

                snap.seq = snap.seq.wrapping_add(1);
                for p in probes.iter_mut() {
                    p.supervise(&cfg, &shared, &mut snap);
                }
                if cfg.metrics.ram {
                    memory::sample(&mut snap);
                } else {
                    snap.ram_used_gb = NA;
                    snap.ram_total_gb = NA;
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

                // Journal détaillé (option `debug_log`) : état de chaque sonde.
                if cfg.general.debug_log && last_debug.elapsed() >= DEBUG_EVERY {
                    last_debug = Instant::now();
                    crate::log_info!("[debug] cible FPS : {}", target.describe());
                    for p in &probes {
                        crate::log_info!("[debug] {}", p.debug_line());
                    }
                }

                tick += 1;
                let interval = Duration::from_millis(cfg.general.metrics_interval_ms as u64);
                if let Some(rest) = interval.checked_sub(t0.elapsed()) {
                    std::thread::park_timeout(rest);
                }
            }

            // Arrêt : on n'attend jamais plus d'~1 s une sonde éventuellement bloquée.
            let deadline = Instant::now() + Duration::from_secs(1);
            for p in probes.iter_mut() {
                p.shutdown(deadline);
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

/// Processus dont on mesure les FPS : la fenêtre au premier plan (ou le
/// processus nommé dans la config), PLUS sa famille proche.
///
/// Pourquoi la famille : avec un launcher (Hytale, jeux Java, wrappers
/// anti-triche, navigateurs...), le processus qui possède la fenêtre n'est pas
/// toujours celui qui appelle `Present()`. L'UI choisit, parmi ces candidats,
/// celui qui présente réellement des images (voir `window.rs`).
struct TargetTracker {
    exe: Vec<u16>, // nom d'exe recherché (vide = premier plan)
    own_pid: u32,
    primary: u32,
    family: [u32; MAX_CANDIDATES],
    next_scan: Instant,
}

/// Rafraîchissement de la famille (nouveau processus enfant lancé, jeu fermé).
const FAMILY_RESCAN: Duration = Duration::from_secs(3);
const DEBUG_EVERY: Duration = Duration::from_secs(10);

impl TargetTracker {
    fn new(exe: &str) -> Self {
        let exe = exe.trim();
        let mut w = if exe.is_empty() { Vec::new() } else { wide(exe) };
        w.pop(); // retire le nul final
        Self { exe: w, own_pid: std::process::id(), primary: 0, family: [0; MAX_CANDIDATES], next_scan: Instant::now() }
    }

    fn update(&mut self, shared: &Shared) {
        let now = Instant::now();
        if self.exe.is_empty() {
            let mut pid = 0u32;
            unsafe {
                let hwnd = GetForegroundWindow();
                if !hwnd.0.is_null() {
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                }
            }
            // Notre propre fenêtre (menu, glisser) ne doit pas voler la cible.
            if pid != 0 && pid != self.own_pid && pid != self.primary {
                self.primary = pid;
                self.next_scan = now; // nouvelle cible : famille recalculée tout de suite
            }
        }
        if now >= self.next_scan {
            self.next_scan = now + FAMILY_RESCAN;
            let mut list = [0u32; MAX_CANDIDATES];
            if self.exe.is_empty() {
                list[0] = self.primary;
                if self.primary != 0 {
                    scan_processes(|_, pid, parent| {
                        // Enfants directs de la fenêtre au premier plan.
                        if parent == self.primary && pid != self.own_pid {
                            push(&mut list, pid);
                        }
                    });
                }
            } else {
                // Mode `target_process` : toutes les instances de cet exe
                // (le processus fermé disparaît de la liste au prochain scan).
                let exe = &self.exe;
                scan_processes(|name, pid, _| {
                    if eq_ignore_ascii_case_utf16(name, exe) {
                        push(&mut list, pid);
                    }
                });
                self.primary = list[0];
            }
            self.family = list;
        }
        shared.set_candidates(&self.family);
    }

    fn describe(&self) -> String {
        let fam: Vec<String> = self.family.iter().filter(|&&p| p != 0).map(|p| p.to_string()).collect();
        format!("principal {} ; candidats [{}]", self.primary, fam.join(", "))
    }
}

fn push(list: &mut [u32; MAX_CANDIDATES], pid: u32) {
    if pid == 0 || list.contains(&pid) {
        return;
    }
    if let Some(slot) = list.iter_mut().find(|p| **p == 0) {
        *slot = pid;
    }
}

fn eq_ignore_ascii_case_utf16(a: &[u16], b: &[u16]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(&x, &y)| x == y || (x < 128 && y < 128 && (x as u8).eq_ignore_ascii_case(&(y as u8))))
}

/// Parcourt les processus : `f(nom_exe, pid, pid_parent)`. ~1 ms, appelé
/// au plus toutes les 3 s.
fn scan_processes(mut f: impl FnMut(&[u16], u32, u32)) {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                f(&e.szExeFile[..n], e.th32ProcessID, e.th32ParentProcessID);
                if Process32NextW(snap, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
}
