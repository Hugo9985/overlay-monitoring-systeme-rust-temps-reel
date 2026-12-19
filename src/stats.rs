//! Statistiques FPS / frametime, sans allocation après init.
//!
//! Définitions (identiques à CapFrameX / PresentMon "MsBetweenPresents") :
//! - frametime   = écart entre deux `Present()` consécutifs de la swapchain principale
//! - AVG         = nb_frames / durée totale (moyenne pondérée par le temps)
//! - Min / Max   = 1000 / frametime max, 1000 / frametime min
//! - 1% Low      = 1000 / moyenne des 1 % de frametimes les plus longs
//! - FPS instant = images de la dernière seconde / leur durée réelle (mêmes
//!   horodatages QPC du Present ; ni EMA ni 1/dt d'une seule image)
//!
//! Deux modes pour AVG / Min / Max / 1% Low (`[fps] window_seconds`) :
//! - fenêtre glissante de N secondes (N > 0) ;
//! - cumulatif depuis le dernier reset (N = 0), comme MSI Afterburner / RTSS.
//!   Le 1% Low cumulatif utilise un histogramme (pas de 0,05 ms) : mémoire fixe
//!   quelle que soit la durée de la session.

use crate::shared::{FRAME_RING_CAPACITY, FrameSample};

/// Au-delà, on considère une pause (alt-tab, chargement) : l'écart est ignoré.
const MAX_FRAMETIME_MS: f64 = 1000.0;
/// Fenêtre de calcul des FPS "instantanés" : 1 s, comme les compteurs intégrés
/// aux jeux et RTSS. Une fenêtre plus courte fait varier l'affichage avec le
/// rythme irrégulier des Present côté CPU (rafales quand la file se vide).
const INSTANT_WINDOW_MS: f64 = 1000.0;
/// Sans nouveau Present depuis ce délai, les FPS sont considérés inactifs.
const STALE_MS: f64 = 1500.0;
/// Une autre swapchain du jeu devient la référence si la principale est muette
/// depuis ce délai (ex. swapchain recréée après un changement de résolution)...
const SWAPCHAIN_SWITCH_MS: f64 = 500.0;
/// ...ou si elle présente nettement plus d'images qu'elle (ex. menu pause
/// rendu sur une autre swapchain) : au moins SWITCH_MIN_FRAMES images sur ~1 s
/// et plus du double de la principale, SANS INTERRUPTION pendant
/// SWITCH_SUSTAIN_MS. Sans cette durée minimale, une swapchain secondaire qui
/// ne dessine que par moments (pendant un déplacement, par exemple) prenait la
/// main dès que le jeu ralentissait un peu, puis la rendait : l'affichage
/// alternait entre deux cadences (60 <-> 120).
const SWITCH_MIN_FRAMES: u32 = 8;
const SWITCH_SUSTAIN_MS: f64 = 1500.0;
/// Taille d'un "seau" de comptage d'activité par swapchain.
const ACTIVITY_BUCKET_MS: f64 = 500.0;
/// Nombre de swapchains suivies simultanément pour un même jeu.
const SC_SLOTS: usize = 4;
/// Un autre processus doit présenter en continu pendant ce délai avant de
/// remplacer le jeu mesuré : un Alt-Tab bref (Discord, navigateur...) ne remet
/// donc pas AVG / Min / 1% Low à zéro.
const PID_SWITCH_MS: f64 = 2000.0;
/// Plafond d'affichage des FPS (écrans de chargement à 20 000 FPS, Present
/// en double) : garde des valeurs lisibles et une mise en page stable.
const FPS_DISPLAY_MAX: f32 = 9999.0;
/// En mode cumulatif, le ring ne sert qu'aux FPS instantanés et au graphe.
const GRAPH_WINDOW_MS: f64 = 10_000.0;
/// Histogramme du mode cumulatif : 4000 cases de 0,05 ms = 0 à 200 ms.
const HIST_BIN_MS: f64 = 0.05;
const HIST_BINS: usize = 4000;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Computed {
    pub valid: bool,
    pub fps_now: f32,
    pub frametime_ms: f32,
    pub avg: f32,
    pub min: f32,
    pub max: f32,
    pub low1: f32,
    pub frames: u32,
}

/// Accumulateurs du mode cumulatif (depuis le reset).
struct Cumul {
    frames: u64,
    ms: f64,
    ft_min: f32,
    ft_max: f32,
    hist: Box<[u32]>,
    over_n: u64,
    over_sum: f64,
}

impl Cumul {
    fn new() -> Self {
        Self {
            frames: 0,
            ms: 0.0,
            ft_min: f32::MAX,
            ft_max: 0.0,
            hist: vec![0; HIST_BINS].into_boxed_slice(),
            over_n: 0,
            over_sum: 0.0,
        }
    }

