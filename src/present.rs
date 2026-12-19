//! Appariement `Present_Start` / `Present_Stop` (même principe que PresentMon).
//!
//! Compter chaque `Present_Start` surestime les FPS, parfois du simple au double :
//! - un `Present(DXGI_PRESENT_DO_NOT_WAIT)` qui renvoie `WAS_STILL_DRAWING`
//!   n'affiche rien et est réessayé aussitôt : 2 événements pour 1 image ;
//! - un `Present` « occlus » (`DXGI_STATUS_OCCLUDED`) ou pendant un changement
//!   de mode n'affiche rien non plus ;
//! - un runtime peut en appeler un autre sur le même thread (D3D9 → DXGI,
//!   D3D11on12, OpenGL/Vulkan présentés via DXGI…) : `Present` imbriqué,
//!   2 événements (2 swapchains différentes) pour 1 image.
//!
//! Une image n'est donc comptée qu'au `Present_Stop` du `Present` le plus
//! externe d'un thread, et seulement s'il a réussi. Son horodatage reste celui
//! du `Present_Start` (définition « MsBetweenPresents » de PresentMon).
//!
//! Code portable (testé sous tous les OS) ; aucune allocation.

use crate::shared::FrameSample;

/// Threads en cours de `Present` suivis simultanément (tous processus).
const SLOTS: usize = 64;
/// Un `Present` sans `Present_Stop` depuis ce délai est considéré comme perdu
/// (événement ETW perdu) : un nouveau `Present_Start` sur ce thread n'est alors
/// plus « imbriqué ». Largement au-dessus du blocage d'un Present (vsync,
/// file d'images pleine), largement en dessous de deux images à 4 FPS.
const STALE_MS: f64 = 250.0;
/// Si aucun `Present_Stop` n'est jamais reçu (pilote / Windows qui ne l'émet
/// pas), on revient au comptage des seuls `Present_Start` après ce nombre de
/// débuts, plutôt que de ne plus rien compter.
const NO_STOP_FALLBACK: u64 = 300;

// HRESULT de succès qui n'affichent pourtant aucune image.
const DXGI_STATUS_OCCLUDED: u32 = 0x087A_0001;
const DXGI_STATUS_NO_DESKTOP_ACCESS: u32 = 0x087A_0005;
const DXGI_STATUS_MODE_CHANGE_IN_PROGRESS: u32 = 0x087A_0008;
const S_PRESENT_OCCLUDED: u32 = 0x0876_0868;
const S_PRESENT_MODE_CHANGED: u32 = 0x0876_087B;

/// Le `Present` a-t-il produit une image ? (échecs : HRESULT négatif, dont
/// `DXGI_ERROR_WAS_STILL_DRAWING` / `D3DERR_WASSTILLDRAWING`).
pub fn presented(result: u32) -> bool {
    (result as i32) >= 0
        && !matches!(
            result,
            DXGI_STATUS_OCCLUDED
                | DXGI_STATUS_NO_DESKTOP_ACCESS
                | DXGI_STATUS_MODE_CHANGE_IN_PROGRESS
                | S_PRESENT_OCCLUDED
                | S_PRESENT_MODE_CHANGED
        )
}

#[derive(Clone, Copy, Default)]
struct Pending {
    tid: u32, // 0 = case libre
    depth: u16,
    sample: FrameSample,
}

/// Compteurs pour le journal de diagnostic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Images comptées.
    pub frames: u64,
    /// Present terminés sans image (échec, réessai, occlusion).
    pub failed: u64,
    /// Present imbriqués ignorés (runtime appelé par un autre).
    pub nested: u64,
    /// Present_Stop perdus (Present compté quand même).
    pub lost_stop: u64,
}

pub struct PresentTracker {
    slots: [Pending; SLOTS],
    stale_ticks: i64,
    starts: u64,
    stops: u64,
    /// Aucun Present_Stop reçu : chaque Present_Start compte (ancien comportement).
    start_only: bool,
    pub counts: Counts,
}

impl PresentTracker {
    pub fn new(qpc_freq: i64) -> Self {
        Self {
            slots: [Pending::default(); SLOTS],
            stale_ticks: (STALE_MS / 1000.0 * qpc_freq.max(1) as f64) as i64,
            starts: 0,
            stops: 0,
            start_only: false,
            counts: Counts::default(),
        }
    }

    pub fn start_only(&self) -> bool {
        self.start_only
    }

