//! Sélection du backend GPU : NVML (NVIDIA) si présent, sinon générique
//! (PDH + D3DKMT, couvre AMD / Intel / NVIDIA sans NVML).

mod generic;
mod nvml;

use crate::shared::Snapshot;

pub enum Gpu {
    Nvml(nvml::Nvml),
    Generic(Box<generic::Generic>),
    None,
}

impl Gpu {
    pub fn detect(want_usage: bool, want_vram: bool) -> Self {
        if let Some(n) = nvml::Nvml::load() {
            return Gpu::Nvml(n);
        }
        match generic::Generic::new(want_usage, want_vram) {
            Some(g) => Gpu::Generic(Box::new(g)),
            None => {
                crate::log_warn!("GPU: aucun adaptateur exploitable");
                Gpu::None
            }
        }
    }

    pub fn sample(&mut self, s: &mut Snapshot, want_vram: bool) -> Result<(), &'static str> {
        match self {
            Gpu::Nvml(n) => n.sample(s, want_vram),
            Gpu::Generic(g) => g.sample(s),
            Gpu::None => Err("aucun GPU"),
        }
    }
}
