//! HTML form control value model (stream wpt-html): the input/textarea value with its dirty
//! value flag, value sanitization per input type, the "update an input element's type" steps,
//! checkedness with the dirty checkedness flag, the text control selection APIs
//! (selectionStart/End/Direction, setSelectionRange, select, setRangeText), and
//! valueAsNumber / valueAsDate.
//! https://html.spec.whatwg.org/multipage/input.html,
//! https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#textFieldSelection
//!
//! State lives in blitz-dom `ElementData::sarko_control` (tab arena; cloned with the node).
//! Blitz's text editor (inputs and textareas that were laid out) only displays the value: a
//! value set here is pushed into it, and a user edit (editor text that differs from what was
//! pushed) becomes the value with the dirty flag set.

use super::dates;
use crate::engine::Root;
use crate::js::{Arg, Ret};
use blitz_dom::node::SarkoControl;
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

fn el(doc: &BaseDocument, n: NodeId) -> Option<&ElementData> {
    doc.get_node(n)?.element_data()
}

fn ctl(doc: &mut BaseDocument, n: NodeId) -> Option<&mut SarkoControl> {
    Some(doc.get_node_mut(n)?.element_data_mut()?.sarko_control.get_or_insert_default())
}

fn is_textarea(e: &ElementData) -> bool {
    e.name.local == local_name!("textarea")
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
        "color" => {
            let ok = v.len() == 7 && v.starts_with('#') && v[1..].bytes().all(|b| b.is_ascii_hexdigit());
            if ok { v.to_ascii_lowercase() } else { "#000000".into() }
        }
        "date" => if dates::parse_date(v).is_some() { v.to_string() } else { String::new() },
        "month" => if dates::parse_month(v).is_some() { v.to_string() } else { String::new() },
        "week" => if dates::parse_week(v).is_some() { v.to_string() } else { String::new() },
        "time" => if dates::parse_time(v).is_some() { v.to_string() } else { String::new() },
        "datetime-local" => dates::parse_local(v).map(|(d, ms)| dates::fmt_local(d, ms)).unwrap_or_default(),
        _ => v.to_string(),
    }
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

/// What the editor should show: the explicit value, else the default.
fn shown(doc: &BaseDocument, n: NodeId) -> String {
    let Some(e) = el(doc, n) else { return String::new() };
    if let Some(v) = e.sarko_control.as_ref().and_then(|c| c.value.clone()) {
        return v;
    }
    if is_textarea(e) { doc.get_node(n).map(|x| x.text_content()).unwrap_or_default() } else { e.attr(local_name!("value")).unwrap_or("").to_string() }
}

/// An edit the user made in Blitz's editor (typing, paste, drop) becomes the value.
fn adopt_user_edit(doc: &mut BaseDocument, n: NodeId) {
    let Some(text) = doc.sarko_editor_text(n).map(str::to_string) else { return };
    if text != shown(doc, n) {
        if let Some(c) = ctl(doc, n) {
            c.value = Some(text);
            c.dirty = true;
            c.user_edit = true;
        }
    }
}

/// The element's value (input: sanitized; textarea: the API value, newlines normalized),
/// persisting a pending user edit.
pub(crate) fn value(doc: &mut BaseDocument, n: NodeId) -> String {
    adopt_user_edit(doc, n);
    current_value(doc, n)
}

/// The element's value without touching state (form submission, src/forms/submit.rs).
pub(crate) fn current_value(doc: &BaseDocument, n: NodeId) -> String {
    let Some(e) = el(doc, n) else { return String::new() };
    let edited = doc.sarko_editor_text(n).filter(|t| *t != shown(doc, n));
    if is_textarea(e) {
        return normalize_newlines(&edited.map_or_else(|| shown(doc, n), str::to_string));
    }
    if let Some(t) = edited {
        return t.to_string();
    }
    match e.sarko_control.as_ref().and_then(|c| c.value.as_deref()) {
        Some(v) => v.to_string(),
        None => sanitize(input_type(e), e.attr(local_name!("value")).unwrap_or(""), e),
    }
}

fn normalize_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

