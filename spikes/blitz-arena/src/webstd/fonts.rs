//! CSS Font Loading Module Level 3, native half (webstd/fonts.js keeps the FontFace and
//! FontFaceSet objects and their promises; fetching goes through the page's fetch()).
//! Ops 1140..=1149:
//! - 1140 face(bytes, apply, family, weight min, weight max, style, stretch): decode the
//!   font data (WOFF / WOFF2 to sfnt, blitz-dom `decode_font`, shared with `@font-face`) and
//!   check that it parses; when `apply` is set, register it in the document's font context
//!   under the face's family and descriptors (`register_web_font`, which restyles text that
//!   used a fallback). Returns whether the data is a usable font ("load a font face" step 4).
//!   style: 0 normal, 1 italic, 2 oblique; stretch as a ratio (1 = normal).
//! - 1141 families(): the families of every web font registered in the document so far
//!   (`@font-face` loads included), one per line, for FontFaceSet load()/check() on
//!   CSS-connected faces.
//!
//! Hibernation: registered font data lives in the document's font collection, inside the
//! tab arena, like `@font-face` fonts.

use crate::engine::Root;
use crate::js::{Arg, Ret};
use blitz_dom::text::{FaceDescriptors, FontFaceOverrides};
use fontique::{FontStyle, FontWeight, FontWidth};
use style::font_face::FontFaceSourceFormatKeyword;

pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
    let r = unsafe { &mut *p };
    let none = Arg::None;
    let arg = |i: usize| a.get(i).unwrap_or(&none);
    match op {
        1140 => {
            let Arg::Bytes(data) = arg(0) else { return Ret::Bool(false) };
            let Some(font) = blitz_dom::net::decode_font(FontFaceSourceFormatKeyword::None, data.to_vec().into()) else {
                return Ret::Bool(false);
            };
            if skrifa::raw::FileRef::new(font.as_ref()).is_err() {
                return Ret::Bool(false);
            }
            if arg(1).num() != 0.0 {
                let (lo, hi) = (arg(3).num() as f32, arg(4).num() as f32);
                let style = match arg(5).num() as i32 {
                    1 => FontStyle::Italic,
                    2 => FontStyle::Oblique(None),
                    _ => FontStyle::Normal,
                };
                let width = FontWidth::from_ratio(arg(6).num() as f32);
                let overrides = FontFaceOverrides {
                    family_name: Some(arg(2).str().to_string()),
                    descriptors: FaceDescriptors {
                        weight: Some((FontWeight::new(lo), FontWeight::new(hi))),
                        style: Some((style, style)),
                        width: Some((width, width)),
                    },
                };
                r.doc.register_web_font(font, overrides);
                r.js.dirty = true;
            }
            Ret::Bool(true)
        }
        1141 => Ret::Str(r.doc.web_font_families.join("\n")),
        _ => Ret::Throw(format!("unknown fonts op {op}")),
    }
}