    fn clear(&mut self) {
        self.frames = 0;
        self.ms = 0.0;
        self.ft_min = f32::MAX;
        self.ft_max = 0.0;
        self.hist.fill(0);
        self.over_n = 0;
        self.over_sum = 0.0;
    }

    fn add(&mut self, dt: f64) {
        self.frames += 1;
        self.ms += dt;
        self.ft_min = self.ft_min.min(dt as f32);
        self.ft_max = self.ft_max.max(dt as f32);
        let bin = (dt / HIST_BIN_MS) as usize;
        if bin < HIST_BINS {
            self.hist[bin] += 1;
        } else {
            self.over_n += 1;
            self.over_sum += dt;
        }
    }

    /// 1000 / moyenne des 1 % pires frametimes, depuis l'histogramme.
    fn low1(&self) -> f32 {
        let k = (self.frames / 100).max(1);
        let mut need = k;
        let mut sum = 0.0f64;
        if self.over_n > 0 {
            let take = need.min(self.over_n);
            sum += self.over_sum / self.over_n as f64 * take as f64;
            need -= take;
        }
        for b in (0..HIST_BINS).rev() {
            if need == 0 {
                break;
            }
            let n = self.hist[b] as u64;
            if n == 0 {
                continue;
            }
            let take = need.min(n);
            sum += (b as f64 + 0.5) * HIST_BIN_MS * take as f64;
            need -= take;
        }
        if sum > 0.0 { (1000.0 * k as f64 / sum) as f32 } else { 0.0 }
    }
}

/// Activité récente d'une source (swapchain, ou processus côté UI) : nombre
/// de Present sur ~1 s (2 seaux de 500 ms).
#[derive(Clone, Copy, Default)]
pub struct ScActivity {
    id: u64,
    last_qpc: i64,
    bucket_start: i64,
    cur: u32,
    prev: u32,
}

impl ScActivity {
    pub fn new(id: u64, qpc: i64) -> Self {
        Self { id, bucket_start: qpc, ..Default::default() }
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    /// 0 = case jamais utilisée.
    pub fn last_qpc(&self) -> i64 {
        self.last_qpc
    }

    pub fn hit(&mut self, qpc: i64, bucket: i64) {
        let elapsed = qpc - self.bucket_start;
        if elapsed >= bucket {
            self.prev = if elapsed < 2 * bucket { self.cur } else { 0 };
            self.cur = 0;
            self.bucket_start = qpc;
        }
        self.cur += 1;
        self.last_qpc = qpc;
    }

    pub fn score(&self, now: i64, bucket: i64) -> u32 {
        let age = now - self.bucket_start;
        if age >= 2 * bucket {
            0
        } else if age >= bucket {
            self.cur
        } else {
            self.cur + self.prev
        }
    }
}

pub struct FrameStats {
    ring: Box<[f32]>,
    head: usize, // index du plus ancien
    len: usize,
    sum_ms: f64,
    window_ms: f64,
    cumulative: bool,
    cum: Cumul,
    scratch: Box<[f32]>,
    qpc_to_ms: f64,
    last_pid: u32,
    swapchain: u64,
    last_qpc: i64,
    activity: [ScActivity; SC_SLOTS],
    bucket_ticks: i64,
    /// Candidat au remplacement du processus mesuré : (pid, 1er qpc vu).
    pending_pid: Option<(u32, i64)>,
    /// La prochaine frame ne doit pas produire de frametime (retour d'Alt-Tab).
    gap: bool,
    /// Swapchain qui domine la principale : (id, début de la domination).
    challenger: Option<(u64, i64)>,
    /// Bascules de swapchain depuis le démarrage (journal de diagnostic).
    pub swapchain_switches: u32,
    pub cur: Computed,
}

impl FrameStats {
    pub fn new(qpc_freq: i64, window_seconds: f32) -> Self {
        let mut s = Self {
            ring: vec![0.0; FRAME_RING_CAPACITY].into_boxed_slice(),
            head: 0,
            len: 0,
            sum_ms: 0.0,
            window_ms: 0.0,
            cumulative: false,
            cum: Cumul::new(),
            scratch: vec![0.0; FRAME_RING_CAPACITY].into_boxed_slice(),
            qpc_to_ms: 1000.0 / qpc_freq.max(1) as f64,
            last_pid: 0,
            swapchain: 0,
            last_qpc: 0,
            activity: [ScActivity::default(); SC_SLOTS],
            bucket_ticks: ((ACTIVITY_BUCKET_MS / 1000.0) * qpc_freq.max(1) as f64) as i64,
            pending_pid: None,
            gap: false,
            challenger: None,
            swapchain_switches: 0,
            cur: Computed::default(),
        };
        s.set_window(window_seconds);
        s
    }

