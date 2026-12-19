//! CPU : charge globale et par cœur, fréquence effective. Aucun droit requis.
//!
//! - Charge : `% Processor Utility` (même source que le Gestionnaire des tâches
//!   sous Windows 10/11, tient compte du turbo ; borné à 100 %).
//! - Fréquence : `Processor Frequency` (fréquence de base, MHz) ×
//!   `% Processor Performance` / 100 = fréquence effective moyenne.

use super::pdh::{self, ArrayBuf, Counter, Query};
use crate::shared::{MAX_CORES, NA, Snapshot};
use crate::util::parse_u32_utf16;

pub struct Cpu {
    q: Query,
    total: Option<Counter>,
    perf: Option<Counter>,
    base_freq: Option<Counter>,
    cores: Option<Counter>,
    buf: ArrayBuf,
}

impl Cpu {
    pub fn new(per_core: bool) -> Option<Self> {
        let q = Query::new()?;
        let mut total = q.add(r"\Processor Information(_Total)\% Processor Utility");
        if total.is_none() {
            // Repli pour d'anciennes builds : % Processor Time
            total = q.add(r"\Processor Information(_Total)\% Processor Time");
        }
        let perf = q.add(r"\Processor Information(_Total)\% Processor Performance");
        let base_freq = q.add(r"\Processor Information(_Total)\Processor Frequency");
        let cores = if per_core { q.add(r"\Processor Information(*)\% Processor Utility") } else { None };
        q.collect(); // 1re mesure : les compteurs de taux en ont besoin de deux
        Some(Self { q, total, perf, base_freq, cores, buf: ArrayBuf::default() })
    }

    /// `Err` si PDH ne répond plus : la sonde ne publie pas (pas de valeur
    /// figée) et recrée la requête si l'erreur persiste.
    pub fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        if !self.q.collect() {
            return Err("PdhCollectQueryData a échoué");
        }
        let total = self.total.map(pdh::value);
        s.cpu_usage = total.flatten().map_or(NA, |v| v.clamp(0.0, 100.0) as f32);

        s.cpu_freq_mhz = match (self.base_freq.and_then(pdh::value), self.perf.and_then(pdh::value)) {
            (Some(base), Some(perf)) if base > 0.0 => (base * perf / 100.0) as f32,
            (Some(base), None) if base > 0.0 => base as f32,
            _ => NA,
        };

        if let Some(c) = self.cores {
            let mut count = 0usize;
            let cores = &mut s.cpu_cores;
            self.buf.read(c, |name, v| {
                // Instances "groupe,cœur" ; on ignore "_Total" et "0,_Total".
                if name.contains(&(b'_' as u16)) {
                    return;
                }
                let Some(comma) = name.iter().position(|&ch| ch == b',' as u16) else { return };
                let (Some(group), Some(idx)) = (parse_u32_utf16(name), parse_u32_utf16(&name[comma + 1..])) else {
                    return;
                };
                let i = (group as usize) * 64 + idx as usize;
                if i < MAX_CORES {
                    cores[i] = v.clamp(0.0, 100.0) as f32;
                    count = count.max(i + 1);
                }
            });
            s.cpu_core_count = count as u8;
        } else {
            s.cpu_core_count = 0;
        }
        // Compteur présent mais valeur invalide : PDH a perdu l'instance.
        if total == Some(None) { Err("compteur de charge CPU invalide") } else { Ok(()) }
    }
}
