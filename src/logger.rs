//! Journal minimaliste dans `perfoverlay.log` (à côté de config.toml).
//! Utilisé uniquement sur des événements (démarrage, erreurs, rechargements),
//! jamais dans la boucle de rendu.

use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static LOG: Mutex<Option<File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();
/// Plafond du journal par session : une erreur répétée ne remplit pas le disque.
const MAX_BYTES: usize = 4 * 1024 * 1024;
static WRITTEN: AtomicUsize = AtomicUsize::new(0);

pub fn init(path: &Path) {
    START.get_or_init(Instant::now);
    if let Ok(f) = File::create(path) {
        *LOG.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }
}

pub fn write(level: &str, args: std::fmt::Arguments) {
    let t = START.get_or_init(Instant::now).elapsed().as_secs_f32();
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = guard.as_mut() {
        let line = format!("[{t:9.3}] {level:5} {args}\n");
        let before = WRITTEN.fetch_add(line.len(), Ordering::Relaxed);
        if before < MAX_BYTES {
            let _ = f.write_all(line.as_bytes());
            if before + line.len() >= MAX_BYTES {
                let _ = f.write_all(b"[journal plein : messages suivants ignores jusqu'au prochain lancement]\n");
            }
            let _ = f.flush();
        }
    }
    #[cfg(debug_assertions)]
    eprintln!("[{t:9.3}] {level:5} {args}");
}

#[macro_export]
macro_rules! log_info {
    ($($t:tt)*) => { $crate::logger::write("INFO", format_args!($($t)*)) };
}
#[macro_export]
macro_rules! log_warn {
    ($($t:tt)*) => { $crate::logger::write("WARN", format_args!($($t)*)) };
}
#[macro_export]
macro_rules! log_error {
    ($($t:tt)*) => { $crate::logger::write("ERROR", format_args!($($t)*)) };
}
