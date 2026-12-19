//! PerfOverlay — overlay de monitoring système ultra-léger pour Windows 10/11.
//!
//! Threads :
//! - UI (ce thread) : fenêtre layered + boucle de messages, dort entre les ticks
//! - collector     : CPU / RAM / GPU / capteurs / réseau / audio -> triple buffer
//! - etw           : Present() du jeu -> ring SPSC (créé par fps_etw)
//! - ping          : ICMP bloquant, isolé

// Pas de console en release ; en debug on garde la console pour les logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// Sur un hôte non-Windows seuls les modules portables compilent (tests unitaires).
#![cfg_attr(not(windows), allow(dead_code))]

mod config;
mod logger;
mod parse;
mod present;
mod render;
mod shared;
mod stats;
mod ui;
mod watchdog;

#[cfg(windows)]
mod hotkeys;
#[cfg(windows)]
mod metrics;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod util;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::w;

    // Instance unique (par session utilisateur).
    let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\PerfOverlay.SingleInstance")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        window::message_box("PerfOverlay est déjà lancé (voir l'icône dans la zone de notification).");
        return;
    }

    let cfg_path = config::resolve_path();
    logger::init(&cfg_path.with_file_name("perfoverlay.log"));
    log_info!("PerfOverlay {} — démarrage", env!("CARGO_PKG_VERSION"));

    if let Err(e) = window::run(cfg_path) {
        log_error!("{e}");
        window::message_box(&e);
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("PerfOverlay ne fonctionne que sous Windows (cible x86_64-pc-windows-msvc).");
    std::process::exit(1);
}
