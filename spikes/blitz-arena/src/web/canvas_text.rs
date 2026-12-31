//! Canvas 2D text (canvas.rs): fonts from the document's font context (the pinned pack and
//! family fallbacks the page uses, plus its web fonts), the `font` value canvas.js has already parsed and
//! serialized, and the text layout of the HTML spec's "text preparation algorithm": the
//! anchor from textAlign + direction, the baseline from textBaseline (Blink's em-box
//! metrics), and TextMetrics from the shaped glyphs' ink bounds.

use super::state;
use crate::engine::Root;
use anyrender::Glyph;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use vello::peniko::FontData;

/// Text shaping state of a tab: the document's font context (the pinned pack plus the page's
/// web fonts: `@font-face` rules and FontFace objects in document.fonts, as the HTML spec's
/// canvas font source is the document's) and a layout context.
pub struct Text {
    fonts: Arc<Mutex<parley::FontContext>>,
    layout: parley::LayoutContext<()>,
    /// Shaped before, by (font, text), with the fonts of `made_with`. Labels are measured, then
    /// drawn, again in every frame.
    shaped: HashMap<(String, String), Arc<Shaped>>,
    made_with: [u64; 2],
}

/// Most lines `Text::shaped` keeps: a dashboard's labels; a counter's old values are dropped.
const SHAPED: usize = 512;

pub(super) fn text_ctx(p: *mut Root) -> Option<&'static mut Text> {
    let s = state(p);
    if s.text.is_none() {
        // SAFETY: p is the live root of the arena the calling page runs in (engine contract).
        let fonts = unsafe { &*p }.doc.font_ctx().clone();
        s.text = Some(Text { fonts, layout: parley::LayoutContext::new(), shaped: HashMap::new(), made_with: [0; 2] });
    }
    // SAFETY: WebState outlives this call (arena lifetime); no other borrow is live.
    s.text.as_mut().map(|t| unsafe { &mut *(t as *mut Text) })
}

/// A `font` value as canvas.js serializes it (`[italic] [small-caps] [weight] [stretch] <N>px
/// <family list>`); anything else falls back to the parts it can read.
#[derive(Debug, PartialEq)]
pub(super) struct FontSpec {
    pub italic: bool,
    pub weight: f32,
    pub stretch: f32,
    pub size: f32,
    pub family: String,
}

const STRETCH: [(&str, f32); 9] = [
    ("ultra-condensed", 0.5),
    ("extra-condensed", 0.625),
    ("condensed", 0.75),
    ("semi-condensed", 0.875),
    ("normal", 1.0),
    ("semi-expanded", 1.125),
    ("expanded", 1.25),
    ("extra-expanded", 1.5),
    ("ultra-expanded", 2.0),
];

pub(super) fn parse_font(font: &str) -> FontSpec {
    let mut f = FontSpec { italic: false, weight: 400.0, stretch: 1.0, size: 10.0, family: "sans-serif".into() };
    let mut rest = font.trim();
    while let Some((tok, tail)) = rest.split_once(char::is_whitespace).or(Some((rest, ""))) {
        if tok.is_empty() {
            break;
        }
        let lt = tok.to_ascii_lowercase();
        match lt.as_str() {
            "italic" | "oblique" => f.italic = true,
            "bold" | "bolder" => f.weight = 700.0,
            "lighter" => f.weight = 300.0,
            "normal" | "small-caps" => {}
            _ if lt.parse::<f32>().is_ok_and(|w| (1.0..=1000.0).contains(&w)) => f.weight = lt.parse().unwrap_or(400.0),
            _ if STRETCH.iter().any(|(k, _)| *k == lt) => f.stretch = STRETCH.iter().find(|(k, _)| *k == lt).map_or(1.0, |s| s.1),
            _ if lt.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '.') => {
                let s = lt.split('/').next().unwrap_or("");
                let num: String = s.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
                let v: f32 = num.parse().unwrap_or(10.0);
                f.size = match &s[num.len()..] {
                    "pt" => v * 4.0 / 3.0,
                    "pc" => v * 16.0,
                    "in" => v * 96.0,
                    "cm" => v * 96.0 / 2.54,
                    "mm" => v * 96.0 / 25.4,
                    "q" => v * 96.0 / 101.6,
                    "em" | "rem" => v * 16.0,
                    "%" => v * 0.16,
                    _ => v,
                };
                if !tail.trim().is_empty() {
                    f.family = tail.trim().to_string();
                }
                break;
            }
            _ => {}
        }
        rest = tail.trim_start();
    }
    f
}

