//! Texte : atlas de glyphes pré-rasterisés par fontdue à l'initialisation
//! (ASCII + quelques symboles). Dessiner du texte = copier des couvertures
//! alpha déjà calculées : aucune allocation ni rasterisation par frame.

use super::canvas::Canvas;
use crate::parse::Rgba;

/// Caractères non-ASCII supportés (avec un repli ASCII si la police ne les a pas).
const EXTRA: [(char, char); 5] = [('°', 'o'), ('↓', 'v'), ('↑', '^'), ('│', '|'), ('µ', 'u')];
const ASCII_FIRST: u32 = 32;
const ASCII_COUNT: usize = 95;
const SLOTS: usize = ASCII_COUNT + EXTRA.len();

#[derive(Clone, Copy, Default)]
struct Glyph {
    w: i32,
    h: i32,
    xmin: i32,
    ymin: i32,
    adv: f32,
    off: usize,
}

pub struct Atlas {
    glyphs: [Glyph; SLOTS],
    bitmap: Vec<u8>,
    pub ascent: i32,
    pub line_h: i32,
    /// Avance d'un caractère (police à chasse fixe recommandée).
    pub adv: f32,
}

fn slot(c: char) -> usize {
    let u = c as u32;
    if (ASCII_FIRST..ASCII_FIRST + ASCII_COUNT as u32).contains(&u) {
        return (u - ASCII_FIRST) as usize;
    }
    EXTRA.iter().position(|&(e, _)| e == c).map_or(('?' as u32 - ASCII_FIRST) as usize, |i| ASCII_COUNT + i)
}

impl Atlas {
    pub fn new(font: &fontdue::Font, px: f32) -> Self {
        let mut glyphs = [Glyph::default(); SLOTS];
        let mut bitmap = Vec::with_capacity(SLOTS * (px as usize + 2) * (px as usize + 2));
        let chars = (ASCII_FIRST..ASCII_FIRST + ASCII_COUNT as u32)
            .filter_map(char::from_u32)
            .chain(EXTRA.iter().map(|&(c, fallback)| if font.lookup_glyph_index(c) != 0 { c } else { fallback }));
        for (i, c) in chars.enumerate() {
            let (m, bmp) = font.rasterize(c, px);
            glyphs[i] = Glyph {
                w: m.width as i32,
                h: m.height as i32,
                xmin: m.xmin,
                ymin: m.ymin,
                adv: m.advance_width,
                off: bitmap.len(),
            };
            bitmap.extend_from_slice(&bmp);
        }
        let lm = font.horizontal_line_metrics(px);
        let (ascent, line_h) = match lm {
            Some(l) => (l.ascent.ceil() as i32, l.new_line_size.ceil() as i32),
            None => (px.ceil() as i32, (px * 1.25).ceil() as i32),
        };
        let adv = glyphs[slot('0')].adv;
        Self { glyphs, bitmap, ascent, line_h, adv }
    }

    pub fn width(&self, s: &str) -> i32 {
        s.chars().map(|c| self.glyphs[slot(c)].adv).sum::<f32>().ceil() as i32
    }

    /// Dessine `s` avec le haut de la ligne à `y`. Renvoie le x de fin.
    /// `cv = None` : mesure seulement.
    pub fn draw(&self, cv: Option<&mut Canvas>, x: i32, y: i32, s: &str, color: Rgba) -> i32 {
        let baseline = y + self.ascent;
        let mut pen = x as f32;
        match cv {
            Some(cv) => {
                for c in s.chars() {
                    let g = &self.glyphs[slot(c)];
                    if g.w > 0 {
                        let gx = pen.round() as i32 + g.xmin;
                        let gy = baseline - g.ymin - g.h;
                        let cov = &self.bitmap[g.off..g.off + (g.w * g.h) as usize];
                        cv.blit_coverage(gx, gy, g.w, g.h, cov, color);
                    }
                    pen += g.adv;
                }
            }
            None => {
                for c in s.chars() {
                    pen += self.glyphs[slot(c)].adv;
                }
            }
        }
        pen.ceil() as i32
    }
}

/// Charge la police : chemin de la config, sinon Consolas, Cascadia Mono, Segoe UI.
pub fn load_font(custom: &str) -> Result<fontdue::Font, String> {
    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".into());
    let mut candidates: Vec<String> = Vec::new();
    if !custom.trim().is_empty() {
        candidates.push(custom.trim().to_owned());
    }
    for f in ["consola.ttf", "CascadiaMono.ttf", "lucon.ttf", "segoeui.ttf", "arial.ttf"] {
        candidates.push(format!(r"{windir}\Fonts\{f}"));
    }
    let mut last_err = String::from("aucune police trouvée");
    for path in &candidates {
        match std::fs::read(path) {
            Ok(data) => match fontdue::Font::from_bytes(data, fontdue::FontSettings::default()) {
                Ok(f) => {
                    crate::log_info!("Police : {path}");
                    return Ok(f);
                }
                Err(e) => last_err = format!("{path}: {e}"),
            },
            Err(e) => last_err = format!("{path}: {e}"),
        }
    }
    Err(last_err)
}

/// Trois tailles d'atlas : petit (libellés), normal, grand (FPS du mode complet).
pub struct Fonts {
    pub small: Atlas,
    pub normal: Atlas,
    pub big: Atlas,
}

impl Fonts {
    pub fn new(font: &fontdue::Font, size_px: f32) -> Self {
        Self {
            small: Atlas::new(font, (size_px * 0.82).round()),
            normal: Atlas::new(font, size_px.round()),
            big: Atlas::new(font, (size_px * 2.1).round()),
        }
    }
}
