//! HTML form control value model (stream wpt-html): the value modes, value sanitization per
//! input type, the "update an input element's type" steps, checkedness with the dirty
//! checkedness flag, the form reset of one control, valueAsNumber / valueAsDate and
//! stepUp / stepDown. https://html.spec.whatwg.org/multipage/input.html
//!
//! One store per control: text controls (textarea and the text-like input types) keep value,
//! dirty value flag and selection in their Blitz editor (forms/textsel.rs, which also owns the
//! selection APIs); the other value-mode input types (date, range, color, ...) and the
//! checkedness of every input keep them in blitz-dom `ElementData::sarko_control`. Both live in
//! the tab arena and are cloned with the node.

use super::dates;
use crate::engine::Root;
use crate::forms::{textsel, FormsState};
use crate::js::{Arg, Ret};
use blitz_dom::node::{SarkoControl, SpecialElementData};
use blitz_dom::{local_name, BaseDocument, ElementData, NodeId};

/// The value IDL attribute modes (https://html.spec.whatwg.org/#dom-input-value).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Value,
    Default,
    DefaultOn,
    Filename,
}

const TYPES: &[&str] = &[
    "hidden", "text", "search", "tel", "url", "email", "password", "date", "month", "week", "time", "datetime-local", "number", "range",
    "color", "checkbox", "radio", "file", "submit", "image", "reset", "button",
];

/// The type attribute's state keyword (missing or invalid = text).
pub(crate) fn input_type(e: &ElementData) -> &'static str {
    let t = e.attr(local_name!("type")).unwrap_or("");
    TYPES.iter().copied().find(|k| k.eq_ignore_ascii_case(t)).unwrap_or("text")
}

fn mode(t: &str) -> Mode {
    match t {
        "hidden" | "submit" | "image" | "reset" | "button" => Mode::Default,
        "checkbox" | "radio" => Mode::DefaultOn,
        "file" => Mode::Filename,
        _ => Mode::Value,
    }
}

/// selectionStart, selectionEnd, selectionDirection, setSelectionRange and setRangeText apply.
fn selection_applies(t: &str) -> bool {
    matches!(t, "text" | "search" | "url" | "tel" | "password")
}

/// Input types whose value lives in a Blitz text editor (the types of blitz-dom
/// `ElementData::text_control_multiline`); the other value-mode types use SarkoControl.
fn editor_type(t: &str) -> bool {
    matches!(t, "text" | "search" | "url" | "tel" | "email" | "password" | "number")
}

fn el(doc: &BaseDocument, n: NodeId) -> Option<&ElementData> {
    doc.get_node(n)?.element_data()
}

fn ctl(doc: &mut BaseDocument, n: NodeId) -> Option<&mut SarkoControl> {
    Some(doc.get_node_mut(n)?.element_data_mut()?.sarko_control.get_or_insert_default())
}

fn is_textarea(e: &ElementData) -> bool {
    e.name.local == local_name!("textarea")
}

/// The control keeps its value in an editor (textarea or text-like input).
fn uses_editor(e: &ElementData) -> bool {
    is_textarea(e) || (e.name.local == local_name!("input") && editor_type(input_type(e)))
}

const NEWLINES: [char; 2] = ['\n', '\r'];
const WS: [char; 5] = [' ', '\t', '\n', '\x0c', '\r'];

