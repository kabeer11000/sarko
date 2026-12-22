//! Text control selection (HTML "APIs for the text control selections"): selectionStart/End/
//! Direction, setSelectionRange, setRangeText, select() and the value setter's cursor move for
//! <input> and <textarea>. forms.js checks applicability, converts arguments, throws, and fires
//! `select` / `selectionchange`; the ops here return whether the selection changed.
//!
//! The control's Blitz editor (parley PlainEditor, in the tab arena) is the one source of truth
//! for value and selection, so script, caret moves, typing and IME all see the same state and it
//! hibernates with the page. Controls without an editor yet (disconnected, not laid out,
//! display:none) get one on demand; layout keeps an existing editor (blitz-dom construct.rs
//! `create_text_editor`). Offsets are UTF-16 code units in JS, bytes in the editor.
//!
//! A parley selection has no direction of its own: anchor after focus is "backward". A collapsed
//! selection can still be "backward" per spec; `FormsState::back` remembers the byte index of
//! such a caret and is ignored once the caret has moved. "none" is reported as "forward" (the
//! spec's choice for platforms without "none", as Chrome and Firefox do on Windows).
//! ponytail: parley snaps offsets to grapheme cluster starts, so a range inside a combining
//! sequence or an emoji ZWJ sequence moves to the cluster start; storing raw offsets beside
//! the editor is the upgrade if a site needs it.

use super::FormsState;
use crate::editing::dom::{byte_of, u16len};
use blitz_dom::node::{SpecialElementData, TextInputData};
use blitz_dom::{BaseDocument, NodeId};

/// (start, end, backward) in UTF-16 code units.
pub(crate) type Sel = (usize, usize, bool);

fn editor(doc: &BaseDocument, id: NodeId) -> Option<&TextInputData> {
    doc.get_node(id)?.element_data()?.text_input_data()
}

/// Single-line API value: newlines stripped (the value sanitization of text-like inputs).
fn one_line(s: &str) -> String {
    s.chars().filter(|&c| c != '\n' && c != '\r').collect()
}

/// Textarea API value: CRLF and CR normalized to LF.
fn lf(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// A textarea whose value is not dirty follows its child text (HTML "child text content change
/// steps"); the cursor offsets stay, clamped. ponytail: applied when script reads the value or
/// selection, not when the children change, so a non-dirty textarea repaints the old text
/// until then; a hook in blitz-dom's mutator for children of textareas is the upgrade.
pub(crate) fn sync_textarea(doc: &mut BaseDocument, id: NodeId) {
    let Some(n) = doc.get_node(id) else { return };
    let Some(t) = n.element_data().filter(|e| &*e.name.local == "textarea").and_then(|e| e.text_input_data()) else { return };
    if t.dirty {
        return;
    }
    let text = lf(&n.text_content());
    if t.editor.raw_text() == text {
        return;
    }
    if let Some(t) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()).and_then(|e| e.text_input_data_mut()) {
        t.editor.set_text(&text);
    }
    doc.mutate().set_text_control_value(id, &text, false); // unchanged text: relayout, redraw
}

/// Make sure `id` has an editor. False if it is not an <input>/<textarea> or already holds other
/// special data (checkbox, file, ...).
pub(crate) fn ensure(doc: &mut BaseDocument, id: NodeId) -> bool {
    let (multiline, text) = {
        let Some(n) = doc.get_node(id) else { return false };
        let Some(e) = n.element_data() else { return false };
        match (&e.special_data, &*e.name.local) {
            (SpecialElementData::TextInput(_), _) => (false, None),
            (SpecialElementData::None, "textarea") => (true, Some(lf(&n.text_content()))),
            (SpecialElementData::None, "input") => (false, Some(one_line(super::submit::at(e, "value").unwrap_or("")))),
            _ => return false,
        }
    };
    let Some(text) = text else {
        sync_textarea(doc, id);
        return true;
    };
    let mut t = TextInputData::new(multiline);
    t.editor.set_text(&text);
    if let Some(e) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
        e.special_data = SpecialElementData::TextInput(t);
    }
    true
}