/// One shaped line: glyph runs (font, px size, normalized coords, glyphs relative to the
/// alphabetic baseline at x = 0) and the metrics the text preparation algorithm needs.
pub(super) struct Shaped {
    pub runs: Vec<(FontData, f32, Vec<i16>, Vec<Glyph>)>,
    pub width: f64,
    /// Font ascent / descent (positive down for descent) of the first font.
    pub ascent: f64,
    pub descent: f64,
    /// Em box: OS/2 typo ascent + descent normalized to the font size (Blink's NormalizedTypo*).
    pub em_ascent: f64,
    pub em_descent: f64,
    /// Ink bounds of the glyphs: left, top, right, bottom (y down, from the baseline).
    pub ink: [f64; 4],
    /// Every glyph has an outline `ink` holds (a bitmap emoji has none).
    pub bounded: bool,
}

pub(super) fn shape(t: &mut Text, font: &str, text: &str, rtl: bool) -> Arc<Shaped> {
    // A font that loaded since may be the one to use (it got new family and source ids).
    let [f, s, _] = fontique::sarko_id_counters();
    if t.made_with != [f, s] || t.shaped.len() >= SHAPED {
        t.shaped.clear();
        t.made_with = [f, s];
    }
    let key = (font.to_string(), text.to_string());
    if let Some(s) = t.shaped.get(&key) {
        return s.clone();
    }
    let s = Arc::new(shape_new(t, font, text, rtl));
    t.shaped.insert(key, s.clone());
    s
}

fn shape_new(t: &mut Text, font: &str, text: &str, rtl: bool) -> Shaped {
    use parley::style::{FontFamily, FontStyle, FontWeight, FontWidth, StyleProperty};
    let f = parse_font(font);
    // The spec replaces document white space with U+0020 before shaping.
    let text: String = text.chars().map(|c| if matches!(c, '\t' | '\n' | '\x0c' | '\r') { ' ' } else { c }).collect();
    // Canvas text runs from page script, never during layout: the lock is free.
    let mut fonts = t.fonts.lock().unwrap_or_else(|e| e.into_inner());
    let mut b = t.layout.ranged_builder(&mut fonts, &text, 1.0, true);
    b.push_default(StyleProperty::FontSize(f.size));
    b.push_default(StyleProperty::FontFamily(FontFamily::Source(f.family.into())));
    b.push_default(StyleProperty::FontWeight(FontWeight::new(f.weight)));
    b.push_default(StyleProperty::FontWidth(FontWidth::from_ratio(f.stretch)));
    if f.italic {
        b.push_default(StyleProperty::FontStyle(FontStyle::Italic));
    }
    let mut layout = b.build(&text);
    layout.break_all_lines(None);
    let _ = rtl; // ponytail: base direction from the text (parley's bidi); `direction` only moves the anchor.
    let mut runs = Vec::new();
    let (mut ascent, mut descent) = (f.size as f64 * 0.8, f.size as f64 * 0.2);
    let mut typo = None;
    let mut bounded = true;
    let mut ink = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    if let Some(line) = layout.lines().next() {
        let baseline = line.metrics().baseline;
        let mut first = true;
        for item in line.items() {
            if let parley::PositionedLayoutItem::GlyphRun(gr) = item {
                let run = gr.run();
                if first {
                    // Blink rounds the font's ascent and descent to whole pixels.
                    let m = run.font_metrics();
                    (ascent, descent) = ((m.ascent as f64).round(), (m.descent as f64).round());
                    typo = typo_ratio(run.font());
                    first = false;
                }
                let glyphs: Vec<Glyph> = gr.positioned_glyphs().map(|g| Glyph { id: g.id as u32, x: g.x, y: g.y - baseline }).collect();
                let coords: Vec<i16> = run.normalized_coords().iter().map(|c| c.to_bits()).collect();
                bounded &= ink_bounds(run.font(), run.font_size(), &coords, &glyphs, &mut ink);
                runs.push((run.font().clone(), run.font_size(), coords, glyphs));
            }
        }
    }
    if !ink[0].is_finite() {
        ink = [0.0; 4];
    }
    let em = f.size as f64;
    let em_ascent = em * typo.unwrap_or(if ascent + descent > 0.0 { ascent / (ascent + descent) } else { 0.8 });
    Shaped { runs, width: layout.width() as f64, ascent, descent, em_ascent, em_descent: em - em_ascent, ink, bounded }
}