    /// `window_seconds <= 0` : mode cumulatif depuis le reset.
    pub fn set_window(&mut self, window_seconds: f32) {
        let cumulative = window_seconds <= 0.0;
        if cumulative != self.cumulative {
            self.reset();
        }
        self.cumulative = cumulative;
        self.window_ms = if cumulative { GRAPH_WINDOW_MS } else { window_seconds as f64 * 1000.0 };
        self.trim();
    }

    #[cfg(test)]
    pub fn is_cumulative(&self) -> bool {
        self.cumulative
    }

    /// Vide les stats (raccourci "reset"). Garde le dernier timestamp pour que
    /// la frame suivante produise immédiatement un frametime valide.
    pub fn reset(&mut self) {
        self.head = 0;
        self.len = 0;
        self.sum_ms = 0.0;
        self.cum.clear();
        self.cur = Computed::default();
    }

    /// Le processus ciblé a changé (Alt-Tab, focus) : l'écart jusqu'à la
    /// prochaine image n'est pas un vrai frametime et ne doit pas fausser
    /// Min / 1% Low.
    pub fn mark_gap(&mut self) {
        self.gap = true;
    }

    /// Les échantillons doivent arriver triés par `qpc` (l'UI trie chaque lot).
    pub fn push(&mut self, s: FrameSample) {
        if s.pid != self.last_pid {
            if self.last_pid != 0 {
                // Autre processus : on ne bascule que s'il présente en continu.
                match self.pending_pid {
                    Some((pid, since)) if pid == s.pid => {
                        if ((s.qpc - since) as f64 * self.qpc_to_ms) < PID_SWITCH_MS {
                            return;
                        }
                    }
                    _ => {
                        self.pending_pid = Some((s.pid, s.qpc));
                        return;
                    }
                }
            }
            // Nouveau jeu mesuré : on repart de zéro.
            self.pending_pid = None;
            self.gap = false;
            self.reset();
            self.activity = [ScActivity::default(); SC_SLOTS];
            self.challenger = None;
            self.last_pid = s.pid;
            self.swapchain = s.swapchain;
            self.last_qpc = s.qpc;
            self.track(s);
            return;
        }
        self.pending_pid = None;
        let other_score = self.track(s);
        if s.swapchain != self.swapchain {
            // Autre swapchain du même processus : on ne compte qu'une seule
            // swapchain (sinon les FPS seraient additionnés / doublés), mais on
            // bascule vers la plus active (menu pause, reprise du jeu...).
            let silent_ms = (s.qpc - self.last_qpc) as f64 * self.qpc_to_ms;
            let main_score = self.score_of(self.swapchain, s.qpc);
            let dominates = other_score >= SWITCH_MIN_FRAMES && other_score > 2 * main_score;
            let sustained = match self.challenger {
                Some((id, since)) if id == s.swapchain && dominates => {
                    (s.qpc - since) as f64 * self.qpc_to_ms >= SWITCH_SUSTAIN_MS
                }
                _ => {
                    self.challenger = dominates.then_some((s.swapchain, s.qpc));
                    false
                }
            };
            if silent_ms > SWAPCHAIN_SWITCH_MS || sustained {
                self.swapchain = s.swapchain;
                self.last_qpc = s.qpc;
                self.challenger = None;
                self.swapchain_switches += 1;
                // Les frametimes de l'ancienne swapchain restent valables pour
                // AVG / 1 % Low, mais l'écart jusqu'à la 1re image de la
                // nouvelle n'en est pas un (déjà garanti : last_qpc = s.qpc).
            }
            return;
        }
        let dt = (s.qpc - self.last_qpc) as f64 * self.qpc_to_ms;
        if dt <= 0.0 {
            return; // doublon ou événement en retard
        }
        self.last_qpc = s.qpc;
        if std::mem::take(&mut self.gap) || dt > MAX_FRAMETIME_MS || !dt.is_finite() {
            return;
        }
        let cap = self.ring.len();
        if self.len == cap {
            self.sum_ms -= self.ring[self.head] as f64;
            self.head = (self.head + 1) % cap;
            self.len -= 1;
        }
        let idx = (self.head + self.len) % cap;
        self.ring[idx] = dt as f32;
        self.len += 1;
        self.sum_ms += dt;
        self.trim();
        if self.cumulative {
            self.cum.add(dt);
        }
    }