/// The current selection, or None if `id` has no editor.
pub(crate) fn get(doc: &BaseDocument, s: Option<&FormsState>, id: NodeId) -> Option<Sel> {
    let t = editor(doc, id)?;
    let sel = t.editor.raw_selection();
    let text = t.editor.raw_text();
    let (a, f) = (sel.anchor().index(), sel.focus().index());
    let back = if a == f { s.and_then(|s| s.back.get(&id.as_u64())) == Some(&f) } else { f < a };
    let r = sel.text_range();
    Some((u16len(&text[..r.start.min(text.len())]), u16len(&text[..r.end.min(text.len())]), back))
}

/// Set the selection range (spec "set the selection range"): offsets clamped to the length,
/// start clamped to end. The editor must exist (`ensure`).
fn put(doc: &mut BaseDocument, s: &mut FormsState, id: NodeId, start: usize, end: usize, back: bool) {
    let Some(t) = editor(doc, id) else { return };
    let text = t.editor.raw_text();
    let end = end.min(u16len(text));
    let start = start.min(end);
    let (sb, eb) = (byte_of(text, start), byte_of(text, end));
    let (a, f) = if back { (eb, sb) } else { (sb, eb) };
    doc.with_text_input(id, |mut d| d.select_byte_range(a, f));
    if back && a == f {
        s.back.insert(id.as_u64(), f);
    } else {
        s.back.remove(&id.as_u64());
    }
}

/// setSelectionRange / selectionStart / selectionEnd / selectionDirection / select().
/// Returns whether the selection (or its direction) changed.
pub(crate) fn set(doc: &mut BaseDocument, s: &mut FormsState, id: NodeId, start: usize, end: usize, back: bool) -> bool {
    if !ensure(doc, id) {
        return false;
    }
    let before = get(doc, Some(s), id);
    put(doc, s, id, start, end, back);
    get(doc, Some(s), id) != before
}

/// Script's change of the value: blitz-dom's `set_text_control_value` (dirty flag, cursor to the
/// end when the text changed, relayout and redraw). Callers set the selection after.
fn set_text(doc: &mut BaseDocument, id: NodeId, text: &str) {
    doc.mutate().set_text_control_value(id, text, true);
}

/// The value IDL setter (`dirty`) or the reset algorithm (not `dirty`), sanitized: newlines
/// stripped for inputs, CRLF/CR normalized for textareas. On a change the cursor moves to the
/// end, the selection collapses and the direction resets (HTML value mode "value"); undo steps
/// are forgotten. False if `id` is not a text control (the setter then writes the attribute).
pub(crate) fn set_value(doc: &mut BaseDocument, s: &mut FormsState, id: NodeId, value: &str, dirty: bool) -> bool {
    let multiline = doc.get_node(id).and_then(|n| n.element_data()).map(|e| &*e.name.local == "textarea");
    let value = if multiline == Some(true) { lf(value) } else { one_line(value) };
    if !doc.mutate().set_text_control_value(id, &value, dirty) {
        return false;
    }
    s.undo.remove(&id.as_u64());
    s.back.remove(&id.as_u64());
    true
}

/// setRangeText mode.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Mode {
    Preserve,
    Select,
    Start,
    End,
}

/// The new selection after replacing UTF-16 range [start, end) of a value with `repl_len` units
/// (setRangeText steps 9-11). `sel` is the old (start, end).
pub(crate) fn range_text_selection(sel: (usize, usize), start: usize, end: usize, repl_len: usize, mode: Mode) -> (usize, usize) {
    let new_end = start + repl_len;
    match mode {
        Mode::Select => (start, new_end),
        Mode::Start => (start, start),
        Mode::End => (new_end, new_end),
        Mode::Preserve => {
            let delta = repl_len as isize - (end - start) as isize;
            let fix = |p: usize, inside: usize| {
                if p > end {
                    (p as isize + delta) as usize
                } else if p > start {
                    inside
                } else {
                    p
                }
            };
            (fix(sel.0, start), fix(sel.1, new_end))
        }
    }
}

