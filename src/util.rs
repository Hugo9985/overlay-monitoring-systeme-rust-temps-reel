//! Petits utilitaires Win32 / chaînes.

/// Chaîne UTF-16 terminée par un nul (à n'utiliser qu'à l'initialisation).
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Longueur d'une chaîne UTF-16 terminée par nul.
///
/// # Safety
/// `p` doit pointer vers une chaîne terminée par nul valide.
pub unsafe fn wcslen(p: *const u16) -> usize {
    let mut n = 0;
    unsafe {
        while *p.add(n) != 0 {
            n += 1;
        }
    }
    n
}

/// Recherche ASCII insensible à la casse de `needle` dans un texte UTF-16.
pub fn find_ascii_ci(hay: &[u16], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| {
        needle.iter().enumerate().all(|(j, &b)| {
            let c = hay[i + j];
            c < 128 && (c as u8).eq_ignore_ascii_case(&b)
        })
    })
}

/// Parse un entier décimal ASCII au début d'un slice UTF-16.
pub fn parse_u32_utf16(s: &[u16]) -> Option<u32> {
    let mut v: u32 = 0;
    let mut any = false;
    for &c in s {
        if (b'0' as u16..=b'9' as u16).contains(&c) {
            v = v.checked_mul(10)?.checked_add((c - b'0' as u16) as u32)?;
            any = true;
        } else {
            break;
        }
    }
    any.then_some(v)
}

/// `Instant::now() - d` sans panique : juste après le démarrage de Windows
/// (lancement automatique), l'horloge monotone peut être inférieure à `d`.
pub fn instant_ago(d: std::time::Duration) -> std::time::Instant {
    let now = std::time::Instant::now();
    now.checked_sub(d).unwrap_or(now)
}

pub fn qpc_now() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut v);
    }
    v
}

pub fn qpc_freq() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut v);
    }
    v.max(1)
}