    /// Enregistre l'activité de la swapchain de `s` ; renvoie son score récent.
    fn track(&mut self, s: FrameSample) -> u32 {
        let i = match self.activity.iter().position(|a| a.id == s.swapchain && a.last_qpc != 0) {
            Some(i) => i,
            None => {
                // Remplace la swapchain la moins récemment active.
                let i = (0..SC_SLOTS).min_by_key(|&i| self.activity[i].last_qpc).unwrap_or(0);
                self.activity[i] = ScActivity::new(s.swapchain, s.qpc);
                i
            }
        };
        self.activity[i].hit(s.qpc, self.bucket_ticks);
        self.activity[i].score(s.qpc, self.bucket_ticks)
    }

    fn score_of(&self, id: u64, now: i64) -> u32 {
        self.activity.iter().find(|a| a.id == id && a.last_qpc != 0).map_or(0, |a| a.score(now, self.bucket_ticks))
    }

    fn trim(&mut self) {
        let cap = self.ring.len();
        while self.len > 1 && self.sum_ms > self.window_ms {
            self.sum_ms -= self.ring[self.head] as f64;
            self.head = (self.head + 1) % cap;
            self.len -= 1;
        }
        if self.len == 0 {
            self.sum_ms = 0.0;
        }
    }

    #[inline]
    fn at(&self, i: usize) -> f32 {
        self.ring[(self.head + i) % self.ring.len()]
    }

    /// Swapchain mesurée et activité (images sur ~1 s) de chaque swapchain du
    /// processus, la mesurée en premier (journal de diagnostic).
    pub fn swapchains(&self, now: i64) -> (u64, [(u64, u32); SC_SLOTS]) {
        let mut out = [(0u64, 0u32); SC_SLOTS];
        let mut n = 0;
        for a in self.activity.iter().filter(|a| a.last_qpc != 0) {
            out[n] = (a.id, a.score(now, self.bucket_ticks));
            n += 1;
        }
        out[..n].sort_unstable_by_key(|&(id, sc)| (id != self.swapchain, u32::MAX - sc));
        (self.swapchain, out)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Itère sur les `n` frametimes les plus récents (du plus ancien au plus récent).
    pub fn recent(&self, n: usize) -> impl ExactSizeIterator<Item = f32> + '_ {
        let n = n.min(self.len);
        (self.len - n..self.len).map(move |i| self.at(i))
    }

    /// Recalcule les stats. `now_qpc` sert à détecter l'arrêt du rendu.
    /// Coût : O(n) + select_nth O(n) sur le scratch pré-alloué. Aucune allocation.
    pub fn compute(&mut self, now_qpc: i64) -> Computed {
        let stale = self.last_pid == 0 || (now_qpc - self.last_qpc) as f64 * self.qpc_to_ms > STALE_MS;
        if self.len < 2 || stale {
            self.cur = Computed { valid: false, ..Computed::default() };
            return self.cur;
        }

        // FPS instantanés : on remonte depuis la frame la plus récente.
        let mut acc = 0.0f64;
        let mut n = 0u32;
        for i in (0..self.len).rev() {
            acc += self.at(i) as f64;
            n += 1;
            if acc >= INSTANT_WINDOW_MS {
                break;
            }
        }
        let fps_now = fps_val(n as f64 * 1000.0 / acc);
        let frametime_ms = (acc / n as f64) as f32;

        if self.cumulative {
            let c = &self.cum;
            self.cur = Computed {
                valid: true,
                fps_now,
                frametime_ms,
                avg: fps_val(c.frames as f64 * 1000.0 / c.ms),
                min: fps_val(1000.0 / c.ft_max as f64),
                max: fps_val(1000.0 / c.ft_min as f64),
                low1: fps_val(c.low1() as f64),
                frames: c.frames.min(u32::MAX as u64) as u32,
            };
            return self.cur;
        }

        // Fenêtre glissante : min / max + copie dans le scratch pour le 1% low.
        let mut ft_min = f32::MAX;
        let mut ft_max = 0.0f32;
        for i in 0..self.len {
            let v = self.at(i);
            ft_min = ft_min.min(v);
            ft_max = ft_max.max(v);
            self.scratch[i] = v;
        }
        let k = (self.len / 100).max(1);
        let s = &mut self.scratch[..self.len];
        let pivot = self.len - k;
        s.select_nth_unstable_by(pivot, f32::total_cmp);
        let worst_sum: f64 = s[pivot..].iter().map(|&v| v as f64).sum();

        self.cur = Computed {
            valid: true,
            fps_now,
            frametime_ms,
            avg: fps_val(self.len as f64 * 1000.0 / self.sum_ms),
            min: fps_val(1000.0 / ft_max as f64),
            max: fps_val(1000.0 / ft_min as f64),
            low1: fps_val(1000.0 * k as f64 / worst_sum),
            frames: self.len as u32,
        };
        self.cur
    }
}

/// Processus suivis pour choisir celui qui dessine.
const PID_SLOTS: usize = 32;
/// Un processus de la famille (enfant d'un launcher) doit présenter au moins
/// autant d'images sur ~1 s pour être retenu à la place de la fenêtre.
const MIN_RENDER_SCORE: u32 = 10;

/// Choisit le processus dont on compte les images, parmi les candidats
/// (fenêtre au premier plan + sa famille, ou toutes les instances de
/// `target_process`) : celui qui présente réellement. Cas des launchers
/// (Hytale...) et des jeux dont la fenêtre n'appartient pas au processus qui
/// dessine. Table fixe, aucune allocation.
pub struct RenderPicker {
    slots: [ScActivity; PID_SLOTS],
    bucket: i64,
    current: u32,
}

impl RenderPicker {
    pub fn new(qpc_freq: i64) -> Self {
        Self { slots: [ScActivity::default(); PID_SLOTS], bucket: (qpc_freq.max(2)) / 2, current: 0 }
    }