/// https://html.spec.whatwg.org/#value-sanitization-algorithm for type `t`.
fn sanitize(t: &str, v: &str, e: &ElementData) -> String {
    let strip = |s: &str| s.replace(NEWLINES, "");
    match t {
        "text" | "search" | "tel" | "password" => strip(v),
        "url" => strip(v).trim_matches(WS).to_string(),
        "email" if e.has_attr(local_name!("multiple")) => strip(v).split(',').map(|s| s.trim_matches(WS)).collect::<Vec<_>>().join(","),
        "email" => strip(v).trim_matches(WS).to_string(),
        "number" => if dates::parse_float(v).is_some() { v.to_string() } else { String::new() },
        "range" => dates::fmt_num(range_value(e, dates::parse_float(v))),
        "color" => color_value(e, v),
        "date" => if dates::parse_date(v).is_some() { v.to_string() } else { String::new() },
        "month" => if dates::parse_month(v).is_some() { v.to_string() } else { String::new() },
        "week" => if dates::parse_week(v).is_some() { v.to_string() } else { String::new() },
        "time" => if dates::parse_time(v).is_some() { v.to_string() } else { String::new() },
        "datetime-local" => dates::parse_local(v).map(|(d, ms)| dates::fmt_local(d, ms)).unwrap_or_default(),
        _ => v.to_string(),
    }
}

