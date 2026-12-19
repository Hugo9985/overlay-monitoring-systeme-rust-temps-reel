//! GPU générique (AMD / Intel / tout pilote WDDM 2.x), sans droits admin :
//! - choix de l'adaptateur : DXGI, celui qui a le plus de VRAM dédiée
//! - charge : PDH `GPU Engine(*)\Utilization Percentage`, agrégée comme le
//!   Gestionnaire des tâches (somme par moteur, puis max des moteurs)
//! - VRAM utilisée : PDH `GPU Adapter Memory(*)\Dedicated Usage`
//! - température / fréquence : `D3DKMTQueryAdapterInfo` (ADAPTERPERFDATA /
//!   NODEPERFDATA), la source de la température GPU du Gestionnaire des tâches.
//!   Disponible si le pilote l'expose (WDDM 2.4+), sinon "--".

use crate::metrics::pdh::{ArrayBuf, Counter, Query};
use crate::shared::{NA, Snapshot};
use crate::util::{find_ascii_ci, parse_u32_utf16};
use windows::Wdk::Graphics::Direct3D::*;
use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};

const GB: f64 = 1024.0 * 1024.0 * 1024.0;
const MAX_ENGINES: usize = 64;

pub struct Generic {
    luid_tag: [u8; 32], // "luid_0x00000000_0x0000abcd" en ASCII
    luid_len: usize,
    vram_total_gb: f32,
    q: Option<Query>,
    engines: Option<Counter>,
    mem: Option<Counter>,
    buf: ArrayBuf,
    kmt_adapter: u32,
}

unsafe impl Send for Generic {}

impl Generic {
    pub fn new(want_usage: bool, want_vram: bool) -> Option<Self> {
        let (luid, vram, name) = best_adapter()?;
        crate::log_info!("GPU: adaptateur {name} ({:.1} Go), mode générique (PDH + D3DKMT)", vram as f64 / GB);

        let mut luid_tag = [0u8; 32];
        let tag = format!("luid_0x{:08x}_0x{:08x}", luid.HighPart as u32, luid.LowPart);
        luid_tag[..tag.len()].copy_from_slice(tag.as_bytes());

        let q = Query::new();
        let (mut engines, mut mem) = (None, None);
        if let Some(q) = q.as_ref() {
            if want_usage {
                engines = q.add(r"\GPU Engine(*)\Utilization Percentage");
            }
            if want_vram {
                mem = q.add(r"\GPU Adapter Memory(*)\Dedicated Usage");
            }
            q.collect();
        }

        let mut open = D3DKMT_OPENADAPTERFROMLUID { AdapterLuid: luid, hAdapter: 0 };
        let kmt_adapter = if unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }.is_ok() { open.hAdapter } else { 0 };

        Some(Self {
            luid_tag,
            luid_len: tag.len(),
            vram_total_gb: (vram as f64 / GB) as f32,
            q,
            engines,
            mem,
            buf: ArrayBuf::default(),
            kmt_adapter,
        })
    }

    pub fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        let tag = &self.luid_tag[..self.luid_len];
        let pdh_ok = self.q.as_ref().is_some_and(|q| q.collect());
        if !pdh_ok {
            s.gpu_usage = NA;
            s.vram_used_gb = NA;
        } else {
            if let Some(c) = self.engines {
                let mut per_engine = [0.0f64; MAX_ENGINES];
                self.buf.read(c, |name, v| {
                    // pid_1234_luid_0x..._0x..._phys_0_eng_3_engtype_3D
                    if find_ascii_ci(name, tag).is_none() {
                        return;
                    }
                    if let Some(p) = find_ascii_ci(name, b"_eng_")
                        && let Some(e) = parse_u32_utf16(&name[p + 5..])
                        && (e as usize) < MAX_ENGINES
                    {
                        per_engine[e as usize] += v;
                    }
                });
                let max = per_engine.iter().copied().fold(0.0, f64::max);
                s.gpu_usage = max.clamp(0.0, 100.0) as f32;
            }
            if let Some(c) = self.mem {
                let mut used = 0.0;
                self.buf.read(c, |name, v| {
                    if find_ascii_ci(name, tag).is_some() {
                        used += v;
                    }
                });
                s.vram_used_gb = (used / GB) as f32;
                s.vram_total_gb = self.vram_total_gb;
            }
        }

        // Jamais d'ancienne valeur : une lecture ratée donne "--".
        s.gpu_temp_c = NA;
        s.gpu_clock_mhz = NA;
        if self.kmt_adapter != 0 {
            let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
            if query(self.kmt_adapter, KMTQAITYPE_ADAPTERPERFDATA, &mut perf) && perf.Temperature > 0 {
                s.gpu_temp_c = perf.Temperature as f32 / 10.0; // déci-degrés Celsius
            }
            let mut node = D3DKMT_NODE_PERFDATA { NodeOrdinal: 0, ..Default::default() };
            if query(self.kmt_adapter, KMTQAITYPE_NODEPERFDATA, &mut node) && node.Frequency > 0 {
                s.gpu_clock_mhz = (node.Frequency / 1_000_000) as f32;
            }
        }
        // Requête PDH présente mais en échec : à recréer (adaptateur réinitialisé).
        if self.q.is_some() && !pdh_ok { Err("PDH GPU: collecte impossible") } else { Ok(()) }
    }
}

impl Drop for Generic {
    fn drop(&mut self) {
        if self.kmt_adapter != 0 {
            let close = D3DKMT_CLOSEADAPTER { hAdapter: self.kmt_adapter };
            unsafe {
                let _ = D3DKMTCloseAdapter(&close);
            }
        }
    }
}

fn query<T>(adapter: u32, ty: KMTQUERYADAPTERINFOTYPE, out: &mut T) -> bool {
    let mut q = D3DKMT_QUERYADAPTERINFO {
        hAdapter: adapter,
        Type: ty,
        pPrivateDriverData: out as *mut T as *mut _,
        PrivateDriverDataSize: size_of::<T>() as u32,
    };
    unsafe { D3DKMTQueryAdapterInfo(&mut q) }.is_ok()
}

/// Adaptateur matériel avec le plus de VRAM dédiée (= le GPU dédié sur un portable hybride).
fn best_adapter() -> Option<(LUID, u64, String)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
    let mut best: Option<(LUID, u64, String)> = None;
    for i in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else { continue };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
            continue;
        }
        let vram = desc.DedicatedVideoMemory as u64;
        if best.as_ref().is_none_or(|b| vram > b.1) {
            let n = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
            best = Some((desc.AdapterLuid, vram, String::from_utf16_lossy(&desc.Description[..n])));
        }
    }
    best
}