    /// Un Present du processus `pid` (n'importe lequel, vu par ETW).
    pub fn observe(&mut self, pid: u32, qpc: i64) {
        let id = pid as u64;
        let i = match self.slots.iter().position(|a| a.id() == id && a.last_qpc() != 0) {
            Some(i) => i,
            None => {
                let i = (0..PID_SLOTS).min_by_key(|&i| self.slots[i].last_qpc()).unwrap_or(0);
                self.slots[i] = ScActivity::new(id, qpc);
                i
            }
        };
        self.slots[i].hit(qpc, self.bucket);
    }

    /// Present sur ~1 s.
    fn score(&self, pid: u32, now: i64) -> u32 {
        if pid == 0 {
            return 0;
        }
        self.slots.iter().find(|a| a.id() == pid as u64 && a.last_qpc() != 0).map_or(0, |a| a.score(now, self.bucket))
    }

    /// `candidates[0]` = cible principale ; les suivants (0 = vide) ne sont
    /// retenus que s'ils présentent nettement. Hystérésis : pas de va-et-vient
    /// entre deux processus actifs.
    pub fn choose(&mut self, candidates: &[u32], now: i64) -> u32 {
        let Some(&primary) = candidates.first() else { return self.current };
        if primary == 0 {
            return self.current; // pas encore de cible : on garde
        }
        let mut best = primary;
        let mut best_score = self.score(primary, now);
        for &p in &candidates[1..] {
            let sc = self.score(p, now);
            if p != 0 && sc >= MIN_RENDER_SCORE && sc > best_score {
                best = p;
                best_score = sc;
            }
        }
        let cur = self.current;
        if cur != best && cur != 0 && candidates.contains(&cur) {
            let sc = self.score(cur, now);
            if sc > 0 && sc * 2 >= best_score {
                return cur;
            }
        }
        self.current = best;
        best
    }
}

/// FPS affichable : fini, borné à [0, FPS_DISPLAY_MAX] (NaN / inf -> 0).
#[inline]
fn fps_val(v: f64) -> f32 {
    if v.is_finite() { v.clamp(0.0, FPS_DISPLAY_MAX as f64) as f32 } else { 0.0 }
}

/// Historique fixe (courbes de charge CPU/GPU), ring de taille constante.
pub struct History<const N: usize> {
    data: [f32; N],
    head: usize,
    len: usize,
}

impl<const N: usize> History<N> {
    pub const fn new() -> Self {
        Self { data: [0.0; N], head: 0, len: 0 }
    }
    pub fn push(&mut self, v: f32) {
        let v = if v.is_finite() { v } else { 0.0 };
        let idx = (self.head + self.len) % N;
        self.data[idx] = v;
        if self.len < N {
            self.len += 1;
        } else {
            self.head = (self.head + 1) % N;
        }
    }
    /// Les `n` dernières valeurs, de la plus ancienne à la plus récente.
    pub fn recent(&self, n: usize) -> impl ExactSizeIterator<Item = f32> + '_ {
        let n = n.min(self.len);
        (self.len - n..self.len).map(move |i| self.data[(self.head + i) % N])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQ: i64 = 10_000_000; // QPC à 10 MHz
    const SC: u64 = 0xABCD;

    fn feed_from(st: &mut FrameStats, mut t: i64, frametimes_ms: &[f64]) -> i64 {
        for &ft in frametimes_ms {
            t += (ft * FREQ as f64 / 1000.0) as i64;
            st.push(FrameSample { pid: 42, swapchain: SC, qpc: t });
        }
        t
    }