/// setRangeText(replacement, start?, end?, mode?): `range` None = the current selection.
/// forms.js has already thrown IndexSizeError for start > end. Returns whether the selection
/// changed.
pub(crate) fn range_text(doc: &mut BaseDocument, s: &mut FormsState, id: NodeId, repl: &str, range: Option<(usize, usize)>, mode: Mode) -> bool {
    if !ensure(doc, id) {
        return false;
    }
    let Some(before) = get(doc, Some(s), id) else { return false };
    let Some(t) = editor(doc, id) else { return false };
    let repl = if t.is_multiline { lf(repl) } else { one_line(repl) };
    let text = t.editor.raw_text().to_string();
    let len = u16len(&text);
    let (start, end) = range.unwrap_or((before.0, before.1));
    let (start, end) = (start.min(len), end.min(len));
    let new = format!("{}{}{}", &text[..byte_of(&text, start)], repl, &text[byte_of(&text, end.max(start))..]);
    set_text(doc, id, &new);
    let (a, b) = range_text_selection((before.0, before.1), start, end.max(start), u16len(&repl), mode);
    put(doc, s, id, a, b, false);
    get(doc, Some(s), id) != Some(before)
}

/// An undo/redo entry: the value and selection before an edit.
pub(crate) type Snap = (String, Sel);

/// execCommand in a focused text control (forms.js `textctl`): "delete", "forwarddelete",
/// "undo", "redo", anything else inserts `text` over the selection. Returns
/// Some(selection changed) when the value changed, None when nothing happened. Each edit is one
/// undo step; the value setter forgets them (`set_value`).
/// ponytail: only script edits are undoable; Blitz's own typing does not record steps (an
/// undo stack inside blitz-dom's keyboard path is the upgrade for Ctrl+Z).
pub(crate) fn edit(doc: &mut BaseDocument, s: &mut FormsState, id: NodeId, cmd: &str, text: &str) -> Option<bool> {
    if !ensure(doc, id) {
        return None;
    }
    let before = get(doc, Some(s), id)?;
    let t = editor(doc, id)?;
    let old = t.editor.raw_text().to_string();
    let text = if t.is_multiline { lf(text) } else { one_line(text) };
    let key = id.as_u64();
    if cmd == "undo" || cmd == "redo" {
        let stacks = s.undo.entry(key).or_default();
        let (from, to) = if cmd == "undo" { (&mut stacks.0, &mut stacks.1) } else { (&mut stacks.1, &mut stacks.0) };
        let (value, sel) = from.pop()?;
        to.push((old, before));
        set_text(doc, id, &value);
        put(doc, s, id, sel.0, sel.1, sel.2);
    } else {
        doc.with_text_input(id, |mut d| match cmd {
            "delete" => d.backdelete(),
            "forwarddelete" => d.delete(),
            _ => d.insert_or_replace_selection(&text),
        });
        s.back.remove(&key);
        let new = editor(doc, id)?.editor.raw_text().to_string();
        if new == old {
            return None;
        }
        set_text(doc, id, &new); // unchanged text: only the dirty flag, relayout, redraw
        let stacks = s.undo.entry(key).or_default();
        stacks.0.push((old, before));
        stacks.1.clear();
    }
    Some(get(doc, Some(s), id) != Some(before))
}

/// Whether `edit(.., "undo" | "redo", ..)` would do something.
pub(crate) fn can(s: Option<&FormsState>, id: NodeId, redo: bool) -> bool {
    s.and_then(|s| s.undo.get(&id.as_u64())).is_some_and(|u| !if redo { &u.1 } else { &u.0 }.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_text_modes() {
        // "0123456789", selection 2..6, replace 3..5 with "abcd" (delta +2).
        let r = |m| range_text_selection((2, 6), 3, 5, 4, m);
        assert_eq!(r(Mode::Select), (3, 7));
        assert_eq!(r(Mode::Start), (3, 3));
        assert_eq!(r(Mode::End), (7, 7));
        // start 2 is before the range (kept), end 6 is after it (shifted).
        assert_eq!(r(Mode::Preserve), (2, 8));
        // Selection inside the replaced range: start -> range start, end -> new end.
        assert_eq!(range_text_selection((4, 4), 3, 5, 1, Mode::Preserve), (3, 4));
        assert_eq!(range_text_selection((4, 5), 3, 6, 0, Mode::Preserve), (3, 3));
        // Empty value, empty range at 0: an empty selection at 0 stays.
        assert_eq!(range_text_selection((0, 0), 0, 0, 3, Mode::Preserve), (0, 0));
    }
}