/// The color state's sanitization: any CSS color, written in the control's `colorspace`, with
/// its `alpha` (else opaque); black when it does not parse.
fn color_value(e: &ElementData, v: &str) -> String {
    use vello::peniko::color::{parse_color, DisplayP3, Srgb};
    let alpha = e.has_attr(blitz_dom::LocalName::from("alpha"));
    let p3 = e.attr(blitz_dom::LocalName::from("colorspace")).is_some_and(|s| s.eq_ignore_ascii_case("display-p3"));
    let c = parse_color(v.trim_matches(WS)).ok();
    let [r, g, b, a] = c.map_or([0.0, 0.0, 0.0, 1.0], |c| if p3 { c.to_alpha_color::<DisplayP3>().components } else { c.to_alpha_color::<Srgb>().components });
    let a = if alpha { (a.clamp(0.0, 1.0) * 255.0).round() / 255.0 } else { 1.0 };
    let n = |x: f32| {
        let s = format!("{x:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    if !p3 && !alpha {
        let h = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u8;
        return format!("#{:02x}{:02x}{:02x}", h(r), h(g), h(b));
    }
    let [r, g, b] = if p3 { [r, g, b] } else { [r, g, b].map(|x| x.clamp(0.0, 1.0)) };
    let space = if p3 { "display-p3" } else { "srgb" };
    let tail = if a < 1.0 { format!(" / {}", n(a)) } else { String::new() };
    format!("color({space} {} {} {}{tail})", n(r), n(g), n(b))
}

fn attr_num(e: &ElementData, a: blitz_dom::LocalName) -> Option<f64> {
    e.attr(a).and_then(dates::parse_float)
}

/// https://html.spec.whatwg.org/#range-state-(type=range): the default value, clamped to
/// [min, max] and to the step.
fn range_value(e: &ElementData, v: Option<f64>) -> f64 {
    let min = attr_num(e, local_name!("min")).unwrap_or(0.0);
    let max = attr_num(e, local_name!("max")).unwrap_or(100.0).max(min);
    let default = min + (max - min) / 2.0;
    let mut v = v.unwrap_or(default).clamp(min, max);
    if let Some(step) = step_of(e, 1.0) {
        let base = attr_num(e, local_name!("min")).or_else(|| attr_num(e, local_name!("value"))).unwrap_or(0.0);
        let mut s = base + ((v - base) / step).round() * step;
        while s > max {
            s -= step;
        }
        // Binary floating point: round to the decimals of the step and base (0.1 steps give
        // 0.6, not 0.6000000000000001).
        let decimals = |a| e.attr(a).map_or(0, |x: &str| x.split_once('.').map_or(0, |(_, f)| f.len().min(15)));
        let k = decimals(local_name!("step")).max(decimals(local_name!("min"))) as i32;
        let f = 10f64.powi(k);
        s = (s * f).round() / f;
        if s >= min {
            v = s;
        }
    }
    v
}

/// The allowed value step (None for step=any).
fn step_of(e: &ElementData, default: f64) -> Option<f64> {
    match e.attr(local_name!("step")) {
        Some(s) if s.trim().eq_ignore_ascii_case("any") => None,
        Some(s) => Some(dates::parse_float(s).filter(|&x| x > 0.0).unwrap_or(default)),
        None => Some(default),
    }
}

/// The unsanitized value and dirty value flag in the store of input type `t`: the editor of a
/// text control (its default before an editor exists), SarkoControl otherwise.
fn stored(doc: &BaseDocument, n: NodeId, t: &str) -> (String, bool) {
    let Some(e) = el(doc, n) else { return (String::new(), false) };
    if is_textarea(e) || editor_type(t) {
        if let Some(d) = e.text_input_data() {
            return (d.editor.raw_text().to_string(), d.dirty);
        }
        let v = if is_textarea(e) { doc.get_node(n).map(|x| x.text_content()).unwrap_or_default() } else { e.attr(local_name!("value")).unwrap_or("").to_string() };
        return (v, false);
    }
    match e.sarko_control.as_deref() {
        Some(SarkoControl { value: Some(v), dirty, .. }) => (v.clone(), *dirty),
        c => (e.attr(local_name!("value")).unwrap_or("").to_string(), c.is_some_and(|c| c.dirty)),
    }
}

/// The element's value (input: sanitized; textarea: the API value, newlines normalized).
pub(crate) fn value(doc: &mut BaseDocument, n: NodeId) -> String {
    textsel::sync_textarea(doc, n);
    current_value(doc, n)
}

/// The element's value without touching state (form submission, src/forms/submit.rs).
pub(crate) fn current_value(doc: &BaseDocument, n: NodeId) -> String {
    let Some(e) = el(doc, n) else { return String::new() };
    let t = input_type(e);
    let mut raw = stored(doc, n, t).0;
    // A number the user typed with a leading '+' converts as browsers do (script values are
    // sanitized strictly).
    if t == "number" && raw.starts_with('+') && e.text_input_data().is_some_and(|d| d.user_edited) {
        raw.remove(0);
    }
    if is_textarea(e) { normalize_newlines(&raw) } else { sanitize(t, &raw, e) }
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// Set the value (IDL setter, value mode): https://html.spec.whatwg.org/#dom-input-value-value
/// and the textarea value setter. Text controls: the editor (cursor to the end on a change).
fn set_value(doc: &mut BaseDocument, fs: &mut FormsState, n: NodeId, v: &str) {
    let Some(e) = el(doc, n) else { return };
    let t = input_type(e);
    if uses_editor(e) {
        let new = if is_textarea(e) { v.to_string() } else { sanitize(t, v, e) };
        textsel::set_value(doc, fs, n, &new, true);
    } else {
        let new = sanitize(t, v, e);
        if let Some(c) = ctl(doc, n) {
            c.value = Some(new);
            c.dirty = true;
        }
    }
}

/// An input whose type no longer has a text editor drops it (the value moves to SarkoControl).
fn drop_editor(doc: &mut BaseDocument, n: NodeId) {
    if let Some(e) = doc.get_node_mut(n).and_then(|x| x.element_data_mut()).filter(|e| e.text_input_data().is_some()) {
        e.special_data = SpecialElementData::None;
    }
}

/// https://html.spec.whatwg.org/#input-type-change: called with the old type after the type
/// attribute changed. Moves the value between the editor and SarkoControl stores.
pub(crate) fn type_changed(r: &mut Root, n: NodeId, old_t: &'static str) {
    let p: *mut Root = r;
    let doc: &mut BaseDocument = &mut r.doc;
    let Some(e) = el(doc, n) else { return };
    let new_t = input_type(e);
    if new_t == old_t {
        return;
    }
    let (old_m, new_m) = (mode(old_t), mode(new_t));
    let (raw, dirty) = stored(doc, n, old_t);
    let old_v = sanitize(old_t, &raw, e);
    if !editor_type(new_t) {
        drop_editor(doc, n);
    }
    if let Some(c) = ctl(doc, n) {
        (c.value, c.dirty) = (None, false);
    }
    if old_m == Mode::Value && matches!(new_m, Mode::Default | Mode::DefaultOn) {
        // Step 1: the value becomes the value content attribute.
        if !old_v.is_empty() {
            crate::jsdom::set_attr(r, n, "value", &old_v);
        }
    } else if old_m == Mode::Value && new_m == Mode::Value {
        // The current value carries over (dirty flag kept), sanitized for the new type.
        let Some(e) = el(doc, n) else { return };
        let v = sanitize(new_t, &old_v, e);
        if editor_type(new_t) {
            doc.mutate().set_text_control_value(n, &v, dirty);
        } else if let Some(c) = ctl(doc, n) {
            (c.value, c.dirty) = (Some(v), dirty);
        }
    } else if new_m == Mode::Value && editor_type(new_t) {
        // Step 2: back to the value content attribute, dirty value flag false.
        let v = el(doc, n).and_then(|e| e.attr(local_name!("value"))).unwrap_or("").to_string();
        doc.mutate().set_text_control_value(n, &v, false);
    }
    // Steps 7-9: a control that becomes selectable starts with the cursor at the start.
    if !selection_applies(old_t) && selection_applies(new_t) {
        textsel::set(&mut r.doc, crate::forms::state(p), n, 0, 0, false);
    }
}

/// The form reset algorithm for one control (https://html.spec.whatwg.org/#concept-form-reset-control).
fn reset(doc: &mut BaseDocument, fs: &mut FormsState, n: NodeId) {
    let Some(e) = doc.get_node_mut(n).and_then(|x| x.element_data_mut()) else { return };
    e.sarko_control = None;
    e.sarko_checked_attr_changed(e.has_attr(local_name!("checked")));
    if uses_editor(e) {
        let v = if is_textarea(e) { None } else { Some(e.attr(local_name!("value")).unwrap_or("").to_string()) };
        let v = v.unwrap_or_else(|| doc.get_node(n).map(|x| x.text_content()).unwrap_or_default());
        textsel::set_value(doc, fs, n, &v, false);
    }
}

/// https://html.spec.whatwg.org/#the-step-attribute: the value is not a whole number of
/// allowed value steps from the step base (min, else the value attribute).
fn step_mismatch(doc: &mut BaseDocument, n: NodeId) -> bool {
    let v = value(doc, n);
    let Some(e) = el(doc, n) else { return false };
    let t = input_type(e);
    let Some((default_step, scale, default_base)) = step_params(t) else { return false };
    let (Some(x), Some(step)) = (dates::to_number(t, &v), step_of(e, default_step)) else { return false };
    let conv = |a: blitz_dom::LocalName| e.attr(a).and_then(|s| dates::to_number(t, s));
    let base = conv(local_name!("min")).or_else(|| conv(local_name!("value"))).unwrap_or(default_base);
    let q = (x - base) / (step * scale);
    (q - q.round()).abs() > 1e-7
}

/// valueAsNumber (https://html.spec.whatwg.org/#dom-input-valueasnumber): NaN when it does not
/// apply or the value does not convert.
fn value_as_number(doc: &mut BaseDocument, n: NodeId) -> f64 {
    let v = value(doc, n);
    let Some(e) = el(doc, n) else { return f64::NAN };
    dates::to_number(input_type(e), &v).unwrap_or(f64::NAN)
}

pub(crate) fn applies_as_number(t: &str) -> bool {
    matches!(t, "date" | "month" | "week" | "time" | "datetime-local" | "number" | "range")
}

/// Step parameters of a type: (default step, step scale factor, default step base).
fn step_params(t: &str) -> Option<(f64, f64, f64)> {
    Some(match t {
        "number" | "range" | "month" => (1.0, 1.0, 0.0),
        "date" => (1.0, 86_400_000.0, 0.0),
        "week" => (1.0, 604_800_000.0, -259_200_000.0),
        "time" | "datetime-local" => (60.0, 1000.0, 0.0),
        _ => return None,
    })
}

/// https://html.spec.whatwg.org/#dom-input-stepup: Err(DOMException name).
fn step(doc: &mut BaseDocument, fs: &mut FormsState, n: NodeId, count: f64, down: bool) -> Result<(), &'static str> {
    let v = value(doc, n);
    let e = el(doc, n).ok_or("InvalidStateError")?;
    let t = input_type(e);
    let (default_step, scale, default_base) = step_params(t).ok_or("InvalidStateError")?;
    let conv = |a: blitz_dom::LocalName| e.attr(a).and_then(|s| dates::to_number(t, s));
    let step = match e.attr(local_name!("step")) {
        Some(s) if s.trim().eq_ignore_ascii_case("any") => return Err("InvalidStateError"),
        Some(s) => dates::parse_float(s).filter(|&x| x > 0.0).unwrap_or(default_step),
        None => default_step,
    } * scale;
    let (mut min, mut max) = (conv(local_name!("min")), conv(local_name!("max")));
    if t == "range" {
        min = min.or(Some(0.0));
        max = Some(max.unwrap_or(100.0).max(min.unwrap_or(0.0)));
    }
    let base = conv(local_name!("min")).or_else(|| conv(local_name!("value"))).unwrap_or(default_base);
    if let (Some(lo), Some(hi)) = (min, max) {
        if lo > hi {
            return Ok(());
        }
        // No step value inside [lo, hi].
        if ((lo - base) / step).ceil() * step + base > hi {
            return Ok(());
        }
    }
    let mut x = dates::to_number(t, &v).unwrap_or(0.0);
    let before = x;
    let q = (x - base) / step;
    if (q - q.round()).abs() > 1e-9 {
        x = base + if down { q.floor() } else { q.ceil() } * step;
    } else {
        x += step * count * if down { -1.0 } else { 1.0 };
    }
    if let Some(lo) = min.filter(|&lo| x < lo) {
        x = base + ((lo - base) / step).ceil() * step;
    }
    if let Some(hi) = max.filter(|&hi| x > hi) {
        x = base + ((hi - base) / step).floor() * step;
    }
    if (down && x > before) || (!down && x < before) {
        return Ok(());
    }
    // Round away binary noise to the decimals of the step attribute (0.1 + 0.2 = 0.3).
    if scale == 1.0 {
        let k = e.attr(local_name!("step")).and_then(|s| s.split_once('.')).map_or(0, |(_, f)| f.len().min(15)) as i32;
        let f = 10f64.powi(k);
        x = (x * f).round() / f;
    }
    let s = dates::from_number(t, x);
    set_value(doc, fs, n, &s);
    Ok(())
}

fn op_node(r: &Root, a: &[Arg]) -> Option<NodeId> {
    a.first().and_then(crate::jsdom::id_of).filter(|&n| el(&r.doc, n).is_some())
}

fn num(a: &[Arg], i: usize) -> f64 {
    match a.get(i) {
        Some(Arg::Num(x)) => *x,
        _ => f64::NAN,
    }
}

/// Ops (node first): 1182 value -> string, or null in filename mode (forms.js answers);
/// 1183 (v) set value -> false in filename mode; default modes set the value attribute;
/// 1184 badInput and stepMismatch bits; 1188 reset; 1189 (on, dirty) set checkedness; 1190 valueAsNumber get;
/// 1191 (n, kind) valueAsNumber / valueAsDate (kind 1) set -> error name or "";
/// 1192 valueAsDate get -> ms or NaN; 1194 (n, down) stepUp / stepDown -> error name or "".
/// (1185-1187 and 1193 are free: selection and "user edited" are forms ops, textsel.rs.)
pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let r = super::root(p);
    let Some(n) = op_node(r, a) else { return Ret::Null };
    let fs = crate::forms::state(p);
    let doc: &mut BaseDocument = &mut r.doc;
    let (t, textarea) = el(doc, n).map(|e| (input_type(e), is_textarea(e))).unwrap();
    let m = if textarea { Mode::Value } else { mode(t) };
    let s = |i: usize| a.get(i).map(|x| x.string()).unwrap_or_default();
    match op {
        1182 => match m {
            Mode::Value => Ret::Str(value(doc, n)),
            Mode::Default => Ret::Str(el(doc, n).and_then(|e| e.attr(local_name!("value"))).unwrap_or("").to_string()),
            Mode::DefaultOn => Ret::Str(el(doc, n).and_then(|e| e.attr(local_name!("value"))).unwrap_or("on").to_string()),
            Mode::Filename => Ret::Null,
        },
        1183 => match m {
            Mode::Value => {
                set_value(doc, fs, n, &s(1));
                r.js.dirty = true;
                Ret::Bool(true)
            }
            Mode::Default | Mode::DefaultOn => {
                crate::jsdom::set_attr(r, n, "value", &s(1));
                Ret::Bool(true)
            }
            Mode::Filename => Ret::Bool(false),
        },
        // bit 0, badInput: the user typed into a number field what does not parse (the value
        // is ""); bit 1, stepMismatch.
        1184 => {
            let bad = t == "number"
                && el(doc, n).and_then(|e| e.text_input_data()).is_some_and(|d| d.user_edited && !d.editor.raw_text().is_empty())
                && value(doc, n).is_empty();
            Ret::Num((bad as u8 | (step_mismatch(doc, n) as u8) << 1) as f64)
        }
        1188 => {
            reset(doc, fs, n);
            r.js.dirty = true;
            Ret::Undef
        }
        1189 => {
            doc.sarko_set_checked(n, num(a, 1) != 0.0, num(a, 2) != 0.0);
            r.js.dirty = true;
            Ret::Undef
        }
        1194 => match step(doc, fs, n, num(a, 1), num(a, 2) != 0.0) {
            Ok(()) => {
                r.js.dirty = true;
                Ret::Str(String::new())
            }
            Err(e) => Ret::Str(e.into()),
        },
        1192 => Ret::Num(if textarea { f64::NAN } else { value_as_date_ms(doc, n) }),
        1190 => Ret::Num(if applies_as_number(t) && !textarea { value_as_number(doc, n) } else { f64::NAN }),
        1191 => {
            let as_date = num(a, 2) == 1.0;
            let applies = !textarea && if as_date { matches!(t, "date" | "month" | "week" | "time") } else { applies_as_number(t) };
            if !applies {
                return Ret::Str("InvalidStateError".into());
            }
            let x = num(a, 1);
            let v = if !x.is_finite() {
                if as_date { String::new() } else { return Ret::Str("TypeError".into()) }
            } else {
                let x = if as_date && t == "month" { dates::months_of_ms(x) } else { x };
                dates::from_number(t, x)
            };
            set_value(doc, fs, n, &v);
            r.js.dirty = true;
            Ret::Str(String::new())
        }
        _ => Ret::Undef,
    }
}

/// valueAsDate getter: ms since the epoch (UTC) or NaN (null in JS).
pub(crate) fn value_as_date_ms(doc: &mut BaseDocument, n: NodeId) -> f64 {
    let v = value(doc, n);
    let Some(e) = el(doc, n) else { return f64::NAN };
    let t = input_type(e);
    if !matches!(t, "date" | "month" | "week" | "time") {
        return f64::NAN;
    }
    match t {
        "month" => dates::parse_month(&v).map(|(y, m)| dates::days_from_civil(y, m, 1) as f64 * 86_400_000.0).unwrap_or(f64::NAN),
        _ => dates::to_number(t, &v).unwrap_or(f64::NAN),
    }
}
