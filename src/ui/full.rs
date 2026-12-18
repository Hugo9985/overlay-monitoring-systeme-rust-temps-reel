//! Mode Complet (Pro / Graphs) :
//!
//!   144            AVG  141   1%L   92
//!   FPS            MIN   98   MAX  160
//!   FRAMETIME                    6.9ms
//!   [~~~~~~~~ courbe frametime ~~~~~~~]
//!   CPU  23%          4.62GHz    61°C
//!   [=====                           ]
//!   GPU  87%          1950MHz    65°C
//!   [==========================      ]
//!   VRAM 6.1/12.0G                  51%
//!   RAM  14.2/31.9G                 45%
//!   [~~~ charge CPU / GPU ~~~]
//!   NET  12ms             ↓1.2M ↑85K
//!   AUD  10.0ms              48kHz

use super::{HIST, View, fmt};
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
    let f = v.fonts;
    let (n, s, big) = (&f.normal, &f.small, &f.big);
    let t = v.theme;
    let m = &v.cfg.metrics;
    let snap = v.snap;

    let pad = v.px(8.0);
    let gap = v.px(5.0);
    let bar_h = v.px(3.0).max(2);
    let cw = (n.adv * 27.0).round() as i32; // largeur de contenu fixe
    let left = pad;
    let right = pad + cw;
    let track = t.label.with_alpha(50);
    let mut y = pad;

    // ---- FPS ------------------------------------------------------------
    if v.cfg.fps.enabled {
        let ok = v.fps_available() && v.fps.valid;
        let val = |x: f32| if ok { fmt::int(x) } else { fmt::int(f32::NAN) };

        let end = p.text(big, left, y - v.px(2.0), &val(v.fps.fps_now), t.accent);
        // Libellé "FPS" collé au nombre, aligné sur sa ligne de base.
        p.text(s, end + v.px(3.0), y - v.px(2.0) + big.ascent - s.ascent, "FPS", t.label);
        // Bloc de droite : 2 lignes × 2 colonnes, alignées à droite.
        let col_w = (s.adv * 9.0).round() as i32;
        let c2 = right;
        let c1 = right - col_w - (s.adv * 1.0) as i32;
        let pair = |p: &mut Painter, right_edge: i32, y: i32, label: &str, value: &str| {
            p.text(s, right_edge - col_w, y, label, t.label);
            p.text_right(s, right_edge, y, value, t.text);
        };
        pair(p, c1, y + v.px(1.0), "AVG", &val(v.fps.avg));
        pair(p, c2, y + v.px(1.0), "1%L", &val(v.fps.low1));
        pair(p, c1, y + v.px(1.0) + s.line_h, "MIN", &val(v.fps.min));
        pair(p, c2, y + v.px(1.0) + s.line_h, "MAX", &val(v.fps.max));
        y += big.line_h.max(2 * s.line_h + v.px(2.0));

        if m.frametime_graph {
            y += gap / 2;
            p.text(s, left, y, "FRAMETIME", t.label);
            p.text_right(s, right, y, &if ok { fmt::ms(v.fps.frametime_ms) } else { fmt::ms(f32::NAN) }, t.text);
            y += s.line_h;
            let gh = v.px(34.0);
            p.rect(left, y, cw, gh, track.with_alpha(25));
            if let Some(fr) = v.frames.filter(|_| ok) {
                let cols = cw as usize;
                // Échelle auto : max(33.3 ms, 1.2 × pire frame visible)
                let worst = fr.recent(cols).fold(0.0f32, f32::max);
                let scale = (worst * 1.2).max(33.3);
                p.graph(left, y, cw, gh, fr.recent(cols), scale, t.graph, Some(t.graph.with_alpha(45)));
                // Repère 16.7 ms (60 FPS)
                let ref_y = y + gh - 1 - ((gh - 1) as f32 * (16.7 / scale)).round() as i32;
                p.rect(left, ref_y, cw, 1, t.label.with_alpha(70));
            } else if let Some(reason) = v.fps_reason() {
                p.text(s, left + v.px(4.0), y + (gh - s.line_h) / 2, reason, t.warn);
            }
            y += gh;
        } else {
            // Ligne réservée au message d'état (taille de fenêtre constante).
            if let Some(reason) = v.fps_reason()
                && !p.measuring()
            {
                p.text(s, left, y, reason, t.warn);
            }
            y += s.line_h;
        }
        y += gap;
    }

    // ---- CPU ------------------------------------------------------------
    if m.cpu {
        let x = p.text(n, left, y, "CPU ", t.label);
        p.text(n, x, y, &fmt::pct(snap.cpu_usage), t.text);
        let mut r = right;
        if m.cpu_temp {
            r = p.text_right(n, r, y, &fmt::temp(snap.cpu_temp_c), v.temp_color(snap.cpu_temp_c)) - n.adv as i32;
        }
        p.text_right(s, r, y + (n.ascent - s.ascent), &fmt::ghz(snap.cpu_freq_mhz), t.label);
        y += n.line_h;
        p.bar(left, y, cw, bar_h, snap.cpu_usage / 100.0, v.load_color(snap.cpu_usage), track);
        y += bar_h + gap;

        if m.cpu_per_core && snap.cpu_core_count > 0 {
            let count = snap.cpu_core_count as i32;
            let cell = v.px(6.0).max(3);
            let per_row = ((cw + 1) / (cell + 1)).max(1);
            let rows = (count + per_row - 1) / per_row;
            let ch = v.px(14.0);
            for i in 0..count {
                let (row, col) = (i / per_row, i % per_row);
                let cx = left + col * (cell + 1);
                let cy = y + row * (ch + 2);
                let val = snap.cpu_cores[i as usize];
                let hh = if val.is_finite() { ((ch as f32) * val / 100.0).round() as i32 } else { 0 };
                p.rect(cx, cy, cell, ch, track);
                p.rect(cx, cy + ch - hh, cell, hh, v.load_color(val));
            }
            y += rows * (ch + 2) + gap;
        }
    }

    // ---- GPU ------------------------------------------------------------
    if m.gpu {
        let x = p.text(n, left, y, "GPU ", t.label);
        p.text(n, x, y, &fmt::pct(snap.gpu_usage), t.text);
        let r = p.text_right(n, right, y, &fmt::temp(snap.gpu_temp_c), v.temp_color(snap.gpu_temp_c)) - n.adv as i32;
        p.text_right(s, r, y + (n.ascent - s.ascent), &fmt::mhz(snap.gpu_clock_mhz), t.label);
        y += n.line_h;
        p.bar(left, y, cw, bar_h, snap.gpu_usage / 100.0, v.load_color(snap.gpu_usage), track);
        y += bar_h + gap;
    }

    // ---- Mémoire --------------------------------------------------------
    let mem_row = |p: &mut Painter, y: &mut i32, label: &str, used: f32, total: f32| {
        let x = p.text(n, left, *y, label, t.label);
        p.text(n, x, *y, &fmt::used_total(used, total), t.text);
        let frac = if total > 0.0 { used / total } else { f32::NAN };
        p.text_right(s, right, *y + (n.ascent - s.ascent), &fmt::pct(frac * 100.0), t.label);
        *y += n.line_h;
        p.bar(left, *y, cw, bar_h, frac, t.accent, track);
        *y += bar_h + gap;
    };
    if m.vram {
        mem_row(p, &mut y, "VRAM ", snap.vram_used_gb, snap.vram_total_gb);
    }
    if m.ram {
        mem_row(p, &mut y, "RAM  ", snap.ram_used_gb, snap.ram_total_gb);
    }

    // ---- Courbes de charge CPU / GPU -----------------------------------
    if m.load_graph && (m.cpu || m.gpu) {
        let gh = v.px(26.0);
        p.rect(left, y, cw, gh, track.with_alpha(25));
        let cols = (cw as usize).min(HIST);
        if m.gpu
            && let Some(h) = v.gpu_hist
        {
            p.graph(left, y, cw, gh, h.recent(cols), 100.0, t.good, Some(t.good.with_alpha(35)));
        }
        if m.cpu
            && let Some(h) = v.cpu_hist
        {
            p.graph(left, y, cw, gh, h.recent(cols), 100.0, t.accent, None);
        }
        // Légende
        let lx = p.text(s, left + v.px(3.0), y + v.px(1.0), "CPU", t.accent);
        p.text(s, lx + s.adv as i32, y + v.px(1.0), "GPU", t.good);
        y += gh + gap;
    }

    // ---- Réseau / audio -------------------------------------------------
    if m.network {
        let x = p.text(n, left, y, "NET  ", t.label);
        p.text(n, x, y, &fmt::with_unit(fmt::int(v.ping_ms), "ms"), t.text);
        let up = fmt::rate(snap.net_up_bps);
        let r = p.text_right(s, right, y + (n.ascent - s.ascent), &up, t.text);
        let r = p.text_right(s, r, y + (n.ascent - s.ascent), "↑", t.label) - s.adv as i32;
        let r = p.text_right(s, r, y + (n.ascent - s.ascent), &fmt::rate(snap.net_down_bps), t.text);
        p.text_right(s, r, y + (n.ascent - s.ascent), "↓", t.label);
        y += n.line_h;
    }
    if m.audio {
        let x = p.text(n, left, y, "AUD  ", t.label);
        p.text(n, x, y, &fmt::ms(snap.audio_period_ms), t.text);
        p.text_right(
            s,
            right,
            y + (n.ascent - s.ascent),
            &fmt::with_unit(fmt::int(snap.audio_rate_khz), "kHz"),
            t.label,
        );
        y += n.line_h;
    }

    let _ = y;
    (right + pad, p.max_y.max(y) + pad - gap.min(pad / 2))
}
