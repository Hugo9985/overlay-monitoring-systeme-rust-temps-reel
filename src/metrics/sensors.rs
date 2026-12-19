//! Température CPU via des outils tiers déjà installés (aucun pilote embarqué) :
//!
//! - **HWiNFO** (mémoire partagée `Global\HWiNFO_SENS_SM2`, option "Shared Memory
//!   Support" à cocher dans HWiNFO).
//! - **LibreHardwareMonitor** (serveur web intégré, Options → Remote Web Server,
//!   port 8085 par défaut) : requête HTTP locale sur `/data.json`.
//!
//! Pourquoi pas de lecture directe ? Les capteurs CPU (MSR / SMU) ne sont
//! accessibles qu'en mode noyau. Le pilote historique WinRing0 est désormais
//! bloqué par Microsoft Defender (pilote vulnérable) et embarquer un driver
//! kernel dans un overlay de jeu pose des problèmes d'anti-cheat. On délègue
//! donc à un outil qui le fait déjà proprement.

use crate::config::SensorProvider;
use crate::parse::lhm_find_temp;
use crate::shared::NA;
use crate::util::wide;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Memory::*;
use windows::core::PCWSTR;

/// Taille maximale lue depuis LibreHardwareMonitor (`data.json` fait ~100-500 Ko).
const LHM_MAX_BYTES: u64 = 4 * 1024 * 1024;

const AUTO_LABELS: [&str; 6] =
    ["CPU Package", "CPU (Tctl/Tdie)", "Core (Tctl/Tdie)", "CPU Die (average)", "Core Max", "CPU"];

pub struct Sensors {
    provider: SensorProvider,
    label: String,
    lhm_port: u16,
    hwinfo: Option<HwInfo>,
    lhm_buf: Vec<u8>,
    lhm_ok: bool,
    next_probe: Instant,
}

impl Sensors {
    pub fn new(provider: SensorProvider, label: &str, lhm_port: u16) -> Self {
        Self {
            provider,
            label: label.trim().to_owned(),
            lhm_port,
            hwinfo: None,
            lhm_buf: Vec::new(),
            lhm_ok: false,
            next_probe: Instant::now(),
        }
    }

    /// Température CPU en °C, ou NaN.
    pub fn cpu_temp(&mut self) -> f32 {
        let now = Instant::now();
        let use_hw = matches!(self.provider, SensorProvider::Auto | SensorProvider::Hwinfo);
        let use_lhm = matches!(self.provider, SensorProvider::Auto | SensorProvider::Lhm);

        if use_hw {
            if self.hwinfo.is_none() && now >= self.next_probe {
                self.hwinfo = HwInfo::open();
                if self.hwinfo.is_some() {
                    crate::log_info!("Capteurs: HWiNFO détecté (mémoire partagée)");
                }
            }
            if let Some(hw) = self.hwinfo.as_mut() {
                match hw.cpu_temp(&self.label) {
                    Some(t) => return t,
                    None if !hw.alive() => self.hwinfo = None,
                    None => {}
                }
            }
        }

        if use_lhm && (self.lhm_ok || now >= self.next_probe) {
            match self.lhm_temp() {
                Some(t) => {
                    if !self.lhm_ok {
                        crate::log_info!("Capteurs: LibreHardwareMonitor détecté (port {})", self.lhm_port);
                    }
                    self.lhm_ok = true;
                    return t;
                }
                None => self.lhm_ok = false,
            }
        }

        if now >= self.next_probe {
            // Rien trouvé : on ne re-sonde que toutes les 10 s (coût quasi nul).
            self.next_probe = now + Duration::from_secs(10);
        }
        NA
    }

    fn lhm_temp(&mut self) -> Option<f32> {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.lhm_port));
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(150)).ok()?;
        s.set_read_timeout(Some(Duration::from_millis(400))).ok()?;
        s.write_all(b"GET /data.json HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n").ok()?;
        self.lhm_buf.clear();
        // Borne la réponse (un serveur défaillant ne doit pas faire grossir la RAM).
        s.take(LHM_MAX_BYTES).read_to_end(&mut self.lhm_buf).ok()?;
        let body = &self.lhm_buf[..];
        if !self.label.is_empty() {
            return lhm_find_temp(body, self.label.as_bytes());
        }
        AUTO_LABELS.iter().find_map(|l| lhm_find_temp(body, l.as_bytes()))
    }
}

