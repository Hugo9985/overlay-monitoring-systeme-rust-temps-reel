//! Mini-rasteriseur logiciel écrivant directement dans la mémoire de la DIB
//! (BGRA 32 bits prémultiplié, le format attendu par `UpdateLayeredWindow`).
//!
//! Seules les primitives nécessaires : rectangles (arrondis), segments
//! verticaux (courbes) et blit de glyphes en couverture alpha. Aucune
//! allocation : tout s'écrit dans le buffer fourni.

use crate::parse::Rgba;

pub struct Canvas<'a> {
    px: &'a mut [u32],
    pub w: i32,
    pub h: i32,
}

#[inline]
fn premul(c: Rgba, cov: u32) -> (u32, u32, u32, u32) {
    // alpha effectif = a * couverture (0..255)
    let a = (c.a as u32 * cov + 127) / 255;
    let r = (c.r as u32 * a + 127) / 255;
    let g = (c.g as u32 * a + 127) / 255;
    let b = (c.b as u32 * a + 127) / 255;
    (a, r, g, b)
}

#[inline]
fn blend(dst: u32, a: u32, r: u32, g: u32, b: u32) -> u32 {
    if a == 255 {
        return (255 << 24) | (r << 16) | (g << 8) | b;
    }
    let inv = 255 - a;
    let da = dst >> 24;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let oa = a + (da * inv + 127) / 255;
    let or = r + (dr * inv + 127) / 255;
    let og = g + (dg * inv + 127) / 255;
    let ob = b + (db * inv + 127) / 255;
    (oa.min(255) << 24) | (or.min(255) << 16) | (og.min(255) << 8) | ob.min(255)
}

impl<'a> Canvas<'a> {
    pub fn new(px: &'a mut [u32], w: i32, h: i32) -> Self {
        debug_assert_eq!(px.len(), (w * h) as usize);
        Self { px, w, h }
    }

    /// Remplit tout le canvas (sans mélange).
    pub fn clear(&mut self, c: Rgba) {
        let (a, r, g, b) = premul(c, 255);
        self.px.fill((a << 24) | (r << 16) | (g << 8) | b);
    }

    #[inline]
    pub fn blend_px(&mut self, x: i32, y: i32, c: Rgba, cov: u32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h || cov == 0 || c.a == 0 {
            return;
        }
        let (a, r, g, b) = premul(c, cov);
        let i = (y * self.w + x) as usize;
        self.px[i] = blend(self.px[i], a, r, g, b);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = (x + w).min(self.w);
        let y1 = (y + h).min(self.h);
        if x0 >= x1 || y0 >= y1 || c.a == 0 {
            return;
        }
        let (a, r, g, b) = premul(c, 255);
        for yy in y0..y1 {
            let row = (yy * self.w) as usize;
            for p in &mut self.px[row + x0 as usize..row + x1 as usize] {
                *p = blend(*p, a, r, g, b);
            }
        }
    }

    /// Rectangle à coins arrondis, anti-aliasé sur les coins.
    pub fn fill_round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, radius: i32, c: Rgba) {
        let r = radius.min(w / 2).min(h / 2).max(0);
        if r == 0 {
            return self.fill_rect(x, y, w, h, c);
        }
        // Bande centrale + bandes latérales
        self.fill_rect(x, y + r, w, h - 2 * r, c);
        self.fill_rect(x + r, y, w - 2 * r, r, c);
        self.fill_rect(x + r, y + h - r, w - 2 * r, r, c);
        // Coins : couverture calculée par pixel
        let rf = r as f32;
        for dy in 0..r {
            for dx in 0..r {
                let fx = rf - dx as f32 - 0.5;
                let fy = rf - dy as f32 - 0.5;
                let d = (fx * fx + fy * fy).sqrt();
                let cov = ((rf - d + 0.5).clamp(0.0, 1.0) * 255.0) as u32;
                if cov == 0 {
                    continue;
                }
                self.blend_px(x + dx, y + dy, c, cov);
                self.blend_px(x + w - 1 - dx, y + dy, c, cov);
                self.blend_px(x + dx, y + h - 1 - dy, c, cov);
                self.blend_px(x + w - 1 - dx, y + h - 1 - dy, c, cov);
            }
        }
    }

    /// Contour d'1 px (mode déverrouillé).
    pub fn stroke_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Rgba) {
        self.fill_rect(x, y, w, 1, c);
        self.fill_rect(x, y + h - 1, w, 1, c);
        self.fill_rect(x, y + 1, 1, h - 2, c);
        self.fill_rect(x + w - 1, y + 1, 1, h - 2, c);
    }

    /// Segment vertical [y0, y1] (inclus) sur la colonne x.
    pub fn vspan(&mut self, x: i32, y0: i32, y1: i32, c: Rgba) {
        let (a, b) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
        self.fill_rect(x, a, 1, b - a + 1, c);
    }

    /// Mélange une couverture 8 bits (glyphe) à la position donnée.
    pub fn blit_coverage(&mut self, x: i32, y: i32, w: i32, h: i32, cov: &[u8], c: Rgba) {
        for gy in 0..h {
            let yy = y + gy;
            if yy < 0 || yy >= self.h {
                continue;
            }
            for gx in 0..w {
                let v = cov[(gy * w + gx) as usize];
                if v != 0 {
                    self.blend_px(x + gx, yy, c, v as u32);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_blend() {
        let mut buf = vec![0u32; 4];
        let mut c = Canvas::new(&mut buf, 2, 2);
        c.clear(Rgba::new(0, 0, 0, 0));
        c.fill_rect(0, 0, 1, 1, Rgba::new(255, 0, 0, 128));
        let p = buf[0];
        assert_eq!(p >> 24, 128);
        assert_eq!((p >> 16) & 0xFF, 128); // rouge prémultiplié
        assert_eq!(p & 0xFFFF, 0);
    }

    #[test]
    fn clipping_is_safe() {
        let mut buf = vec![0u32; 16];
        let mut c = Canvas::new(&mut buf, 4, 4);
        c.fill_rect(-10, -10, 100, 100, Rgba::new(1, 2, 3, 255));
        c.fill_round_rect(-3, 2, 20, 20, 5, Rgba::new(1, 2, 3, 255));
        c.vspan(3, -50, 50, Rgba::new(9, 9, 9, 255));
        c.blit_coverage(3, 3, 2, 2, &[255; 4], Rgba::new(9, 9, 9, 255));
        assert!(buf.iter().all(|&p| p >> 24 == 255));
    }
}
