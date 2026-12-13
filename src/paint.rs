//! CPU rasterizer for the display list. The glyph cache and framebuffer are caches that
//! live outside every arena (the CPU analogue of GPU textures): after a revive they are
//! simply rebuilt from the page's display list.

use crate::fonts::Fonts;
use crate::layout::{Item, Layout};
use crate::style::Rgba;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub struct Clip {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

pub struct Canvas<'a> {
    pub buf: &'a mut [u32],
    pub w: usize,
    pub h: usize,
}

pub struct Painter {
    glyphs: HashMap<(char, u16, u8), (fontdue::Metrics, Vec<u8>)>,
}

fn blend(dst: u32, c: Rgba, cov: u32) -> u32 {
    let a = c.3 as u32 * cov / 255;
    if a >= 255 {
        return (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32;
    }
    let mix = |d: u32, s: u8| (s as u32 * a + d * (255 - a)) / 255;
    let (dr, dg, db) = (dst >> 16 & 255, dst >> 8 & 255, dst & 255);
    mix(dr, c.0) << 16 | mix(dg, c.1) << 8 | mix(db, c.2)
}

impl<'a> Canvas<'a> {
    pub fn full(&self) -> Clip {
        Clip { x0: 0, y0: 0, x1: self.w as i32, y1: self.h as i32 }
    }

    pub fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, c: Rgba, clip: Clip) {
        if c.3 == 0 || w <= 0.0 || h <= 0.0 {
            return;
        }
        let x0 = (x.round() as i32).max(clip.x0);
        let y0 = (y.round() as i32).max(clip.y0);
        let x1 = ((x + w).round() as i32).min(clip.x1);
        let y1 = ((y + h).round() as i32).min(clip.y1);
        for yy in y0..y1 {
            let row = &mut self.buf[yy as usize * self.w..];
            for px in &mut row[x0.max(0) as usize..x1.max(0) as usize] {
                *px = blend(*px, c, 255);
            }
        }
    }
}

impl Painter {
    pub fn new() -> Painter {
        Painter { glyphs: HashMap::new() }
    }

    /// Draw `text` with its baseline at `y`. Returns the advance width.
    #[allow(clippy::too_many_arguments)]
    pub fn text(&mut self, cv: &mut Canvas, fonts: &Fonts, x: f32, y: f32, size: f32, face: usize, color: Rgba, text: &str, clip: Clip) -> f32 {
        let mut pen = x;
        let key_size = (size * 2.0).round().clamp(1.0, 2000.0) as u16;
        for ch in text.chars() {
            let adv = fonts.advance(face, ch, size);
            if ch != ' ' && ch != '\u{a0}' && pen < clip.x1 as f32 && pen + adv > clip.x0 as f32 {
                let (font, key) = fonts.glyph_font(face, ch);
                let (m, bitmap) = self
                    .glyphs
                    .entry((ch, key_size, key))
                    .or_insert_with(|| font.rasterize(ch, key_size as f32 / 2.0));
                let gx = (pen + m.xmin as f32).round() as i32;
                let gy = (y - m.ymin as f32 - m.height as f32).round() as i32;
                for row in 0..m.height as i32 {
                    let py = gy + row;
                    if py < clip.y0 || py >= clip.y1 {
                        continue;
                    }
                    for col in 0..m.width as i32 {
                        let px = gx + col;
                        if px < clip.x0 || px >= clip.x1 {
                            continue;
                        }
                        let cov = bitmap[(row * m.width as i32 + col) as usize] as u32;
                        if cov > 0 {
                            let i = py as usize * cv.w + px as usize;
                            cv.buf[i] = blend(cv.buf[i], color, cov);
                        }
                    }
                }
            }
            pen += adv;
        }
        pen - x
    }

    /// Paint a page layout with page coordinate (0, scroll) at canvas (ox, oy).
    pub fn layout(&mut self, cv: &mut Canvas, fonts: &Fonts, l: &Layout, ox: f32, oy: f32, scroll: f32, clip: Clip) {
        cv.fill(clip.x0 as f32, clip.y0 as f32, (clip.x1 - clip.x0) as f32, (clip.y1 - clip.y0) as f32, l.canvas, clip);
        let dy = oy - scroll;
        let (top, bottom) = (clip.y0 as f32 - dy, clip.y1 as f32 - dy);
        for item in &l.items {
            match item {
                Item::Rect { x, y, w, h, color } => {
                    if y + h >= top && *y <= bottom {
                        cv.fill(x + ox, y + dy, *w, *h, *color, clip);
                    }
                }
                Item::Text { x, y, size, face, color, deco, text } => {
                    if *y + size >= top && *y - size <= bottom {
                        let w = self.text(cv, fonts, x + ox, y + dy, *size, *face as usize, *color, text, clip);
                        let thick = (size / 14.0).max(1.0);
                        if deco & 1 != 0 {
                            cv.fill(x + ox, y + dy + size * 0.12, w, thick, *color, clip);
                        }
                        if deco & 2 != 0 {
                            cv.fill(x + ox, y + dy - size * 0.3, w, thick, *color, clip);
                        }
                    }
                }
            }
        }
    }
}