/// OS/2 typo ascender / (ascender + descender): Blink's normalized em box (`NormalizedTypo*`).
fn typo_ratio(font: &FontData) -> Option<f64> {
    use skrifa::raw::TableProvider;
    let os2 = skrifa::FontRef::from_index(font.data.data(), font.index).ok()?.os2().ok()?;
    let (a, d) = (os2.s_typo_ascender() as f64, -(os2.s_typo_descender() as f64));
    (a > 0.0 && a + d > 0.0).then(|| a / (a + d))
}

/// Grows `ink` (left, top, right, bottom; y down) by the outline bounds of `glyphs`; whether all
/// have them.
fn ink_bounds(font: &FontData, size: f32, coords: &[i16], glyphs: &[Glyph], ink: &mut [f64; 4]) -> bool {
    use skrifa::{raw::TableProvider, MetadataProvider};
    let Ok(f) = skrifa::FontRef::from_index(font.data.data(), font.index) else { return false };
    let mut all = f.colr().is_err() && f.cbdt().is_err() && f.sbix().is_err(); // drawn from other tables
    let coords: Vec<skrifa::instance::NormalizedCoord> = coords.iter().map(|c| skrifa::instance::NormalizedCoord::from_bits(*c)).collect();
    let gm = f.glyph_metrics(skrifa::instance::Size::new(size), skrifa::instance::LocationRef::new(&coords));
    for g in glyphs {
        let Some(b) = gm.bounds(skrifa::GlyphId::new(g.id)) else {
            all = false;
            continue;
        };
        if b.x_max <= b.x_min || b.y_max <= b.y_min {
            continue; // spaces
        }
        ink[0] = ink[0].min((g.x + b.x_min) as f64);
        ink[1] = ink[1].min((g.y - b.y_max) as f64);
        ink[2] = ink[2].max((g.x + b.x_max) as f64);
        ink[3] = ink[3].max((g.y - b.y_min) as f64);
    }
    all
}

/// Horizontal anchor offset: how far the text's left edge sits left of x (textAlign with
/// `direction` resolving start/end).
pub(super) fn align_offset(align: &str, rtl: bool, width: f64) -> f64 {
    match (align, rtl) {
        ("center", _) => width / 2.0,
        ("right", _) | ("end", false) | ("start", true) => width,
        _ => 0.0,
    }
}

/// Blink's GetFontBaseline: the textBaseline's height above the alphabetic baseline.
pub(super) fn baseline_y(baseline: &str, s: &Shaped) -> f64 {
    match baseline {
        "top" => s.em_ascent,
        "hanging" => s.ascent * 0.8,
        "middle" => (s.em_ascent - s.em_descent) / 2.0,
        "ideographic" => -s.descent,
        "bottom" => -s.em_descent,
        _ => 0.0,
    }
}

/// TextMetrics, in the order canvas.js reads them: width, actualBoundingBoxLeft/Right/Ascent/
/// Descent, fontBoundingBoxAscent/Descent, emHeightAscent/Descent, hanging, alphabetic and
/// ideographic baselines, all relative to the textAlign/textBaseline anchor.
pub(super) fn metrics(s: &Shaped, align: &str, baseline: &str, rtl: bool) -> Vec<f64> {
    let ax = align_offset(align, rtl, s.width);
    let by = baseline_y(baseline, s);
    let [l, t, r, b] = s.ink;
    vec![
        s.width,
        ax - l,
        r - ax,
        -t - by,
        b + by,
        s.ascent - by,
        s.descent + by,
        s.em_ascent - by,
        s.em_descent + by,
        s.ascent * 0.8 - by,
        -by,
        -s.descent - by,
    ]
}

#[test]
fn fonts_parse() {
    let f = parse_font("bold 16px Arial");
    assert_eq!((f.italic, f.weight, f.size, f.family.as_str()), (false, 700.0, 16.0, "Arial"));
    assert_eq!(parse_font("italic 12pt serif").size, 16.0);
    assert_eq!(parse_font("10px sans-serif").family, "sans-serif");
    let f = parse_font("italic small-caps 300 condensed 20px/2 \"Segoe UI\", sans-serif");
    assert_eq!((f.italic, f.weight, f.stretch, f.size), (true, 300.0, 0.75, 20.0));
    assert_eq!(f.family, "\"Segoe UI\", sans-serif");
    assert_eq!(align_offset("end", false, 10.0), 10.0);
    assert_eq!(align_offset("start", true, 10.0), 10.0);
}
