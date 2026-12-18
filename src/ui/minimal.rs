//! Mode Discret : 1 ou 2 lignes compactes.
//!   FPS 144  AVG 141  6.9ms  GPU 65°C
//!   1% 98  CPU 23%  GPU 87%

use super::{View, fmt};
use crate::render::Painter;
use crate::render::canvas::Canvas;

pub fn draw(cv: Option<&mut Canvas>, v: &View) -> (i32, i32) {
    match cv {
        None => layout(&mut Painter::new(None), v),
        Some(c) => {
            let (w, h) = (c.w, c.h);
            let mut p = Painter::new(Some(c));
            v.background(&mut p, w, h);
            layout(&mut p, v);
            (w, h)
        }
    }
}

fn layout(p: &mut Painter, v: &View) -> (i32, i32) {
    let a = &v.fonts.normal;
    let t = v.theme;
    let m = &v.cfg.metrics;
    let pad_x = v.px(8.0);
    let pad_y = v.px(4.0);
    let gap = a.adv.round() as i32 * 2;

    // Ligne 1
    let mut x = pad_x;
    let mut y = pad_y;
    let fps_ok = v.fps_available() && v.fps.valid;
    if v.cfg.fps.enabled {
        x = p.text(a, x, y, "FPS ", t.label);
        x = p.text(a, x, y, &if fps_ok { fmt::int(v.fps.fps_now) } else { fmt::int(f32::NAN) }, t.accent) + gap;
        x = p.text(a, x, y, "AVG ", t.label);
        x = p.text(a, x, y, &if fps_ok { fmt::int(v.fps.avg) } else { fmt::int(f32::NAN) }, t.text) + gap;
        x = p.text(a, x, y, &if fps_ok { fmt::ms(v.fps.frametime_ms) } else { fmt::ms(f32::NAN) }, t.text) + gap;
    }
    if m.gpu {
        x = p.text(a, x, y, "GPU ", t.label);
        p.text(a, x, y, &fmt::temp(v.snap.gpu_temp_c), v.temp_color(v.snap.gpu_temp_c));
    }

    // Ligne 2
    let line2 = v.cfg.fps.enabled || m.cpu || m.gpu;
    if line2 {
        x = pad_x;
        y += a.line_h;
        if v.cfg.fps.enabled {
            x = p.text(a, x, y, "1% ", t.label);
            x = p.text(a, x, y, &if fps_ok { fmt::int(v.fps.low1) } else { fmt::int(f32::NAN) }, t.text) + gap;
        }
        if m.cpu {
            x = p.text(a, x, y, "CPU ", t.label);
            x = p.text(a, x, y, &fmt::pct(v.snap.cpu_usage), t.text) + gap;
        }
        if m.gpu {
            x = p.text(a, x, y, "GPU ", t.label);
            p.text(a, x, y, &fmt::pct(v.snap.gpu_usage), t.text);
        }
    }

    (p.max_x + pad_x, p.max_y + pad_y)
}
