//! RAM physique via `GlobalMemoryStatusEx` (aucun droit requis, coût ~1 µs).

use crate::shared::{NA, Snapshot};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const GB: f64 = 1024.0 * 1024.0 * 1024.0;

pub fn sample(s: &mut Snapshot) {
    let mut st = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut st) }.is_ok() {
        s.ram_total_gb = (st.ullTotalPhys as f64 / GB) as f32;
        s.ram_used_gb = ((st.ullTotalPhys - st.ullAvailPhys) as f64 / GB) as f32;
    } else {
        s.ram_total_gb = NA;
        s.ram_used_gb = NA;
    }
}
