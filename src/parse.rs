//! Parsing pur (indépendant de Win32, testable sur toute plateforme) :
//! raccourcis clavier, couleurs, JSON de LibreHardwareMonitor.

// ---------------------------------------------------------------------------
// Raccourcis : "Ctrl+Shift+F9" -> (modificateurs RegisterHotKey, virtual-key)
// ---------------------------------------------------------------------------

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: u32,
    pub vk: u32,
}

pub fn parse_hotkey(s: &str) -> Result<Option<Hotkey>, String> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let mut mods = 0;
    let mut vk = None;
    for part in s.split('+').map(str::trim) {
        let up = part.to_ascii_uppercase();
        match up.as_str() {
            "CTRL" | "CONTROL" => mods |= MOD_CONTROL,
            "SHIFT" | "MAJ" => mods |= MOD_SHIFT,
            "ALT" => mods |= MOD_ALT,
            "WIN" | "SUPER" => mods |= MOD_WIN,
            key => {
                if vk.is_some() {
                    return Err(format!("raccourci « {s} » : plusieurs touches principales"));
                }
                vk = Some(key_code(key).ok_or_else(|| format!("raccourci « {s} » : touche inconnue « {part} »"))?);
            }
        }
    }
    let vk = vk.ok_or_else(|| format!("raccourci « {s} » : touche principale manquante"))?;
    Ok(Some(Hotkey { mods, vk }))
}

fn key_code(k: &str) -> Option<u32> {
    if let Some(n) = k.strip_prefix('F').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x70 + n - 1);
    }
    if let Some(n) = k.strip_prefix("NUMPAD").and_then(|n| n.parse::<u32>().ok()) {
        return (n <= 9).then_some(0x60 + n);
    }
    if k.len() == 1 {
        let c = k.as_bytes()[0];
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            return Some(c as u32);
        }
    }
    Some(match k {
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" | "SUPPR" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDN" => 0x22,
        "PAUSE" => 0x13,
        "SCROLLLOCK" => 0x91,
        "SPACE" => 0x20,
        "UP" => 0x26,
        "DOWN" => 0x28,
        "LEFT" => 0x25,
        "RIGHT" => 0x27,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Couleurs : "#RRGGBB" / "#RRGGBBAA" / "RRGGBB"
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    pub fn with_alpha(self, a: u8) -> Self {
        Self { a, ..self }
    }
}

pub fn parse_color(s: &str, fallback: Rgba) -> Rgba {
    let h = s.trim().trim_start_matches('#');
    let byte = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
    match h.len() {
        6 => (|| Some(Rgba::new(byte(0)?, byte(2)?, byte(4)?, 255)))(),
        8 => (|| Some(Rgba::new(byte(0)?, byte(2)?, byte(4)?, byte(6)?)))(),
        _ => None,
    }
    .unwrap_or(fallback)
}

// ---------------------------------------------------------------------------
// LibreHardwareMonitor /data.json
// ---------------------------------------------------------------------------

/// Cherche `"<label>"` suivi (dans le même objet JSON) d'un SensorId de type
/// température et d'une valeur. Les valeurs LHM sont localisées : "52,0 °C".
pub fn lhm_find_temp(body: &[u8], label: &[u8]) -> Option<f32> {
    let mut pat = Vec::with_capacity(label.len() + 2);
    pat.push(b'"');
    pat.extend_from_slice(label);
    pat.push(b'"');
    let mut from = 0;
    while let Some(pos) = find(&body[from..], &pat) {
        let start = from + pos + pat.len();
        let end = (start + 512).min(body.len());
        let obj = &body[start..end];
        let obj = &obj[..find(obj, b"\"Children\"").unwrap_or(obj.len())];
        if find(obj, b"/temperature/").is_some()
            && let Some(v) = find(obj, b"\"Value\"")
            && let Some(q) = obj[v + 7..].iter().position(|&c| c == b'"')
            && let Some(t) = parse_num(&obj[v + 7 + q + 1..])
        {
            return Some(t);
        }
        from = start;
    }
    None
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

fn parse_num(s: &[u8]) -> Option<f32> {
    let mut buf = [0u8; 16];
    let mut n = 0;
    for &c in s.iter().take(16) {
        buf[n] = match c {
            b'0'..=b'9' | b'-' => c,
            b',' | b'.' => b'.',
            _ => break,
        };
        n += 1;
    }
    std::str::from_utf8(&buf[..n]).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys() {
        assert_eq!(parse_hotkey("Ctrl+Shift+F9").unwrap(), Some(Hotkey { mods: MOD_CONTROL | MOD_SHIFT, vk: 0x78 }));
        assert_eq!(parse_hotkey(" alt + o ").unwrap(), Some(Hotkey { mods: MOD_ALT, vk: b'O' as u32 }));
        assert_eq!(parse_hotkey("Win+Numpad5").unwrap(), Some(Hotkey { mods: MOD_WIN, vk: 0x65 }));
        assert_eq!(parse_hotkey("").unwrap(), None);
        assert!(parse_hotkey("Ctrl+Shift").is_err());
        assert!(parse_hotkey("Ctrl+F99").is_err());
        assert!(parse_hotkey("Ctrl+A+B").is_err());
    }

    #[test]
    fn colors() {
        let fb = Rgba::new(1, 2, 3, 4);
        assert_eq!(parse_color("#4FC3F7", fb), Rgba::new(0x4F, 0xC3, 0xF7, 255));
        assert_eq!(parse_color("ff000080", fb), Rgba::new(255, 0, 0, 0x80));
        assert_eq!(parse_color("nope", fb), fb);
        assert_eq!(parse_color("#12345", fb), fb);
    }

    #[test]
    fn lhm_parsing() {
        let json = r#"{"Text":"Powers","Children":[{"id":7,"Text":"CPU Package","Min":"10,0 W","Value":"35,2 W","Max":"80 W","SensorId":"/amdcpu/0/power/0","Type":"Power","Children":[]}]},{"Text":"Temperatures","Children":[{"id":9,"Text":"CPU Package","Min":"40,0 °C","Value":"61,5 °C","Max":"80,0 °C","SensorId":"/intelcpu/0/temperature/6","Type":"Temperature","Children":[]}]}"#;
        assert_eq!(lhm_find_temp(json.as_bytes(), b"CPU Package"), Some(61.5));
        assert_eq!(lhm_find_temp(json.as_bytes(), b"GPU Core"), None);
    }
}