    fn feed(st: &mut FrameStats, frametimes_ms: &[f64]) -> i64 {
        let t = 1_000_000i64;
        st.push(FrameSample { pid: 42, swapchain: SC, qpc: t });
        feed_from(st, t, frametimes_ms)
    }

    #[test]
    fn constant_60fps() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let t = feed(&mut st, &[1000.0 / 60.0; 300]);
        let c = st.compute(t);
        assert!(c.valid);
        assert!((c.avg - 60.0).abs() < 0.1, "{c:?}");
        assert!((c.fps_now - 60.0).abs() < 0.5);
        assert!((c.low1 - 60.0).abs() < 0.1);
        assert!((c.frametime_ms - 16.667).abs() < 0.01);
    }

    #[test]
    fn bursty_presents_give_stable_instant_fps() {
        // 60 FPS réels, mais Present en rafales côté CPU (file d'images) :
        // 1 ms, 1 ms, 48 ms... Le chiffre affiché doit rester ~60 à chaque instant.
        let mut st = FrameStats::new(FREQ, 10.0);
        let mut t = feed(&mut st, &[1000.0 / 60.0; 120]);
        for _ in 0..200 {
            t = feed_from(&mut st, t, &[1.0, 1.0, 48.0]);
            let c = st.compute(t);
            assert!((c.fps_now - 60.0).abs() < 3.5, "{c:?}");
        }
        // Les vraies valeurs brutes restent dans le ring (Min / Max non lissés).
        let c = st.compute(t);
        assert!(c.max > 900.0 && c.min < 21.0, "{c:?}");
    }

    #[test]
    fn one_percent_low_catches_stutter() {
        let mut st = FrameStats::new(FREQ, 60.0);
        let mut fts = vec![10.0; 990];
        fts.extend(std::iter::repeat_n(50.0, 10)); // 1 % de frames à 50 ms
        let t = feed(&mut st, &fts);
        let c = st.compute(t);
        assert!((c.low1 - 20.0).abs() < 0.01, "{c:?}");
        assert!((c.min - 20.0).abs() < 0.01);
        assert!((c.max - 100.0).abs() < 0.01);
    }

    #[test]
    fn sliding_window_drops_old_frames() {
        let mut st = FrameStats::new(FREQ, 1.0);
        let t = feed(&mut st, &[10.0; 500]); // 5 s de frames, fenêtre 1 s
        assert!(st.len() <= 101);
        assert!((st.compute(t).avg - 100.0).abs() < 0.5);
    }

    #[test]
    fn cumulative_mode_since_reset() {
        let mut st = FrameStats::new(FREQ, 0.0);
        assert!(st.is_cumulative());
        // 30 s à 100 FPS puis 30 s à 50 FPS : AVG = 4500 frames / 60 s = 75
        let t = feed(&mut st, &[10.0; 3000]);
        let t = feed_from(&mut st, t, &[20.0; 1500]);
        let c = st.compute(t);
        assert!((c.avg - 75.0).abs() < 0.1, "{c:?}");
        assert!((c.min - 50.0).abs() < 0.1);
        assert!((c.max - 100.0).abs() < 0.1);
        assert!((c.low1 - 50.0).abs() < 0.2, "{c:?}");
        assert!((c.fps_now - 50.0).abs() < 0.5);
        assert_eq!(c.frames, 4500);
        st.reset();
        let t = feed_from(&mut st, t, &[5.0; 400]);
        assert!((st.compute(t).avg - 200.0).abs() < 0.5);
    }

    #[test]
    fn cumulative_low1_with_long_frames() {
        let mut st = FrameStats::new(FREQ, 0.0);
        let mut fts = vec![10.0; 990];
        fts.extend(std::iter::repeat_n(250.0, 10)); // au-delà de l'histogramme
        let t = feed(&mut st, &fts);
        assert!((st.compute(t).low1 - 4.0).abs() < 0.01);
    }