fn len16(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

/// Byte offset of UTF-16 offset `o` in `s` (clamped).
fn byte_at(s: &str, o: u32) -> usize {
    let mut u = 0u32;
    for (i, c) in s.char_indices() {
        if u >= o {
            return i;
        }
        u += c.len_utf16() as u32;
    }
    s.len()
}

fn utf16_at(s: &str, b: usize) -> u32 {
    s.get(..b.min(s.len())).map_or(len16(s), len16)
}

/// Set the value (IDL setter, value mode): https://html.spec.whatwg.org/#dom-input-value-value
/// and the textarea value setter.
fn set_value(doc: &mut BaseDocument, n: NodeId, v: &str) {
    let old = value(doc, n);
    let Some(e) = el(doc, n) else { return };
    let new = if is_textarea(e) { normalize_newlines(v) } else { sanitize(input_type(e), v, e) };
    let changed = new != old;
    let len = len16(&new);
    if let Some(c) = ctl(doc, n) {
        c.value = Some(new.clone());
        c.dirty = true;
        c.user_edit = false;
        if changed {
            (c.sel_start, c.sel_end, c.sel_dir) = (len, len, 0);
        }
    }
    let end = new.len();
    doc.sarko_editor_set(n, Some(&new), changed.then_some((end, end)));
}

/// The selection, clamped to the relevant value: (start, end, direction). A focused control
/// with an editor reports the editor's (user-moved) selection.
fn selection(doc: &mut BaseDocument, n: NodeId) -> (u32, u32, u8) {
    let v = value(doc, n);
    let len = len16(&v);
    let focused = doc.get_focussed_node_id() == Some(n);
    let from_editor = if focused { doc.sarko_editor_selection(n).zip(doc.sarko_editor_text(n).map(str::to_string)) } else { None };
    let Some(c) = ctl(doc, n) else { return (0, 0, 0) };
    if let Some(((a, f), text)) = from_editor {
        let (a, f) = (utf16_at(&text, a), utf16_at(&text, f));
        let (s, e) = (a.min(f), a.max(f));
        if (s, e) != (c.sel_start.min(len), c.sel_end.min(len)) {
            c.sel_dir = if a > f { 2 } else if c.sel_dir == 2 { 1 } else { c.sel_dir };
            (c.sel_start, c.sel_end) = (s, e);
        }
    }
    (c.sel_start.min(len), c.sel_end.min(len), c.sel_dir)
}

/// https://html.spec.whatwg.org/#set-the-selection-range: true when the selection changed
/// (extent or direction), so the caller queues a `select` event.
fn set_selection_range(doc: &mut BaseDocument, n: NodeId, start: f64, end: f64, dir: &str) -> bool {
    let v = value(doc, n);
    let len = len16(&v) as f64;
    let clamp = |x: f64| if x.is_nan() { 0.0 } else { x.clamp(0.0, len) } as u32;
    let (mut s, e) = (clamp(start), clamp(end));
    if e <= s {
        s = e;
    }
    let d = match dir {
        "forward" => 1,
        "backward" => 2,
        _ => 0,
    };
    let old = selection(doc, n);
    let Some(c) = ctl(doc, n) else { return false };
    (c.sel_start, c.sel_end, c.sel_dir) = (s, e, d);
    let (a, f) = if d == 2 { (e, s) } else { (s, e) };
    if let Some(text) = doc.sarko_editor_text(n).map(str::to_string) {
        doc.sarko_editor_set(n, None, Some((byte_at(&text, a), byte_at(&text, f))));
    }
    old != (s, e, d)
}

/// https://html.spec.whatwg.org/#dom-textarea/input-setrangetext
fn set_range_text(doc: &mut BaseDocument, n: NodeId, text: &str, range: Option<(f64, f64)>, mode: &str) -> Result<bool, &'static str> {
    let (sel_s, sel_e, _) = selection(doc, n);
    let (start, end) = range.unwrap_or((sel_s as f64, sel_e as f64));
    if start > end {
        return Err("IndexSizeError");
    }
    let v = value(doc, n);
    let units: Vec<u16> = v.encode_utf16().collect();
    let len = units.len() as f64;
    let (start, end) = (start.min(len) as usize, end.min(len) as usize);
    let rep: Vec<u16> = text.encode_utf16().collect();
    let mut out = units[..start].to_vec();
    out.extend_from_slice(&rep);
    out.extend_from_slice(&units[end..]);
    let new_value = String::from_utf16_lossy(&out);
    let new_len = rep.len();
    let new_end = start + new_len;
    let (mut ss, mut se) = (sel_s as usize, sel_e as usize);
    match mode {
        "select" => (ss, se) = (start, new_end),
        "start" => (ss, se) = (start, start),
        "end" => (ss, se) = (new_end, new_end),
        _ => {
            let delta = new_len as isize - (end - start) as isize;
            if ss > end {
                ss = (ss as isize + delta) as usize;
            } else if ss > start {
                ss = start;
            }
            if se > end {
                se = (se as isize + delta) as usize;
            } else if se > start {
                se = new_end;
            }
        }
    }
    // The value changes without the setter's cursor move; the dirty flag is set.
    if let Some(c) = ctl(doc, n) {
        c.value = Some(new_value.clone());
        c.dirty = true;
        c.user_edit = false;
    }
    doc.sarko_editor_set(n, Some(&new_value), None);
    Ok(set_selection_range(doc, n, ss as f64, se as f64, "none"))
}

