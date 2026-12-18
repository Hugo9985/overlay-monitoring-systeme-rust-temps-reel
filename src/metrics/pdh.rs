//! Enveloppe minimale autour de PDH (Performance Data Helper).
//!
//! On utilise `PdhAddEnglishCounterW` : les chemins de compteurs sont localisés
//! (un Windows en français nomme "Processor Information" "Informations sur le
//! processeur"), la variante "English" fonctionne quelle que soit la langue.

use crate::util::wide;
use windows::Win32::System::Performance::*;

const PDH_MORE_DATA: u32 = 0x8000_07D2;
const PDH_CSTATUS_VALID_DATA: u32 = 0;
const PDH_CSTATUS_NEW_DATA: u32 = 1;
/// Double, sans plafonnement à 100 (on borne nous-mêmes) : FMT.
const FMT: PDH_FMT = PDH_FMT(0x0200 | 0x8000);

pub struct Query {
    h: PDH_HQUERY,
}

// Les handles PDH sont utilisés depuis un seul thread (le collecteur).
unsafe impl Send for Query {}

pub type Counter = PDH_HCOUNTER;

impl Query {
    pub fn new() -> Option<Self> {
        let mut h = PDH_HQUERY::default();
        let st = unsafe { PdhOpenQueryW(None, 0, &mut h) };
        (st == 0).then_some(Self { h })
    }

    pub fn add(&self, path: &str) -> Option<Counter> {
        let w = wide(path);
        let mut c = PDH_HCOUNTER::default();
        let st = unsafe { PdhAddEnglishCounterW(self.h, windows::core::PCWSTR(w.as_ptr()), 0, &mut c) };
        if st == 0 {
            Some(c)
        } else {
            crate::log_warn!("PDH: compteur indisponible {path} (0x{st:08X})");
            None
        }
    }

    pub fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.h) == 0 }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.h);
        }
    }
}

pub fn value(c: Counter) -> Option<f64> {
    let mut v = PDH_FMT_COUNTERVALUE::default();
    let st = unsafe { PdhGetFormattedCounterValue(c, FMT, None, &mut v) };
    if st == 0 && (v.CStatus == PDH_CSTATUS_VALID_DATA || v.CStatus == PDH_CSTATUS_NEW_DATA) {
        Some(unsafe { v.Anonymous.doubleValue })
    } else {
        None
    }
}

/// Buffer réutilisable pour les compteurs à joker `(*)`.
/// Il ne grossit que si le nombre d'instances augmente (rare), puis reste stable.
#[derive(Default)]
pub struct ArrayBuf {
    buf: Vec<u64>, // u64 pour l'alignement des PDH_FMT_COUNTERVALUE_ITEM_W
}

impl ArrayBuf {
    /// Appelle `f(nom_instance, valeur)` pour chaque instance valide.
    pub fn read(&mut self, c: Counter, mut f: impl FnMut(&[u16], f64)) {
        for _ in 0..3 {
            let mut size = (self.buf.len() * 8) as u32;
            let mut count = 0u32;
            let ptr = if self.buf.is_empty() {
                None
            } else {
                Some(self.buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W)
            };
            let st = unsafe { PdhGetFormattedCounterArrayW(c, FMT, &mut size, &mut count, ptr) };
            if st == PDH_MORE_DATA || (st == 0 && ptr.is_none() && size > 0) {
                self.buf.resize((size as usize).div_ceil(8) + 64, 0);
                continue;
            }
            if st != 0 {
                return;
            }
            let items = unsafe {
                std::slice::from_raw_parts(self.buf.as_ptr() as *const PDH_FMT_COUNTERVALUE_ITEM_W, count as usize)
            };
            for it in items {
                let ok = it.FmtValue.CStatus == PDH_CSTATUS_VALID_DATA || it.FmtValue.CStatus == PDH_CSTATUS_NEW_DATA;
                if !ok || it.szName.is_null() {
                    continue;
                }
                let name = unsafe {
                    let p = it.szName.0;
                    std::slice::from_raw_parts(p, crate::util::wcslen(p))
                };
                f(name, unsafe { it.FmtValue.Anonymous.doubleValue });
            }
            return;
        }
    }
}
