//! Audio (optionnel) : période du moteur audio partagé du périphérique de
//! sortie par défaut (WASAPI `GetDevicePeriod`) et fréquence d'échantillonnage.
//! C'est la granularité du buffer du mixeur Windows (souvent 10 ms) : utile pour
//! diagnostiquer une latence audio, sans aucun impact sur le flux audio.

use crate::shared::{NA, Snapshot};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

pub struct Audio {
    enumerator: IMMDeviceEnumerator,
}

unsafe impl Send for Audio {}

impl Audio {
    /// Doit être créé sur le thread qui l'utilise (sa sonde : COM en MTA).
    pub fn new() -> Option<Self> {
        let enumerator = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?
        };
        Some(Self { enumerator })
    }

    pub fn sample(&mut self, s: &mut Snapshot) -> Result<(), &'static str> {
        s.audio_period_ms = NA;
        s.audio_rate_khz = NA;
        unsafe {
            // Aucun périphérique de sortie (casque débranché) : pas une panne.
            let Ok(dev) = self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else { return Ok(()) };
            let Ok(client) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
                return Err("IMMDevice::Activate a échoué");
            };
            let (mut def, mut min) = (0i64, 0i64);
            if client.GetDevicePeriod(Some(&mut def), Some(&mut min)).is_ok() {
                s.audio_period_ms = def as f32 / 10_000.0; // unités de 100 ns
            }
            if let Ok(fmt) = client.GetMixFormat() {
                s.audio_rate_khz = (*fmt).nSamplesPerSec as f32 / 1000.0;
                CoTaskMemFree(Some(fmt as *const _));
            }
        }
        Ok(())
    }
}