/// https://html.spec.whatwg.org/#input-type-change: called with the old type after the type
/// attribute changed.
pub(crate) fn type_changed(r: &mut Root, n: NodeId, old_t: &'static str) {
    let doc: &mut BaseDocument = &mut r.doc;
    let Some(e) = el(doc, n) else { return };
    let new_t = input_type(e);
    if new_t == old_t {
        return;
    }
    let (old_m, new_m) = (mode(old_t), mode(new_t));
    let explicit = e.sarko_control.as_ref().and_then(|c| c.value.clone());
    if old_m == Mode::Value && matches!(new_m, Mode::Default | Mode::DefaultOn) {
        // Step 1: the value becomes the value content attribute.
        let v = explicit.unwrap_or_else(|| sanitize(old_t, e.attr(local_name!("value")).unwrap_or(""), e));
        if !v.is_empty() {
            crate::jsdom::set_attr(r, n, "value", &v);
        }
    } else if old_m != Mode::Value && new_m == Mode::Value {
        // Step 2: back to the value content attribute, dirty value flag false.
        if let Some(c) = ctl(doc, n) {
            c.value = None;
            c.dirty = false;
        }
    } else if old_m != Mode::Filename && new_m == Mode::Filename {
        if let Some(c) = ctl(doc, n) {
            c.value = Some(String::new());
        }
    } else if old_m == Mode::Value && new_m == Mode::Value {
        // The current value carries over (sanitized for the old type), then step 6.
        let v = explicit.unwrap_or_else(|| sanitize(old_t, e.attr(local_name!("value")).unwrap_or(""), e));
        let Some(e) = el(doc, n) else { return };
        let v = sanitize(new_t, &v, e);
        if let Some(c) = ctl(doc, n) {
            c.value = Some(v.clone());
        }
        doc.sarko_editor_set(n, Some(&v), None);
    }
    // Steps 7-9: a control that becomes selectable starts with the cursor at the start.
    if !selection_applies(old_t) && selection_applies(new_t) {
        if let Some(c) = ctl(&mut r.doc, n) {
            (c.sel_start, c.sel_end, c.sel_dir) = (0, 0, 0);
        }
    }
}

