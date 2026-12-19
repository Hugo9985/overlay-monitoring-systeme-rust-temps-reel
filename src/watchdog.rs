//! Sondes isolées + chien de garde, indépendants de Windows (testables).
//!
//! Une `Probe` exécute une `Source` dans SON thread. Le superviseur (thread
//! collecteur) appelle `supervise()` à chaque tick :
//! - **bloquée** : un appel dure plus de `stuck_after` -> le thread est
//!   abandonné (un thread ne se tue pas proprement) et une sonde neuve est
//!   lancée ; l'ancienne se termine d'elle-même si l'appel finit par revenir,
//!   sans rien publier ;
//! - **en erreur** : après `reinit_after` d'échecs consécutifs, la sonde
//!   recrée sa source (handles neufs) ;
//! - **périmée** : sans mesure réussie depuis `stale_after`, `supervise()`
//!   renvoie `None` -> l'appelant affiche "--" au lieu d'une valeur figée.

use crate::shared::{Shared, Snapshot};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Redémarrages pour blocage autorisés par fenêtre (chaque thread bloqué
/// abandonné reste en mémoire : on limite la casse).
const MAX_STUCK_RESTARTS: u32 = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(600);

/// Millisecondes depuis le lancement (horloge monotone), toujours > 0.
pub fn now_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

/// Une source de mesures. Créée ET utilisée dans le thread de sa sonde
/// (COM, PDH, NVML restent sur un seul thread) : pas besoin d'être `Send`.
pub trait Source {
    /// Remplit les champs de la sonde. `Err` = mesure ratée : rien n'est
    /// publié, et la source est recréée si ça dure.
    fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str>;
}

/// Fabrique de sources, rappelée à chaque (ré)initialisation.
pub type Factory = Arc<dyn Fn() -> Option<Box<dyn Source>> + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct Spec {
    pub name: &'static str,
    pub thread_name: &'static str,
    pub interval: Duration,
    pub stale_after: Duration,
    pub stuck_after: Duration,
    pub reinit_after: Duration,
    pub rebuild_delay: Duration,
}

/// État partagé entre UNE génération de thread et le superviseur. Chaque
/// redémarrage crée un `Beat` neuf : un ancien thread bloqué qui revient
/// n'écrit que dans le sien, que plus personne ne lit.
struct Beat {
    retired: AtomicBool,
    /// Début (ms) de l'appel en cours, 0 = au repos.
    busy_since: AtomicU64,
    /// Dernière mesure réussie (ms), 0 = jamais.
    last_ok: AtomicU64,
    data: Mutex<Snapshot>,
    /// Dernière erreur et son horodatage (ms).
    error: Mutex<Option<(&'static str, u64)>>,
}

impl Beat {
    fn alive(&self, shared: &Shared) -> bool {
        !self.retired.load(Ordering::Acquire) && !shared.should_quit()
    }
    fn set_error(&self, e: &'static str) {
        *self.error.lock().unwrap_or_else(|p| p.into_inner()) = Some((e, now_ms()));
    }
    fn last_error(&self) -> Option<(&'static str, u64)> {
        *self.error.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn run(spec: Spec, factory: Factory, beat: Arc<Beat>, shared: Arc<Shared>) {
    let mut src: Option<Box<dyn Source>> = None;
    let mut next_build = Instant::now();
    let mut failing_since: Option<Instant> = None;
    let mut snap = Snapshot::default();

    while beat.alive(&shared) {
        if src.is_none() && Instant::now() >= next_build {
            beat.busy_since.store(now_ms(), Ordering::Release);
            src = factory();
            beat.busy_since.store(0, Ordering::Release);
            if src.is_none() {
                beat.set_error("source indisponible (initialisation impossible)");
                next_build = Instant::now() + spec.rebuild_delay;
            }
        }
        if let Some(s) = src.as_mut() {
            beat.busy_since.store(now_ms(), Ordering::Release);
            let r = s.sample(&mut snap);
            beat.busy_since.store(0, Ordering::Release);
            if !beat.alive(&shared) {
                break; // remplacée pendant un appel bloquant : on ne publie rien
            }
            match r {
                Ok(()) => {
                    *beat.data.lock().unwrap_or_else(|p| p.into_inner()) = snap;
                    beat.last_ok.store(now_ms(), Ordering::Release);
                    failing_since = None;
                }
                Err(e) => {
                    beat.set_error(e);
                    let since = *failing_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= spec.reinit_after {
                        crate::log_warn!(
                            "Sonde {}: en erreur depuis {:.0} s ({e}), réinitialisation",
                            spec.name,
                            since.elapsed().as_secs_f32()
                        );
                        src = None; // ferme les handles (Drop)
                        failing_since = None;
                        next_build = Instant::now();
                        snap = Snapshot::default();
                    }
                }
            }
        }
        std::thread::park_timeout(spec.interval);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Health {
    Starting,
    Ok,
    Stale,
}

struct Worker {
    beat: Arc<Beat>,
    handle: JoinHandle<()>,
    started_ms: u64,
}

pub struct Probe {
    spec: Spec,
    factory: Factory,
    worker: Option<Worker>,
    /// Threads arrêtés ou abandonnés : `join` dès qu'ils ont fini.
    abandoned: Vec<JoinHandle<()>>,
    restarts: u32,
    window_start: Instant,
    given_up: bool,
    health: Health,
}

impl Probe {
    pub fn new(spec: Spec, factory: Factory) -> Self {
        Self {
            spec,
            factory,
            worker: None,
            abandoned: Vec::new(),
            restarts: 0,
            window_start: Instant::now(),
            given_up: false,
            health: Health::Starting,
        }
    }

    #[cfg(test)]
    pub fn health(&self) -> Health {
        self.health
    }

    #[cfg(test)]
    pub fn restarts(&self) -> u32 {
        self.restarts
    }

    fn start(&mut self, shared: &Arc<Shared>) {
        let beat = Arc::new(Beat {
            retired: AtomicBool::new(false),
            busy_since: AtomicU64::new(0),
            last_ok: AtomicU64::new(0),
            data: Mutex::new(Snapshot::default()),
            error: Mutex::new(None),
        });
        let (spec, f, b, s) = (self.spec, self.factory.clone(), beat.clone(), shared.clone());
        match std::thread::Builder::new().name(spec.thread_name.into()).spawn(move || run(spec, f, b, s)) {
            Ok(handle) => {
                self.worker = Some(Worker { beat, handle, started_ms: now_ms() });
                self.health = Health::Starting;
            }
            Err(e) => crate::log_error!("Sonde {}: thread impossible à créer : {e}", spec.name),
        }
    }

    /// Arrête la sonde courante, sans attendre (elle peut être bloquée) :
    /// au repos elle sort dès son réveil, bloquée elle sortira au retour de
    /// l'appel sans rien publier.
    pub fn stop(&mut self) {
        if let Some(w) = self.worker.take() {
            w.beat.retired.store(true, Ordering::Release);
            w.handle.thread().unpark();
            self.abandoned.push(w.handle);
        }
        self.reap();
    }

    fn reap(&mut self) {
        let mut i = 0;
        while i < self.abandoned.len() {
            if self.abandoned[i].is_finished() {
                let _ = self.abandoned.swap_remove(i).join();
            } else {
                i += 1;
            }
        }
    }

    /// Un tick du superviseur. Renvoie la dernière mesure si elle est fraîche,
    /// `None` sinon (valeurs à afficher "--").
    pub fn supervise(&mut self, shared: &Arc<Shared>) -> Option<Snapshot> {
        let spec = self.spec;
        if self.window_start.elapsed() > RESTART_WINDOW {
            self.window_start = Instant::now();
            self.restarts = 0;
            if self.given_up {
                crate::log_info!("Sonde {}: nouvel essai après abandon", spec.name);
                self.given_up = false;
            }
        }
        if self.worker.is_none() && !self.given_up {
            self.start(shared);
        }
        self.reap();

        // 1) Bloquée dans un appel ?
        let now = now_ms();
        let stuck_ms = spec.stuck_after.as_millis() as u64;
        if let Some(w) = self.worker.as_ref() {
            let busy = w.beat.busy_since.load(Ordering::Acquire);
            let stuck_for = if busy != 0 { now.saturating_sub(busy) } else { 0 };
            if stuck_for > stuck_ms {
                self.restarts += 1;
                self.stop();
                if self.restarts > MAX_STUCK_RESTARTS {
                    self.given_up = true;
                    self.health = Health::Stale;
                    crate::log_error!(
                        "Sonde {}: bloquée {:.1} s, {} fois en 10 min -> désactivée 10 min (valeurs \"--\")",
                        spec.name,
                        stuck_for as f64 / 1000.0,
                        self.restarts
                    );
                } else {
                    crate::log_error!(
                        "Sonde {}: appel bloqué depuis {:.1} s -> thread abandonné, sonde relancée ({}/{})",
                        spec.name,
                        stuck_for as f64 / 1000.0,
                        self.restarts,
                        MAX_STUCK_RESTARTS
                    );
                    self.start(shared);
                }
            }
        }

        // 2) Fraîcheur
        let w = self.worker.as_ref()?;
        let stale_ms = spec.stale_after.as_millis() as u64;
        let last_ok = w.beat.last_ok.load(Ordering::Acquire);
        let fresh = last_ok != 0 && now.saturating_sub(last_ok) <= stale_ms;
        let silent_ms = now.saturating_sub(if last_ok != 0 { last_ok } else { w.started_ms });

        // 3) Journal des transitions (une ligne par changement d'état).
        let new_health = if fresh {
            Health::Ok
        } else if silent_ms > stale_ms {
            Health::Stale
        } else {
            self.health // démarrage en cours : pas encore de verdict
        };
        if new_health != self.health {
            match new_health {
                Health::Ok if self.health == Health::Stale => crate::log_info!("Sonde {}: rétablie", spec.name),
                Health::Stale => match w.beat.last_error() {
                    Some((e, t)) => crate::log_warn!(
                        "Sonde {}: aucune mesure depuis {:.1} s -> \"--\" (dernière erreur à t={:.1} s : {e})",
                        spec.name,
                        silent_ms as f64 / 1000.0,
                        t as f64 / 1000.0
                    ),
                    None => crate::log_warn!(
                        "Sonde {}: aucune mesure depuis {:.1} s -> \"--\"",
                        spec.name,
                        silent_ms as f64 / 1000.0
                    ),
                },
                _ => {}
            }
            self.health = new_health;
        }

        fresh.then(|| *w.beat.data.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// Ligne d'état pour le journal détaillé (`debug_log`).
    pub fn debug_line(&self) -> String {
        let now = now_ms();
        let name = self.spec.name;
        let Some(w) = self.worker.as_ref() else {
            return format!("{name}: arrêtée{}", if self.given_up { " (abandon)" } else { "" });
        };
        let last_ok = w.beat.last_ok.load(Ordering::Acquire);
        let busy = w.beat.busy_since.load(Ordering::Acquire);
        let age = if last_ok == 0 {
            "jamais".to_owned()
        } else {
            format!("il y a {:.1} s", now.saturating_sub(last_ok) as f64 / 1000.0)
        };
        let call = if busy == 0 {
            "non".to_owned()
        } else {
            format!("depuis {:.1} s", now.saturating_sub(busy) as f64 / 1000.0)
        };
        let err = w.beat.last_error().map_or("-".to_owned(), |(e, t)| format!("{e} (t={:.1} s)", t as f64 / 1000.0));
        format!(
            "{name}: {:?}, dernière mesure {age}, appel en cours {call}, redémarrages {}, dernière erreur {err}, threads abandonnés {}",
            self.health,
            self.restarts,
            self.abandoned.len()
        )
    }

    /// Arrêt de l'overlay : réveille la sonde et ne `join` que les threads
    /// qui ont fini avant `deadline` (une sonde bloquée ne retarde jamais la
    /// fermeture).
    pub fn shutdown(&mut self, deadline: Instant) {
        self.stop();
        for h in self.abandoned.drain(..) {
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if h.is_finished() {
                let _ = h.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::sync::atomic::AtomicU32;

    fn spec() -> Spec {
        Spec {
            name: "test",
            thread_name: "probe-test",
            interval: Duration::from_millis(10),
            stale_after: Duration::from_millis(150),
            stuck_after: Duration::from_millis(200),
            reinit_after: Duration::from_millis(100),
            rebuild_delay: Duration::from_millis(50),
        }
    }

    /// Source scriptée : `behave(n)` décide de l'appel n (0, 1, 2...).
    struct Scripted {
        n: u32,
        calls: Arc<AtomicU32>,
        behave: fn(u32) -> Result<f32, &'static str>,
        block: Arc<AtomicBool>,
    }

    impl Source for Scripted {
        fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let n = self.n;
            self.n += 1;
            if self.block.load(Ordering::Relaxed) {
                // Simule NVML / WASAPI bloqué jusqu'à la fin du test.
                while self.block.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            s.cpu_usage = (self.behave)(n)?;
            Ok(())
        }
    }

    fn supervise_for(p: &mut Probe, shared: &Arc<Shared>, d: Duration) -> Option<Snapshot> {
        let end = Instant::now() + d;
        let mut last = None;
        while Instant::now() < end {
            last = p.supervise(shared);
            std::thread::sleep(Duration::from_millis(10));
        }
        last
    }

    fn shared() -> Arc<Shared> {
        Arc::new(Shared::new(Config::default()))
    }

    #[test]
    fn healthy_probe_publishes_fresh_values() {
        let sh = shared();
        let calls = Arc::new(AtomicU32::new(0));
        let c = calls.clone();
        let f: Factory = Arc::new(move || {
            Some(Box::new(Scripted {
                n: 0,
                calls: c.clone(),
                behave: |n| Ok(n as f32),
                block: Arc::new(AtomicBool::new(false)),
            }) as Box<dyn Source>)
        });
        let mut p = Probe::new(spec(), f);
        let s = supervise_for(&mut p, &sh, Duration::from_millis(200)).expect("valeur fraîche");
        assert!(s.cpu_usage > 3.0, "la valeur avance : {}", s.cpu_usage);
        assert_eq!(p.health(), Health::Ok);
        p.shutdown(Instant::now() + Duration::from_millis(200));
    }

    /// Un appel qui ne revient jamais : la sonde est relancée, les nouvelles
    /// valeurs reviennent, rien n'est figé.
    #[test]
    fn stuck_call_is_abandoned_and_probe_restarted() {
        let sh = shared();
        let builds = Arc::new(AtomicU32::new(0));
        let first_block = Arc::new(AtomicBool::new(true));
        let (g, fb) = (builds.clone(), first_block.clone());
        let f: Factory = Arc::new(move || {
            // 1re génération : bloquée ; les suivantes : saines.
            let k = g.fetch_add(1, Ordering::Relaxed);
            let block = if k == 0 { fb.clone() } else { Arc::new(AtomicBool::new(false)) };
            Some(Box::new(Scripted { n: 0, calls: Arc::new(AtomicU32::new(0)), behave: |_| Ok(42.0), block })
                as Box<dyn Source>)
        });
        let mut p = Probe::new(spec(), f);
        // Pendant le blocage : rien de frais -> None ("--"), jamais une vieille valeur.
        assert!(supervise_for(&mut p, &sh, Duration::from_millis(150)).is_none());
        let s = supervise_for(&mut p, &sh, Duration::from_millis(300));
        assert_eq!(p.restarts(), 1, "relancée une fois");
        assert_eq!(s.map(|s| s.cpu_usage), Some(42.0), "la nouvelle sonde publie");
        first_block.store(false, Ordering::Relaxed); // l'ancien appel revient enfin
        p.shutdown(Instant::now() + Duration::from_millis(500));
    }

    /// Erreurs persistantes : valeurs "--" puis source recréée et rétablie.
    #[test]
    fn failing_source_goes_stale_then_reinitializes() {
        let sh = shared();
        let builds = Arc::new(AtomicU32::new(0));
        let b = builds.clone();
        let f: Factory = Arc::new(move || {
            let k = b.fetch_add(1, Ordering::Relaxed);
            // 1re source : 3 mesures puis erreurs ; la suivante est saine.
            let behave: fn(u32) -> Result<f32, &'static str> =
                if k == 0 { |n| if n < 3 { Ok(1.0) } else { Err("perdu") } } else { |_| Ok(2.0) };
            Some(Box::new(Scripted {
                n: 0,
                calls: Arc::new(AtomicU32::new(0)),
                behave,
                block: Arc::new(AtomicBool::new(false)),
            }) as Box<dyn Source>)
        });
        let mut p = Probe::new(spec(), f);
        let s = supervise_for(&mut p, &sh, Duration::from_millis(500));
        assert!(builds.load(Ordering::Relaxed) >= 2, "source recréée");
        assert_eq!(s.map(|s| s.cpu_usage), Some(2.0));
        assert_eq!(p.health(), Health::Ok);
        p.shutdown(Instant::now() + Duration::from_millis(200));
    }

    /// Une valeur qui n'est plus mise à jour devient "--" (pas figée).
    #[test]
    fn values_expire_when_source_keeps_failing() {
        let sh = shared();
        let f: Factory = Arc::new(|| {
            Some(Box::new(Scripted {
                n: 0,
                calls: Arc::new(AtomicU32::new(0)),
                behave: |n| if n < 2 { Ok(5.0) } else { Err("x") },
                block: Arc::new(AtomicBool::new(false)),
            }) as Box<dyn Source>)
        });
        let mut s = spec();
        s.reinit_after = Duration::from_secs(60); // pas de réinit pendant le test
        let mut p = Probe::new(s, f);
        assert!(supervise_for(&mut p, &sh, Duration::from_millis(60)).is_some());
        assert!(supervise_for(&mut p, &sh, Duration::from_millis(300)).is_none(), "périmée -> None");
        assert_eq!(p.health(), Health::Stale);
        p.shutdown(Instant::now() + Duration::from_millis(200));
    }
}