    /// `Present_Start` sur le thread `tid`. Renvoie éventuellement une image à
    /// compter (mode de repli, ou Present précédent dont le Stop a été perdu).
    pub fn on_start(&mut self, tid: u32, s: FrameSample) -> Option<FrameSample> {
        self.starts += 1;
        if !self.start_only && self.stops == 0 && self.starts >= NO_STOP_FALLBACK {
            self.start_only = true;
            self.slots = [Pending::default(); SLOTS];
            crate::log_warn!("ETW: aucun Present_Stop reçu, comptage sur Present_Start seul (moins précis)");
        }
        if self.start_only {
            self.counts.frames += 1;
            return Some(s);
        }
        let tid = tid.max(1);
        if let Some(p) = self.slots.iter_mut().find(|p| p.tid == tid) {
            if s.qpc - p.sample.qpc < self.stale_ticks {
                // Present appelé depuis un autre Present du même thread.
                p.depth = p.depth.saturating_add(1);
                self.counts.nested += 1;
                return None;
            }
            // Le Stop du Present précédent a été perdu : on le compte quand même
            // (il a très probablement affiché une image) et on suit le nouveau.
            let old = p.sample;
            *p = Pending { tid, depth: 1, sample: s };
            self.counts.lost_stop += 1;
            self.counts.frames += 1;
            return Some(old);
        }
        // Case libre, sinon la plus ancienne (son Stop est perdu depuis longtemps).
        let i = self
            .slots
            .iter()
            .position(|p| p.tid == 0)
            .unwrap_or_else(|| (0..SLOTS).min_by_key(|&i| self.slots[i].sample.qpc).unwrap_or(0));
        self.slots[i] = Pending { tid, depth: 1, sample: s };
        None
    }

    /// `Present_Stop` sur le thread `tid`, avec le HRESULT du Present.
    pub fn on_stop(&mut self, tid: u32, result: u32) -> Option<FrameSample> {
        self.stops += 1;
        if self.start_only {
            return None;
        }
        let tid = tid.max(1);
        // Stop sans Start (session démarrée au milieu d'un Present) : ignoré.
        let p = self.slots.iter_mut().find(|p| p.tid == tid)?;
        if p.depth > 1 {
            p.depth -= 1;
            return None;
        }
        let s = p.sample;
        *p = Pending::default();
        if presented(result) {
            self.counts.frames += 1;
            Some(s)
        } else {
            self.counts.failed += 1;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQ: i64 = 10_000_000;
    const MS: i64 = FREQ / 1000;
    const WAS_STILL_DRAWING: u32 = 0x887A_000A;

    fn smp(qpc: i64, sc: u64) -> FrameSample {
        FrameSample { pid: 42, swapchain: sc, qpc }
    }

    #[test]
    fn simple_present_counts_once_with_start_timestamp() {
        let mut t = PresentTracker::new(FREQ);
        assert!(t.on_start(7, smp(100 * MS, 1)).is_none());
        let f = t.on_stop(7, 0).expect("image");
        assert_eq!(f.qpc, 100 * MS);
        assert_eq!(t.counts.frames, 1);
    }

    #[test]
    fn do_not_wait_retries_count_as_one_frame() {
        // 60 images, chacune précédée d'un essai qui renvoie WAS_STILL_DRAWING :
        // 120 Present_Start, mais 60 images.
        let mut t = PresentTracker::new(FREQ);
        let mut frames = 0;
        for i in 0..60 {
            let q = i * 16 * MS;
            t.on_start(3, smp(q, 1));
            assert!(t.on_stop(3, WAS_STILL_DRAWING).is_none());
            t.on_start(3, smp(q + MS, 1));
            frames += t.on_stop(3, 0).is_some() as u32;
        }
        assert_eq!(frames, 60);
        assert_eq!(t.counts.failed, 60);
    }

    #[test]
    fn nested_runtime_present_is_ignored() {
        // D3D9 -> DXGI sur le même thread : une seule image (la plus externe).
        let mut t = PresentTracker::new(FREQ);
        t.on_start(5, smp(10 * MS, 0xD3D9));
        t.on_start(5, smp(10 * MS + 50, 0xD8));
        assert!(t.on_stop(5, 0).is_none());
        let f = t.on_stop(5, 0).expect("image externe");
        assert_eq!(f.swapchain, 0xD3D9);
        assert_eq!((t.counts.frames, t.counts.nested), (1, 1));
    }

    #[test]
    fn occluded_present_is_not_a_frame() {
        let mut t = PresentTracker::new(FREQ);
        t.on_start(1, smp(0, 1));
        assert!(t.on_stop(1, DXGI_STATUS_OCCLUDED).is_none());
        assert!(presented(0) && !presented(WAS_STILL_DRAWING));
    }

    #[test]
    fn threads_are_independent() {
        let mut t = PresentTracker::new(FREQ);
        t.on_start(1, smp(0, 1));
        t.on_start(2, smp(MS, 2));
        assert_eq!(t.on_stop(2, 0).map(|f| f.swapchain), Some(2));
        assert_eq!(t.on_stop(1, 0).map(|f| f.swapchain), Some(1));
    }

    #[test]
    fn lost_stop_does_not_swallow_frames() {
        let mut t = PresentTracker::new(FREQ);
        t.on_start(9, smp(0, 1)); // Stop perdu
        let old = t.on_start(9, smp(400 * MS, 1)).expect("Present précédent compté");
        assert_eq!(old.qpc, 0);
        assert!(t.on_stop(9, 0).is_some());
        assert_eq!(t.counts.lost_stop, 1);
    }

    #[test]
    fn falls_back_to_start_only_without_stop_events() {
        let mut t = PresentTracker::new(FREQ);
        let mut got = 0;
        for i in 0..NO_STOP_FALLBACK as i64 + 100 {
            got += t.on_start(4, smp(i * 16 * MS, 1)).is_some() as u32;
        }
        assert!(t.start_only());
        assert!(got >= 100, "{got}");
    }
}
