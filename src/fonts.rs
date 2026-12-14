//! System fonts. Lives outside every arena (an OS resource): pages only borrow it during
//! layout, and snapshots never contain pointers into it.

use fontdue::{Font, FontSettings};
use std::sync::OnceLock;

pub const REGULAR: usize = 0;
pub const BOLD: usize = 1;
pub const ITALIC: usize = 2;
pub const MONO: usize = 3;
const TABLE: usize = 0x2500; // precomputed advances for this many code points
// Windows names, then Linux paths under /usr/share/fonts (fonts-dejavu, fonts-liberation,
// fonts-noto-cjk); missing files are skipped.
const FALLBACK_FILES: [&str; 5] = ["seguisym.ttf", "seguiemj.ttf", "msyh.ttc", "truetype/dejavu/DejaVuSans.ttf", "opentype/noto/NotoSansCJK-Regular.ttc"];

pub struct Fonts {
    pub faces: Vec<Font>,
    adv: Vec<Vec<f32>>, // per face, advance at 1px; negative = glyph missing
    fallback: OnceLock<Vec<Font>>,
    pub ascent: f32,  // at 1px
    pub descent: f32, // at 1px, positive
}

#[cfg(not(windows))]
fn font_dir() -> String {
    "/usr/share/fonts/".into()
}

#[cfg(windows)]
fn font_dir() -> String {
    std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()) + "\\Fonts\\"
}

fn load_face(candidates: &[&str]) -> Font {
    let dir = font_dir();
    for name in candidates {
        if let Ok(bytes) = std::fs::read(format!("{dir}{name}")) {
            if let Ok(f) = Font::from_bytes(bytes, FontSettings::default()) {
                return f;
            }
        }
    }
    panic!("no usable font among {candidates:?} in {dir}");
}

impl Fonts {
    pub fn load() -> Fonts {
        let faces = vec![
            load_face(&["segoeui.ttf", "arial.ttf", "tahoma.ttf", "truetype/liberation/LiberationSans-Regular.ttf"]),
            load_face(&["segoeuib.ttf", "arialbd.ttf", "tahomabd.ttf", "segoeui.ttf", "truetype/liberation/LiberationSans-Bold.ttf"]),
            load_face(&["segoeuii.ttf", "ariali.ttf", "segoeui.ttf", "truetype/liberation/LiberationSans-Italic.ttf"]),
            load_face(&["consola.ttf", "cour.ttf", "lucon.ttf", "truetype/liberation/LiberationMono-Regular.ttf"]),
        ];
        let adv = faces
            .iter()
            .map(|f| {
                (0..TABLE as u32)
                    .map(|c| match char::from_u32(c) {
                        Some(ch) if f.lookup_glyph_index(ch) != 0 || ch.is_whitespace() => {
                            f.metrics(ch, 1000.0).advance_width / 1000.0
                        }
                        _ => -1.0,
                    })
                    .collect()
            })
            .collect();
        let lm = faces[REGULAR].horizontal_line_metrics(1000.0).expect("font has no horizontal metrics");
        Fonts { faces, adv, fallback: OnceLock::new(), ascent: lm.ascent / 1000.0, descent: -lm.descent / 1000.0 }
    }

    /// Fallback faces, loaded on first use. Layout can trigger this while a page arena is
    /// active, so the load is forced onto the system heap.
    fn fallbacks(&self) -> &[Font] {
        self.fallback.get_or_init(|| {
            crate::arena::outside(|| {
                let dir = font_dir();
                FALLBACK_FILES
                    .iter()
                    .filter_map(|name| std::fs::read(format!("{dir}{name}")).ok())
                    .filter_map(|bytes| Font::from_bytes(bytes, FontSettings::default()).ok())
                    .collect()
            })
        })
    }

    pub fn face(bold: bool, italic: bool, mono: bool) -> usize {
        if mono {
            MONO
        } else if bold {
            BOLD
        } else if italic {
            ITALIC
        } else {
            REGULAR
        }
    }

    /// The font that will draw `c` for `face`, and a cache key for it.
    pub fn glyph_font(&self, face: usize, c: char) -> (&Font, u8) {
        let primary = &self.faces[face];
        let missing = match self.adv[face].get(c as usize) {
            Some(a) => *a < 0.0,
            None => primary.lookup_glyph_index(c) == 0,
        };
        if missing && !c.is_whitespace() {
            if let Some((i, f)) = self.fallbacks().iter().enumerate().find(|(_, f)| f.lookup_glyph_index(c) != 0) {
                return (f, 16 + i as u8);
            }
        }
        (primary, face as u8)
    }

    pub fn advance(&self, face: usize, c: char, px: f32) -> f32 {
        match self.adv[face].get(c as usize) {
            Some(a) if *a >= 0.0 => a * px,
            _ => self.glyph_font(face, c).0.metrics(c, px).advance_width,
        }
    }

    pub fn width(&self, face: usize, s: &str, px: f32) -> f32 {
        s.chars().map(|c| self.advance(face, c, px)).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_covers_symbols_and_cjk() {
        let f = Fonts::load();
        assert_eq!(f.glyph_font(REGULAR, 'a').1, REGULAR as u8);
        assert!(f.glyph_font(REGULAR, '\u{21bb}').1 >= 16, "reload arrow needs a fallback face");
        assert!(f.glyph_font(REGULAR, '中').1 >= 16, "CJK needs a fallback face");
        assert!(f.advance(REGULAR, '中', 16.0) > 8.0);
    }
}
