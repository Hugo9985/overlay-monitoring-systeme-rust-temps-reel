//! Mode Barre : bandeau fin sur toute la largeur de l'écran, en haut ou en bas.
//!   FPS 144 AVG 141 1% 92 6.9ms │ CPU 23% 4.62GHz 61°C │ GPU 87% 65°C 1950MHz │ VRAM 6.1/12.0G │ RAM ... │ 12ms ↓1.2M ↑85K

use super::{View, fmt};
use crate::render::Painter;
use crate::render::canvas::Canvas;

pub fn draw(cv: Option<&mut Canvas>, v: &View) -> (i32, i32) {
    let pad_y = v.px(3.0);
    let h = v.fonts.normal.line_h + 2 * pad_y;
    match cv {
        None => (v.bar_width, h),
        Some(c) => {
            let (w, h) = (c.w, c.h);
            // 1re passe : mesure du contenu pour le centrer.
            let content_w = line(&mut Painter::new(None), v, 0, pad_y);
            let x0 = ((w - content_w) / 2).max(v.px(8.0));
            let mut p = Painter::new(Some(c));
            v.background(&mut p, w, h);
            line(&mut p, v, x0, pad_y);
            (w, h)
        }
    }
}

fn line(p: &mut Painter, v: &View, x0: i32, y: i32) -> i32 {
    let a = &v.fonts.normal;
    let t = v.theme;
    let m = &v.cfg.metrics;
    let snap = v.snap;
    let sp = a.adv.round() as i32;
    let mut x = x0;
    let mut first = true;

    let mut sep = |p: &mut Painter, x: &mut i32| {
        if !first {
            *x = p.text(a, *x + sp, y, "│", t.label.with_alpha(120)) + sp;
        }
        first = false;
    };
    let lv = |p: &mut Painter, x: i32, label: &str, value: &str, color| -> i32 {
        let x = p.text(a, x, y, label, t.label);
        p.text(a, x, y, value, color) + sp
    };

    if v.cfg.fps.enabled {
        sep(p, &mut x);
        if v.fps_available() && v.fps.valid {
            x = lv(p, x, "FPS ", &fmt::int(v.fps.fps_now), t.accent);
            x = lv(p, x, "AVG ", &fmt::int(v.fps.avg), t.text);
            x = lv(p, x, "1% ", &fmt::int(v.fps.low1), t.text);
            x = lv(p, x, "", &fmt::ms(v.fps.frametime_ms), t.text) - sp;
        } else {
            x = p.text(a, x, y, v.fps_reason().unwrap_or("FPS --"), t.warn);
        }
    }
    if m.cpu {
        sep(p, &mut x);
        x = lv(p, x, "CPU ", &fmt::pct(snap.cpu_usage), t.text);
        x = lv(p, x, "", &fmt::ghz(snap.cpu_freq_mhz), t.label);
        if m.cpu_temp {
            x = lv(p, x, "", &fmt::temp(snap.cpu_temp_c), v.temp_color(snap.cpu_temp_c));
        }
        x -= sp;
    }
    if m.gpu {
        sep(p, &mut x);
        x = lv(p, x, "GPU ", &fmt::pct(snap.gpu_usage), t.text);
        x = lv(p, x, "", &fmt::temp(snap.gpu_temp_c), v.temp_color(snap.gpu_temp_c));
        x = lv(p, x, "", &fmt::mhz(snap.gpu_clock_mhz), t.label) - sp;
    }
    if m.vram {
        sep(p, &mut x);
        x = lv(p, x, "VRAM ", &fmt::used_total(snap.vram_used_gb, snap.vram_total_gb), t.text) - sp;
    }
    if m.ram {
        sep(p, &mut x);
        x = lv(p, x, "RAM ", &fmt::used_total(snap.ram_used_gb, snap.ram_total_gb), t.text) - sp;
    }
    if m.network {
        sep(p, &mut x);
        x = lv(p, x, "PING ", &fmt::with_unit(fmt::int(v.ping_ms), "ms"), t.text);
        x = lv(p, x, "↓", &fmt::rate(snap.net_down_bps), t.text);
        x = lv(p, x, "↑", &fmt::rate(snap.net_up_bps), t.text) - sp;
    }
    if m.audio {
        sep(p, &mut x);
        x = lv(p, x, "AUD ", &fmt::ms(snap.audio_period_ms), t.text) - sp;
    }
    x - x0
}
