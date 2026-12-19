//! Formatage numérique sur la pile (heapless) : zéro allocation par frame.

use core::fmt::Write;

pub type S = heapless::String<32>;

pub const NONE: &str = "--";

pub fn int(v: f32) -> S {
    let mut s = S::new();
    if v.is_finite() {
        let _ = write!(s, "{:.0}", v);
    } else {
        let _ = s.push_str(NONE);
    }
    s
}

pub fn dec1(v: f32) -> S {
    let mut s = S::new();
    if v.is_finite() {
        let _ = write!(s, "{:.1}", v);
    } else {
        let _ = s.push_str(NONE);
    }
    s
}

pub fn with_unit(v: S, unit: &str) -> S {
    let mut s = v;
    if s.as_str() != NONE {
        let _ = s.push_str(unit);
    }
    s
}

pub fn pct(v: f32) -> S {
    with_unit(int(v), "%")
}

pub fn temp(v: f32) -> S {
    with_unit(int(v), "°C")
}

pub fn ms(v: f32) -> S {
    with_unit(dec1(v), "ms")
}

/// Fréquence en GHz (CPU) : 4.62GHz
pub fn ghz(mhz: f32) -> S {
    let mut s = S::new();
    if mhz.is_finite() && mhz > 0.0 {
        let _ = write!(s, "{:.2}GHz", mhz / 1000.0);
    } else {
        let _ = s.push_str(NONE);
    }
    s
}

pub fn mhz(v: f32) -> S {
    with_unit(int(v), "MHz")
}

/// "6.1/12.0G"
pub fn used_total(used: f32, total: f32) -> S {
    let mut s = S::new();
    if used.is_finite() && total.is_finite() && total > 0.0 {
        let _ = write!(s, "{:.1}/{:.1}G", used, total);
    } else {
        let _ = s.push_str(NONE);
    }
    s
}

/// Débit compact : 850K / 1.2M / 12M (octets par seconde)
pub fn rate(bps: f32) -> S {
    let mut s = S::new();
    if !bps.is_finite() {
        let _ = s.push_str(NONE);
    } else if bps < 1_000_000.0 {
        let _ = write!(s, "{:.0}K", bps / 1000.0);
    } else if bps < 10_000_000.0 {
        let _ = write!(s, "{:.1}M", bps / 1_000_000.0);
    } else if bps < 1_000_000_000.0 {
        let _ = write!(s, "{:.0}M", bps / 1_000_000.0);
    } else {
        // ≥ 1 Go/s (10 GbE) : reste sur 4 caractères comme les autres cas.
        let _ = write!(s, "{:.1}G", bps / 1_000_000_000.0);
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(int(143.6).as_str(), "144");
        assert_eq!(int(f32::NAN).as_str(), "--");
        assert_eq!(temp(65.2).as_str(), "65°C");
        assert_eq!(temp(f32::NAN).as_str(), "--");
        assert_eq!(ms(6.94).as_str(), "6.9ms");
        assert_eq!(ghz(4620.0).as_str(), "4.62GHz");
        assert_eq!(used_total(6.06, 12.0).as_str(), "6.1/12.0G");
        assert_eq!(rate(850_000.0).as_str(), "850K");
        assert_eq!(rate(1_234_000.0).as_str(), "1.2M");
        assert_eq!(rate(55_000_000.0).as_str(), "55M");
        assert_eq!(rate(1_250_000_000.0).as_str(), "1.2G");
        assert_eq!(rate(f32::INFINITY).as_str(), "--");
    }
}
