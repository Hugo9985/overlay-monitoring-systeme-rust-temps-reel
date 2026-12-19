//! Les sondes de métriques Windows (CPU, GPU, température, réseau, audio),
//! chacune isolée dans son thread et surveillée par `crate::watchdog`.
//!
//! Une sonde bloquée (NVML pendant un reset du pilote, WASAPI pendant un
//! changement de casque, PDH lent, serveur LHM muet) ne fige plus que ses
//! propres valeurs, qui passent à "--" ; les autres et les FPS continuent.

use super::{audio, cpu, gpu, network, sensors};
use crate::config::Config;
use crate::shared::{NA, Shared, Snapshot};
use crate::watchdog::{Factory, Probe, Source, Spec};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Cpu,
    Gpu,
    Temp,
    Net,
    Audio,
}

impl Kind {
    pub const ALL: [Kind; 5] = [Kind::Cpu, Kind::Gpu, Kind::Temp, Kind::Net, Kind::Audio];

    fn enabled(self, cfg: &Config) -> bool {
        let m = &cfg.metrics;
        match self {
            Kind::Cpu => m.cpu,
            Kind::Gpu => m.gpu || m.vram,
            Kind::Temp => m.cpu && m.cpu_temp,
            Kind::Net => m.network,
            Kind::Audio => m.audio,
        }
    }

    fn spec(self, cfg: &Config) -> Spec {
        let base = Duration::from_millis(cfg.general.metrics_interval_ms as u64);
        let (name, thread_name, interval) = match self {
            Kind::Cpu => ("CPU", "probe-cpu", base),
            Kind::Gpu => ("GPU", "probe-gpu", base),
            Kind::Temp => ("Température CPU", "probe-temp", base.max(Duration::from_secs(1))),
            Kind::Net => ("Réseau", "probe-net", base),
            Kind::Audio => ("Audio", "probe-audio", Duration::from_secs(5)),
        };
        Spec {
            name,
            thread_name,
            interval,
            // ~3 mesures ratées -> "--"
            stale_after: (interval * 3).max(Duration::from_secs(3)) + Duration::from_millis(500),
            stuck_after: (interval * 3).max(Duration::from_secs(8)),
            reinit_after: Duration::from_secs(5),
            rebuild_delay: Duration::from_secs(10),
        }
    }

    fn factory(self, cfg: &Config) -> Factory {
        let cfg = cfg.clone();
        Arc::new(move || {
            let m = &cfg.metrics;
            match self {
                Kind::Cpu => cpu::Cpu::new(m.cpu_per_core).map(|c| Box::new(c) as Box<dyn Source>),
                Kind::Gpu => match gpu::Gpu::detect(m.gpu, m.vram) {
                    gpu::Gpu::None => None,
                    g => Some(Box::new(GpuSource { g, vram: m.vram })),
                },
                Kind::Temp => Some(Box::new(sensors::Sensors::new(
                    cfg.sensors.provider,
                    &cfg.sensors.cpu_temp_label,
                    cfg.sensors.lhm_port,
                ))),
                Kind::Net => Some(Box::new(NetSource {
                    t: network::Throughput::new(),
                    dest: m.ping_host.trim().parse::<Ipv4Addr>().ok(),
                })),
                Kind::Audio => audio::Audio::new().map(|a| Box::new(a) as Box<dyn Source>),
            }
        })
    }

    /// La partie de la config utilisée par la source a changé -> la recréer.
    fn config_changed(self, a: &Config, b: &Config) -> bool {
        let (ma, mb) = (&a.metrics, &b.metrics);
        a.general.metrics_interval_ms != b.general.metrics_interval_ms
            || match self {
                Kind::Cpu => ma.cpu_per_core != mb.cpu_per_core,
                Kind::Gpu => ma.gpu != mb.gpu || ma.vram != mb.vram,
                Kind::Temp => a.sensors != b.sensors,
                Kind::Net => ma.ping_host != mb.ping_host,
                Kind::Audio => false,
            }
    }

