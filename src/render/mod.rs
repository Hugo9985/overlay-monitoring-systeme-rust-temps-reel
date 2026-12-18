//! Rendu logiciel : canvas BGRA, atlas de glyphes, primitives de haut niveau.

pub mod canvas;
pub mod text;

use crate::config;
use crate::parse::{Rgba, parse_color};
use canvas::Canvas;
use text::Atlas;

/// Couleurs du thème, parsées une fois (à chaque changement de config).
#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Rgba,
    pub text: Rgba,
    pub label: Rgba,
    pub accent: Rgba,
    pub good: Rgba,
    pub warn: Rgba,
    pub bad: Rgba,
    pub graph: Rgba,
    pub radius: i32,
}

impl Theme {
    pub fn from_config(t: &config::Theme, scale: f32) -> Self {
        let d = config::Theme::default();
        let c = |s: &str, def: &str| parse_color(s, parse_color(def, Rgba::new(255, 255, 255, 255)));
        let bg = c(&t.background, &d.background);
        Self {
            bg: bg.with_alpha((t.background_alpha * bg.a as f32).round() as u8),
            text: c(&t.text, &d.text),
            label: c(&t.label, &d.label),
            accent: c(&t.accent, &d.accent),
            good: c(&t.good, &d.good),
            warn: c(&t.warn, &d.warn),
            bad: c(&t.bad, &d.bad),
            graph: c(&t.graph, &d.graph),
            radius: (t.corner_radius as f32 * scale).round() as i32,
        }
    }
}

/// Peintre à deux modes : dessin réel (`Some(canvas)`) ou mesure seule (`None`).
/// Le même code de mise en page sert donc à calculer la taille de la fenêtre
/// et à dessiner, sans risque de divergence.
pub struct Painter<'c, 'a> {
    cv: Option<&'c mut Canvas<'a>>,
    pub max_x: i32,
    pub max_y: i32,
    /// Ombre portée (1 px) sous le texte, pour rester lisible sans fond.
    shadow: Option<Rgba>,
}

impl<'c, 'a> Painter<'c, 'a> {
    pub fn new(cv: Option<&'c mut Canvas<'a>>) -> Self {
        Self { cv, max_x: 0, max_y: 0, shadow: None }
    }

    pub fn set_text_shadow(&mut self, c: Option<Rgba>) {
        self.shadow = c;
    }

    pub fn measuring(&self) -> bool {
        self.cv.is_none()
    }

    fn grow(&mut self, x: i32, y: i32) {
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }

    /// Texte avec le haut de ligne à `y` ; renvoie le x de fin.
    pub fn text(&mut self, a: &Atlas, x: i32, y: i32, s: &str, c: Rgba) -> i32 {
        if let (Some(sh), Some(cv)) = (self.shadow, self.cv.as_deref_mut()) {
            a.draw(Some(cv), x + 1, y + 1, s, sh);
        }
        let end = a.draw(self.cv.as_deref_mut(), x, y, s, c);
        self.grow(end, y + a.line_h);
        end
    }

    /// Texte aligné à droite sur `right`.
    pub fn text_right(&mut self, a: &Atlas, right: i32, y: i32, s: &str, c: Rgba) -> i32 {
        let x = right - a.width(s);
        self.text(a, x, y, s, c);
        x
    }

    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        if let Some(cv) = self.cv.as_deref_mut() {
            cv.fill_rect(x, y, w, h, c);
        }
        self.grow(x + w, y + h);
    }

    /// Barre de progression (piste + remplissage proportionnel).
    #[allow(clippy::too_many_arguments)]
    pub fn bar(&mut self, x: i32, y: i32, w: i32, h: i32, frac: f32, fill: Rgba, track: Rgba) {
        self.rect(x, y, w, h, track);
        if frac.is_finite() && frac > 0.0 {
            let fw = ((w as f32) * frac.clamp(0.0, 1.0)).round() as i32;
            self.rect(x, y, fw, h, fill);
        }
    }

    /// Courbe "ligne + aire" alignée à droite : la valeur la plus récente est
    /// au bord droit. Une colonne de pixels par valeur.
    #[allow(clippy::too_many_arguments)]
    pub fn graph(
        &mut self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        values: impl ExactSizeIterator<Item = f32>,
        max: f32,
        line: Rgba,
        area: Option<Rgba>,
    ) {
        self.grow(x + w, y + h);
        let Some(cv) = self.cv.as_deref_mut() else { return };
        let n = values.len() as i32;
        let x0 = x + w - n.min(w);
        let skip = (n - w).max(0) as usize;
        let max = if max > 0.0 { max } else { 1.0 };
        let mut prev: Option<i32> = None;
        for (i, v) in values.skip(skip).enumerate() {
            let px = x0 + i as i32;
            let t = (v / max).clamp(0.0, 1.0);
            let py = y + h - 1 - ((h - 1) as f32 * t).round() as i32;
            if let Some(a) = area {
                cv.vspan(px, py, y + h - 1, a);
            }
            cv.vspan(px, prev.unwrap_or(py), py, line);
            prev = Some(py);
        }
    }

    pub fn background(&mut self, w: i32, h: i32, radius: i32, c: Rgba) {
        if let Some(cv) = self.cv.as_deref_mut() {
            cv.clear(Rgba::new(0, 0, 0, 0));
            cv.fill_round_rect(0, 0, w, h, radius, c);
        }
    }

    pub fn outline(&mut self, w: i32, h: i32, c: Rgba) {
        if let Some(cv) = self.cv.as_deref_mut() {
            cv.stroke_rect(0, 0, w, h, c);
        }
    }
}