/// The form reset algorithm for one control (https://html.spec.whatwg.org/#concept-form-reset-control).
fn reset(doc: &mut BaseDocument, n: NodeId) {
    let Some(e) = doc.get_node_mut(n).and_then(|x| x.element_data_mut()) else { return };
    e.sarko_control = None;
    e.sarko_checked_attr_changed(e.has_attr(local_name!("checked")));
    let v = shown(doc, n);
    doc.sarko_editor_set(n, Some(&v), None);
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
fn step(doc: &mut BaseDocument, n: NodeId, count: f64, down: bool) -> Result<(), &'static str> {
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
    set_value(doc, n, &s);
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

/// Ops 1182-1191 (node first):
/// 1182 value -> string, or null in filename mode (forms.js answers);
/// 1183 (v) set value -> false in filename mode; default modes set the value attribute;
/// 1184 selection -> [start, end, direction] or null when it does not apply;
/// 1185 (start, end, dir) setSelectionRange -> changed, throws when it does not apply;
/// 1186 select() -> changed; 1187 (text, start, end, mode, nargs) setRangeText -> changed;
/// 1188 reset; 1189 (on, dirty) set checkedness; 1190 valueAsNumber get;
/// 1191 (n, kind) valueAsNumber / valueAsDate (kind 1) set -> error name or "";
/// 1192 valueAsDate get -> ms or NaN; 1193 the value was last changed by a user edit;
/// 1194 (n, down) stepUp / stepDown -> error name or "".
pub fn native(p: *mut Root, op: i32, a: &[Arg]) -> Ret {
    let r = super::root(p);
    let Some(n) = op_node(r, a) else { return Ret::Null };
    let doc: &mut BaseDocument = &mut r.doc;
    let (t, textarea) = el(doc, n).map(|e| (input_type(e), is_textarea(e))).unwrap();
    let m = if textarea { Mode::Value } else { mode(t) };
    let s = |i: usize| a.get(i).map(|x| x.string()).unwrap_or_default();
    // Null: the API does not apply (forms.js throws the InvalidStateError DOMException).
    let not_applicable = || Ret::Null;
    match op {
        1182 => match m {
            Mode::Value => Ret::Str(value(doc, n)),
            Mode::Default => Ret::Str(el(doc, n).and_then(|e| e.attr(local_name!("value"))).unwrap_or("").to_string()),
            Mode::DefaultOn => Ret::Str(el(doc, n).and_then(|e| e.attr(local_name!("value"))).unwrap_or("on").to_string()),
            Mode::Filename => Ret::Null,
        },
        1183 => match m {
            Mode::Value => {
                set_value(doc, n, &s(1));
                r.js.dirty = true;
                Ret::Bool(true)
            }
            Mode::Default | Mode::DefaultOn => {
                crate::jsdom::set_attr(r, n, "value", &s(1));
                Ret::Bool(true)
            }
            Mode::Filename => Ret::Bool(false),
        },
        1184 if textarea || selection_applies(t) => {
            let (st, en, d) = selection(doc, n);
            Ret::List(vec![st as f64, en as f64, d as f64])
        }
        1184 => Ret::Null,
        1185 if textarea || selection_applies(t) => Ret::Bool(set_selection_range(doc, n, num(a, 1), num(a, 2), &s(3))),
        1185 => not_applicable(),
        1186 => {
            // select(): input types without selectable text (color, file, ...) do nothing.
            if textarea || selection_applies(t) || matches!(t, "email" | "number") {
                Ret::Bool(set_selection_range(doc, n, 0.0, f64::INFINITY, "none"))
            } else {
                Ret::Bool(false)
            }
        }
        1187 if textarea || selection_applies(t) => {
            let range = (num(a, 5) >= 3.0).then(|| (num(a, 2), num(a, 3)));
            let mode = if num(a, 5) >= 4.0 { s(4) } else { "preserve".to_string() };
            let r2 = set_range_text(doc, n, &s(1), range, &mode);
            r.js.dirty = true;
            match r2 {
                Ok(changed) => Ret::Bool(changed),
                Err(name) => Ret::Str(name.into()),
            }
        }
        1187 => not_applicable(),
        1188 => {
            reset(doc, n);
            r.js.dirty = true;
            Ret::Undef
        }
        1189 => {
            doc.sarko_set_checked(n, num(a, 1) != 0.0, num(a, 2) != 0.0);
            r.js.dirty = true;
            Ret::Undef
        }
        1194 => match step(doc, n, num(a, 1), num(a, 2) != 0.0) {
            Ok(()) => {
                r.js.dirty = true;
                Ret::Str(String::new())
            }
            Err(e) => Ret::Str(e.into()),
        },
        1193 => {
            adopt_user_edit(doc, n);
            Ret::Bool(el(doc, n).and_then(|e| e.sarko_control.as_ref()).is_some_and(|c| c.dirty && c.user_edit))
        }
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
            set_value(doc, n, &v);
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