// ---------------------------------------------------------------------------
// HWiNFO shared memory
// ---------------------------------------------------------------------------

const HWINFO_SIG_ALIVE: u32 = 0x5369_5748; // "HWiS"
const READING_TEMP: u32 = 1;
// Offsets dans HWiNFO_SENSORS_SHARED_MEM2 (struct packée)
const H_OFF_READING_SECTION: usize = 32;
const H_SIZE_READING_ELEM: usize = 36;
const H_NUM_READINGS: usize = 40;
// Offsets dans HWiNFO_SENSORS_READING_ELEMENT
const R_LABEL_ORIG: usize = 12;
const R_LABEL_USER: usize = 140;
const R_VALUE: usize = 284;
const LABEL_LEN: usize = 128;

struct HwInfo {
    map: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    size: usize,
    cached: Option<usize>, // offset de la lecture retenue
    rescan_at: Instant,
}

impl HwInfo {
    fn open() -> Option<Self> {
        let name = wide(r"Global\HWiNFO_SENS_SM2");
        unsafe {
            let map = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(name.as_ptr())).ok()?;
            let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
            if view.Value.is_null() {
                let _ = CloseHandle(map);
                return None;
            }
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let size = if VirtualQuery(Some(view.Value), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) != 0 {
                mbi.RegionSize
            } else {
                0
            };
            let hw = Self { map, view, size, cached: None, rescan_at: Instant::now() };
            hw.alive().then_some(hw)
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.view.Value as *const u8, self.size) }
    }

    fn u32_at(&self, off: usize) -> Option<u32> {
        let b = self.bytes().get(off..off + 4)?;
        Some(u32::from_le_bytes(b.try_into().ok()?))
    }

    fn alive(&self) -> bool {
        self.size >= 44 && self.u32_at(0) == Some(HWINFO_SIG_ALIVE)
    }

    fn cpu_temp(&mut self, label: &str) -> Option<f32> {
        if !self.alive() {
            return None;
        }
        let now = Instant::now();
        if self.cached.is_none() || now >= self.rescan_at {
            self.cached = self.scan(label);
            self.rescan_at = now + Duration::from_secs(30);
        }
        let off = self.cached?.checked_add(R_VALUE)?;
        let b = self.bytes().get(off..off.checked_add(8)?)?;
        let v = f64::from_le_bytes(b.try_into().ok()?) as f32;
        (v > 0.0 && v < 150.0).then_some(v)
    }

    fn scan(&self, label: &str) -> Option<usize> {
        let base = self.u32_at(H_OFF_READING_SECTION)? as usize;
        let elem = self.u32_at(H_SIZE_READING_ELEM)? as usize;
        let count = self.u32_at(H_NUM_READINGS)? as usize;
        if elem < R_VALUE + 8 {
            return None;
        }
        let labels: Vec<&str> = if label.is_empty() { AUTO_LABELS.to_vec() } else { vec![label] };
        for want in labels {
            for i in 0..count {
                // Arithmétique vérifiée : l'en-tête vient d'un autre processus.
                let Some(off) = i.checked_mul(elem).and_then(|o| o.checked_add(base)) else { break };
                if off.checked_add(elem).is_none_or(|end| end > self.size) {
                    break;
                }
                if self.u32_at(off) != Some(READING_TEMP) {
                    continue;
                }
                let b = self.bytes();
                let orig = cstr(&b[off + R_LABEL_ORIG..off + R_LABEL_ORIG + LABEL_LEN]);
                let user = cstr(&b[off + R_LABEL_USER..off + R_LABEL_USER + LABEL_LEN]);
                if orig.eq_ignore_ascii_case(want.as_bytes()) || user.eq_ignore_ascii_case(want.as_bytes()) {
                    return Some(off);
                }
            }
        }
        None
    }
}

fn cstr(b: &[u8]) -> &[u8] {
    &b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]
}

impl Drop for HwInfo {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.map);
        }
    }
}

unsafe impl Send for HwInfo {}