    #[test]
    fn secondary_swapchain_is_ignored() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let mut t = 1_000_000i64;
        st.push(FrameSample { pid: 42, swapchain: SC, qpc: t });
        for i in 0..600 {
            t += FREQ / 100; // 100 FPS sur la swapchain principale
            st.push(FrameSample { pid: 42, swapchain: SC, qpc: t });
            if i % 2 == 0 {
                // une 2e swapchain (launcher / overlay) qui présente en même temps
                st.push(FrameSample { pid: 42, swapchain: 0x9999, qpc: t + 10 });
            }
        }
        let c = st.compute(t);
        assert!((c.avg - 100.0).abs() < 0.5, "{c:?}");
    }

    #[test]
    fn swapchain_recreated_switches() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let t = feed(&mut st, &[10.0; 100]);
        // L'ancienne swapchain s'arrête ; une nouvelle démarre 600 ms plus tard.
        let mut t2 = t + FREQ * 6 / 10;
        st.push(FrameSample { pid: 42, swapchain: 0x7777, qpc: t2 });
        for _ in 0..100 {
            t2 += FREQ / 50;
            st.push(FrameSample { pid: 42, swapchain: 0x7777, qpc: t2 });
        }
        assert!((st.compute(t2).fps_now - 50.0).abs() < 0.5);
    }

    /// Scénario "pause" : le jeu passe le menu pause sur une autre swapchain
    /// tout en continuant à présenter un peu sur la principale, puis reprend.
    #[test]
    fn pause_menu_then_resume_follows_active_swapchain() {
        const MENU: u64 = 0x5555;
        let mut st = FrameStats::new(FREQ, 10.0);
        let mut t = feed(&mut st, &[10.0; 300]); // jeu à 100 FPS
        // Pause 5 s : menu à 60 FPS, principale à ~2,5 FPS (toutes les 400 ms).
        let menu_step = FREQ / 60;
        for i in 1..=300i64 {
            t += menu_step;
            st.push(FrameSample { pid: 42, swapchain: MENU, qpc: t });
            if i % 24 == 0 {
                st.push(FrameSample { pid: 42, swapchain: SC, qpc: t + 1 });
            }
        }
        assert!((st.compute(t).fps_now - 60.0).abs() < 2.0, "pendant la pause : {:?}", st.cur);
        // Reprise : principale à 100 FPS, le menu continue à 2 FPS en fond.
        for i in 1..=300i64 {
            t += FREQ / 100;
            st.push(FrameSample { pid: 42, swapchain: SC, qpc: t });
            if i % 50 == 0 {
                st.push(FrameSample { pid: 42, swapchain: MENU, qpc: t + 1 });
            }
        }
        let c = st.compute(t);
        assert!((c.fps_now - 100.0).abs() < 1.0, "après la reprise : {c:?}");
    }

    /// Mouvement en jeu : une swapchain secondaire (mini-carte, UI...) ne
    /// présente que par rafales de < 1,5 s pendant que le jeu ralentit un peu.
    /// Les FPS affichés doivent rester ceux du jeu, sans alterner.
    #[test]
    fn intermittent_secondary_swapchain_does_not_flap() {
        const UI: u64 = 0x4242;
        let mut st = FrameStats::new(FREQ, 10.0);
        let mut t = feed(&mut st, &[1000.0 / 60.0; 120]);
        for cycle in 0..10 {
            // 1,2 s de mouvement : jeu à 55 FPS, secondaire à 130 FPS.
            let end = t + FREQ * 12 / 10;
            let (mut tg, mut tu) = (t, t + 7);
            while tg < end {
                if tu < tg {
                    st.push(FrameSample { pid: 42, swapchain: UI, qpc: tu });
                    tu += FREQ / 130;
                } else {
                    tg += FREQ / 55;
                    st.push(FrameSample { pid: 42, swapchain: SC, qpc: tg });
                }
                let c = st.compute(tg.max(tu));
                assert!(c.fps_now < 70.0, "cycle {cycle} : {c:?}");
            }
            // 0,8 s à l'arrêt : jeu à 60 FPS seul.
            t = feed_from(&mut st, tg, &[1000.0 / 60.0; 48]);
        }
        assert_eq!(st.swapchain_switches, 0);
        assert_eq!(st.swapchains(t).0, SC);
    }

    /// La 1re swapchain vue est secondaire et lente : on doit basculer vite
    /// vers celle du jeu, sans attendre qu'elle se taise.
    #[test]
    fn slow_first_swapchain_does_not_capture() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let mut t = 1_000_000i64;
        st.push(FrameSample { pid: 42, swapchain: 0x1111, qpc: t });
        for i in 1..=500i64 {
            t += FREQ / 100;
            st.push(FrameSample { pid: 42, swapchain: SC, qpc: t });
            if i % 20 == 0 {
                st.push(FrameSample { pid: 42, swapchain: 0x1111, qpc: t + 1 }); // 5 FPS
            }
        }
        assert!((st.compute(t).fps_now - 100.0).abs() < 1.0, "{:?}", st.cur);
    }

    #[test]
    fn reset_and_pid_change() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let t = feed(&mut st, &[10.0; 50]);
        st.reset();
        assert!(!st.compute(t).valid);
        st.push(FrameSample { pid: 7, swapchain: SC, qpc: t + 100_000 });
        assert_eq!(st.len(), 0);
    }

    /// Alt-Tab : l'écart jusqu'au retour ne doit pas devenir un frametime.
    #[test]
    fn alt_tab_gap_is_not_a_frametime() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let t = feed(&mut st, &[10.0; 200]);
        st.mark_gap();
        let t = feed_from(&mut st, t + FREQ * 8 / 10, &[10.0; 100]); // absent 800 ms
        let c = st.compute(t);
        assert!((c.min - 100.0).abs() < 0.5, "Min faussé par l'Alt-Tab : {c:?}");
        assert!((c.low1 - 100.0).abs() < 0.5, "{c:?}");
    }

    /// Un autre processus qui présente brièvement ne remet pas les stats à zéro ;
    /// s'il présente en continu plus de 2 s, il devient la cible.
    #[test]
    fn other_pid_needs_sustained_presents() {
        let mut st = FrameStats::new(FREQ, 0.0); // cumulatif
        let mut t = feed(&mut st, &[10.0; 300]);
        for _ in 0..50 {
            t += FREQ / 60;
            st.push(FrameSample { pid: 99, swapchain: 1, qpc: t }); // ~0,8 s
        }
        st.mark_gap();
        let t = feed_from(&mut st, t, &[10.0; 10]);
        // 300 + 10 images, moins la 1re après le retour (pas de frametime).
        assert_eq!(st.compute(t).frames, 309, "stats conservées après un Alt-Tab bref");

        let mut t = t;
        for _ in 0..200 {
            t += FREQ / 60;
            st.push(FrameSample { pid: 99, swapchain: 1, qpc: t }); // ~3,3 s
        }
        let c = st.compute(t);
        assert!(c.valid && (c.fps_now - 60.0).abs() < 2.0, "bascule vers le nouveau processus : {c:?}");
        assert!(c.frames < 100);
    }

    #[test]
    fn absurd_fps_are_clamped() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let t = feed(&mut st, &[0.01; 500]); // 100 000 FPS
        let c = st.compute(t);
        assert!(c.valid && c.fps_now <= FPS_DISPLAY_MAX && c.max <= FPS_DISPLAY_MAX && c.avg.is_finite());
    }

    /// Launcher (fenêtre au premier plan, ne dessine presque rien) dont
    /// l'enfant (le jeu) présente à 120 FPS : c'est l'enfant qui est mesuré.
    #[test]
    fn picker_follows_rendering_child_of_launcher() {
        const LAUNCHER: u32 = 100;
        const GAME: u32 = 200;
        let mut pk = RenderPicker::new(FREQ);
        let mut t = 1_000_000i64;
        let cands = [LAUNCHER, GAME, 0, 0];
        for i in 0..240 {
            t += FREQ / 120;
            pk.observe(GAME, t);
            if i % 60 == 0 {
                pk.observe(LAUNCHER, t + 1); // 2 FPS
            }
        }
        assert_eq!(pk.choose(&cands, t), GAME);
        // Le jeu se ferme : retour à la fenêtre au premier plan.
        let later = t + 3 * FREQ;
        pk.observe(LAUNCHER, later);
        assert_eq!(pk.choose(&cands, later), LAUNCHER);
        // Un enfant qui présente peu (< 10/s) ne vole pas la cible.
        let mut t2 = later;
        for _ in 0..5 {
            t2 += FREQ / 5;
            pk.observe(GAME, t2);
        }
        assert_eq!(pk.choose(&cands, t2), LAUNCHER);
    }

    /// La fenêtre au premier plan qui dessine elle-même reste prioritaire.
    #[test]
    fn picker_prefers_foreground_when_it_renders() {
        let mut pk = RenderPicker::new(FREQ);
        let mut t = 1_000_000i64;
        for _ in 0..120 {
            t += FREQ / 60;
            pk.observe(1, t);
            pk.observe(2, t + 1); // enfant aussi actif (ex. navigateur intégré)
        }
        assert_eq!(pk.choose(&[1, 2], t), 1);
        // Processus fermé (plus candidat) : on ne reste pas accroché.
        assert_eq!(pk.choose(&[3, 0], t), 3);
    }

    #[test]
    fn stale_detection() {
        let mut st = FrameStats::new(FREQ, 10.0);
        let t = feed(&mut st, &[10.0; 50]);
        assert!(st.compute(t).valid);
        assert!(!st.compute(t + 2 * FREQ).valid);
    }

    #[test]
    fn history_ring() {
        let mut h = History::<4>::new();
        for v in 0..6 {
            h.push(v as f32);
        }
        let v: Vec<f32> = h.recent(10).collect();
        assert_eq!(v, vec![2.0, 3.0, 4.0, 5.0]);
    }
}
