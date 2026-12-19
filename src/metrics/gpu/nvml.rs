//! NVIDIA via NVML (`nvml.dll`, installé par le pilote dans System32).
//! Chargement dynamique de 6 fonctions : pas de dépendance de build, pas de
//! crash si la DLL est absente (machines AMD/Intel). Aucun droit admin requis.

use crate::shared::{NA, Snapshot};
use crate::util::wide;
use std::ffi::c_void;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{PCSTR, PCWSTR};

type Device = *mut c_void;
type Ret = i32;
const NVML_SUCCESS: Ret = 0;
const NVML_TEMPERATURE_GPU: u32 = 0;
const NVML_CLOCK_GRAPHICS: u32 = 0;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}

type FnInit = unsafe extern "C" fn() -> Ret;
type FnShutdown = unsafe extern "C" fn() -> Ret;
type FnHandle = unsafe extern "C" fn(u32, *mut Device) -> Ret;
type FnUtil = unsafe extern "C" fn(Device, *mut Utilization) -> Ret;
type FnTemp = unsafe extern "C" fn(Device, u32, *mut u32) -> Ret;
type FnClock = unsafe extern "C" fn(Device, u32, *mut u32) -> Ret;
type FnMem = unsafe extern "C" fn(Device, *mut Memory) -> Ret;

pub struct Nvml {
    lib: HMODULE,
    dev: Device,
    shutdown: FnShutdown,
    util: FnUtil,
    temp: FnTemp,
    clock: FnClock,
    mem: FnMem,
}

unsafe impl Send for Nvml {}

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

impl Nvml {
    pub fn load() -> Option<Self> {
        unsafe {
            let lib = load_dll()?;
            macro_rules! sym {
                ($name:literal, $t:ty) => {{
                    match GetProcAddress(lib, PCSTR(concat!($name, "\0").as_ptr())) {
                        Some(p) => std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(p),
                        None => {
                            let _ = FreeLibrary(lib);
                            return None;
                        }
                    }
                }};
            }
            let init: FnInit = sym!("nvmlInit_v2", FnInit);
            let shutdown: FnShutdown = sym!("nvmlShutdown", FnShutdown);
            let handle: FnHandle = sym!("nvmlDeviceGetHandleByIndex_v2", FnHandle);
            let util: FnUtil = sym!("nvmlDeviceGetUtilizationRates", FnUtil);
            let temp: FnTemp = sym!("nvmlDeviceGetTemperature", FnTemp);
            let clock: FnClock = sym!("nvmlDeviceGetClockInfo", FnClock);
            let mem: FnMem = sym!("nvmlDeviceGetMemoryInfo", FnMem);

            if init() != NVML_SUCCESS {
                let _ = FreeLibrary(lib);
                return None;
            }
            let mut dev: Device = std::ptr::null_mut();
            if handle(0, &mut dev) != NVML_SUCCESS || dev.is_null() {
                shutdown();
                let _ = FreeLibrary(lib);
                return None;
            }
            crate::log_info!("GPU: NVIDIA détecté (NVML)");
            Some(Self { lib, dev, shutdown, util, temp, clock, mem })
        }
    }

    /// Chaque lecture ratée donne NaN (jamais l'ancienne valeur). `Err` si la
    /// charge est illisible : handle perdu après un reset du pilote (TDR) ou
    /// une mise à jour -> la sonde réinitialise NVML.
    pub fn sample(&mut self, s: &mut Snapshot, want_vram: bool) -> Result<(), &'static str> {
        unsafe {
            let mut u = Utilization::default();
            let util_ok = (self.util)(self.dev, &mut u) == NVML_SUCCESS;
            s.gpu_usage = if util_ok { u.gpu.min(100) as f32 } else { NA };
            let mut t = 0u32;
            s.gpu_temp_c =
                if (self.temp)(self.dev, NVML_TEMPERATURE_GPU, &mut t) == NVML_SUCCESS { t as f32 } else { NA };
            let mut c = 0u32;
            s.gpu_clock_mhz =
                if (self.clock)(self.dev, NVML_CLOCK_GRAPHICS, &mut c) == NVML_SUCCESS { c as f32 } else { NA };
            if want_vram {
                let mut m = Memory::default();
                if (self.mem)(self.dev, &mut m) == NVML_SUCCESS {
                    s.vram_used_gb = (m.used as f64 / GB) as f32;
                    s.vram_total_gb = (m.total as f64 / GB) as f32;
                } else {
                    s.vram_used_gb = NA;
                    s.vram_total_gb = NA;
                }
            }
            if util_ok { Ok(()) } else { Err("NVML: lecture de la charge impossible (GPU perdu ?)") }
        }
    }
}

impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
            let _ = FreeLibrary(self.lib);
        }
    }
}

unsafe fn load_dll() -> Option<HMODULE> {
    // 1) System32 uniquement (évite le DLL hijacking via le dossier courant)
    let name = wide("nvml.dll");
    if let Ok(h) = unsafe { LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        return Some(h);
    }
    // 2) Ancien emplacement (pilotes < 2019)
    let pf = std::env::var("ProgramW6432").or_else(|_| std::env::var("ProgramFiles")).ok()?;
    let path = wide(&format!(r"{pf}\NVIDIA Corporation\NVSMI\nvml.dll"));
    unsafe { LoadLibraryExW(PCWSTR(path.as_ptr()), None, Default::default()) }.ok()
}