    /// Copie dans `to` les champs dont cette sonde est responsable.
    fn copy(self, from: &Snapshot, to: &mut Snapshot) {
        match self {
            Kind::Cpu => {
                to.cpu_usage = from.cpu_usage;
                to.cpu_cores = from.cpu_cores;
                to.cpu_core_count = from.cpu_core_count;
                to.cpu_freq_mhz = from.cpu_freq_mhz;
            }
            Kind::Gpu => {
                to.gpu_usage = from.gpu_usage;
                to.gpu_temp_c = from.gpu_temp_c;
                to.gpu_clock_mhz = from.gpu_clock_mhz;
                to.vram_used_gb = from.vram_used_gb;
                to.vram_total_gb = from.vram_total_gb;
            }
            Kind::Temp => to.cpu_temp_c = from.cpu_temp_c,
            Kind::Net => {
                to.net_down_bps = from.net_down_bps;
                to.net_up_bps = from.net_up_bps;
            }
            Kind::Audio => {
                to.audio_period_ms = from.audio_period_ms;
                to.audio_rate_khz = from.audio_rate_khz;
            }
        }
    }

    /// Valeurs "non disponibles" ("--"). Le nombre de cœurs est conservé pour
    /// que la fenêtre ne change pas de taille.
    fn clear(self, to: &mut Snapshot) {
        let cores = to.cpu_core_count;
        self.copy(&Snapshot::default(), to);
        if self == Kind::Cpu {
            to.cpu_core_count = cores;
            to.cpu_usage = NA;
        }
    }
}

/// Une sonde de métriques : crée / arrête / recrée sa `Probe` selon la config.
pub struct MetricProbe {
    kind: Kind,
    probe: Option<Probe>,
}

impl MetricProbe {
    pub fn new(kind: Kind) -> Self {
        Self { kind, probe: None }
    }

    pub fn restart_for_config(&mut self, old: &Config, new: &Config) {
        if self.kind.config_changed(old, new)
            && let Some(mut p) = self.probe.take()
        {
            p.stop(); // recréée au prochain `supervise` avec la nouvelle config
        }
    }

    pub fn supervise(&mut self, cfg: &Config, shared: &Arc<Shared>, snap: &mut Snapshot) {
        let k = self.kind;
        if !k.enabled(cfg) {
            if let Some(mut p) = self.probe.take() {
                p.stop();
            }
            k.clear(snap);
            return;
        }
        let p = self.probe.get_or_insert_with(|| Probe::new(k.spec(cfg), k.factory(cfg)));
        match p.supervise(shared) {
            Some(data) => k.copy(&data, snap),
            None => k.clear(snap),
        }
    }

    pub fn debug_line(&self) -> String {
        self.probe.as_ref().map_or_else(|| format!("{:?}: désactivée", self.kind), Probe::debug_line)
    }

    pub fn shutdown(&mut self, deadline: Instant) {
        if let Some(p) = self.probe.as_mut() {
            p.shutdown(deadline);
        }
    }
}

// ---------------------------------------------------------------------------
// Adaptateurs de sources
// ---------------------------------------------------------------------------

struct GpuSource {
    g: gpu::Gpu,
    vram: bool,
}

impl Source for GpuSource {
    fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        self.g.sample(s, self.vram)
    }
}

struct NetSource {
    t: network::Throughput,
    dest: Option<Ipv4Addr>,
}

impl Source for NetSource {
    fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        self.t.sample(s, self.dest)
    }
}

impl Source for cpu::Cpu {
    fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        cpu::Cpu::sample(self, s)
    }
}

impl Source for sensors::Sensors {
    fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        // NaN = aucun outil de capteurs détecté : ce n'est pas une panne.
        s.cpu_temp_c = self.cpu_temp();
        Ok(())
    }
}

impl Source for audio::Audio {
    fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        audio::Audio::sample(self, s)
    }
}
