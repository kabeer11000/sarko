//! Tests for counter_style.rs and counters.rs.
//!
//! Many expected values are taken from ZeroWeb's formatter tests
//! (crates/engine/src/paint/painter/text/text_list.rs; Copyright 2026 LEI Zongmin, MIT),
//! which in turn take them from the WPT references.

use super::*;
use crate::{Attribute, BaseDocument, DocumentConfig, QualName, UserAgentStylesheet};
use blitz_traits::node_id::NodeId;
use blitz_traits::shell::{ColorScheme, Viewport};
use markup5ever::{LocalName, ns};
use style::values::CustomIdent;

/// Build `html` (well-formed tags, quoted or bare attribute values, text) under `parent`.
/// Enough HTML for these tests; blitz-dom has no parser of its own.
fn build(doc: &mut BaseDocument, parent: NodeId, html: &str) {
    let mut stack = vec![parent];
    let mut rest = html;
    let mut mutator = doc.mutate();
    while !rest.is_empty() {
        if let Some(tail) = rest.strip_prefix("</") {
            rest = &tail[tail.find('>').unwrap() + 1..];
            stack.pop();
        } else if let Some(tail) = rest.strip_prefix('<') {
            let end = tail.find('>').unwrap();
            let mut parts = tail[..end].trim().splitn(2, ' ');
            let tag = parts.next().unwrap();
            let mut attrs = Vec::new();
            let mut a = parts.next().unwrap_or("").trim();
            while !a.is_empty() {
                let name_end = a.find(['=', ' ']).unwrap_or(a.len());
                let key = &a[..name_end];
                a = &a[name_end..];
                let mut value = "";
                if let Some(v) = a.strip_prefix('=') {
                    if let Some(q) = v.chars().next().filter(|c| *c == '\'' || *c == '"') {
                        let close = v[1..].find(q).unwrap() + 1;
                        value = &v[1..close];
                        a = &v[close + 1..];
                    } else {
                        let e = v.find(' ').unwrap_or(v.len());
                        value = &v[..e];
                        a = &v[e..];
                    }
                }
                a = a.trim_start();
                attrs.push(Attribute {
                    name: QualName::new(None, ns!(), LocalName::from(key)),
                    value: value.to_string(),
                });
            }
            let el = mutator.create_element(QualName::new(None, ns!(html), LocalName::from(tag)), attrs);
            mutator.append_children(*stack.last().unwrap(), &[el]);
            stack.push(el);
            rest = &tail[end + 1..];
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let text = mutator.create_text_node(&rest[..end]);
            mutator.append_children(*stack.last().unwrap(), &[text]);
            rest = &rest[end..];
        }
    }
}

/// Element ids under `id` in document order.
pub(crate) fn elements(doc: &BaseDocument, id: NodeId, out: &mut Vec<NodeId>) {
    out.push(id);
    for &c in &doc.nodes[id].children {
        elements(doc, c, out);
    }
}

/// A document with the default UA sheet plus `css`, styled once so the Stylist has
/// collected its `@counter-style` rules.
pub(crate) fn doc_with(css: &str, html_body: &str) -> BaseDocument {
    let mut doc = BaseDocument::new(DocumentConfig {
        viewport: Some(Viewport::new(400, 300, 1.0, ColorScheme::Light)),
        ..Default::default()
    });
    if !css.is_empty() {
        doc.add_user_agent_stylesheet(UserAgentStylesheet::parse(css));
    }
    let root = doc.root_node().id;
    build(&mut doc, root, &format!("<html><body>{html_body}</body></html>"));
    doc.resolve_at_frame_time();
    doc
}

fn name(s: &str) -> CounterStyle {
    CounterStyle::Name(CustomIdent(Atom::from(s)))
}

fn check(doc: &BaseDocument, style: &str, cases: &[(i32, &str)]) {
    let guard = doc.guard.read();
    let styles = CounterStyles { stylist: &doc.stylist, guard: &guard };
    for (v, want) in cases {
        assert_eq!(styles.representation(*v, &name(style)), *want, "{style} {v}");
    }
}

#[test]
fn predefined_numeric_and_alphabetic() {
    let doc = doc_with("", "");
    check(&doc, "decimal", &[(0, "0"), (-12, "-12"), (305, "305")]);
    check(&doc, "decimal-leading-zero", &[(1, "01"), (12, "12"), (-1, "-1")]);
    check(&doc, "lower-alpha", &[(1, "a"), (26, "z"), (27, "aa"), (28, "ab"), (703, "aaa"), (0, "0"), (-3, "-3")]);
    check(&doc, "upper-latin", &[(27, "AA")]);
    check(&doc, "lower-roman", &[(1, "i"), (4, "iv"), (1994, "mcmxciv"), (3999, "mmmcmxcix"), (4000, "4000")]);
    check(&doc, "upper-roman", &[(9, "IX"), (0, "0")]);
    check(&doc, "devanagari", &[(0, "०"), (9, "९"), (10, "१०"), (123, "१२३")]);
    check(&doc, "arabic-indic", &[(0, "\u{660}"), (123, "\u{661}\u{662}\u{663}")]);
    check(&doc, "cjk-decimal", &[(0, "〇"), (9, "九"), (10, "一〇"), (101, "一〇一"), (1002, "一〇〇二")]);
    check(&doc, "lower-greek", &[(1, "α"), (24, "ω"), (25, "αα")]);
}

#[test]
fn predefined_additive() {
    let doc = doc_with("", "");
    check(&doc, "armenian", &[(1, "Ա"), (9, "Թ"), (10, "Ժ"), (11, "ԺԱ"), (43, "ԽԳ"), (99, "ՂԹ"), (7865, "ՒՊԿԵ"), (9999, "ՔՋՂԹ"), (0, "0"), (10000, "10000")]);
    check(&doc, "lower-armenian", &[(1, "ա"), (10, "ժ"), (43, "խգ"), (9999, "քջղթ")]);
    check(&doc, "georgian", &[(1, "ა"), (8, "ჱ"), (9, "თ"), (10, "ი"), (43, "მგ"), (7865, "ჴყჲე"), (9999, "ჰშჟთ"), (10000, "ჵ"), (10001, "ჵა"), (0, "0"), (20000, "20000")]);
    check(&doc, "hebrew", &[(1, "א"), (8, "ח"), (10, "י"), (11, "יא"), (15, "טו"), (16, "טז"), (17, "יז"), (10999, "י\u{5F3}תתקצט"), (0, "0"), (11000, "11000")]);
}

#[test]
fn predefined_fixed() {
    let doc = doc_with("", "");
    check(&doc, "cjk-heavenly-stem", &[(1, "甲"), (10, "癸"), (11, "一一"), (80, "八〇"), (0, "〇")]);
    check(&doc, "cjk-earthly-branch", &[(1, "子"), (12, "亥"), (13, "一三"), (1005, "一〇〇五")]);
}

#[test]
fn longhand_cjk() {
    let doc = doc_with("", "");
    check(&doc, "japanese-informal", &[(0, "〇"), (1, "一"), (10, "十"), (11, "十一"), (100, "百"), (101, "百一"), (999, "九百九十九"), (1000, "千"), (6001, "六千一"), (10000, "一万"), (11000, "一万千"), (12345, "一万二千三百四十五"), (-11, "マイナス十一")]);
    check(&doc, "japanese-formal", &[(0, "零"), (10, "壱拾"), (100, "壱百"), (6001, "六阡壱")]);
    check(&doc, "simp-chinese-informal", &[(0, "零"), (10, "十"), (11, "十一"), (100, "一百"), (101, "一百零一"), (110, "一百一十"), (6001, "六千零一"), (100000001, "一亿零一"), (100000000, "一亿")]);
    check(&doc, "simp-chinese-formal", &[(1, "壹"), (10, "壹拾"), (101, "壹佰零壹"), (222, "贰佰贰拾贰"), (9999, "玖仟玖佰玖拾玖"), (10000, "壹万"), (10001, "壹万零壹"), (-9, "负玖")]);
    check(&doc, "trad-chinese-formal", &[(6001, "陸仟零壹")]);
    check(&doc, "cjk-ideographic", &[(99, "九十九")]);
    check(&doc, "korean-hangul-formal", &[(0, "영"), (10, "일십"), (100, "일백"), (6001, "육천일")]);
    check(&doc, "korean-hanja-informal", &[(1, "一"), (-1, "마이너스 一"), (100, "百"), (10000, "萬"), (10001, "萬 一"), (10010, "萬 十"), (11000, "萬 千"), (100000000, "一億")]);
    check(&doc, "korean-hanja-formal", &[(9999, "九仟九百九拾九"), (10, "壹拾"), (10000, "壹萬"), (10001, "壹萬 壹")]);
}

#[test]
fn ethiopic_numeric() {
    let doc = doc_with("", "");
    check(&doc, "ethiopic-numeric", &[(1, "፩"), (10, "፲"), (100, "፻"), (78010092, "፸፰፻፩፼፺፪"), (0, "0"), (-5, "-5")]);
}

#[test]
fn author_systems() {
    let css = r#"
        @counter-style cyc { system: cyclic; symbols: a b c; }
        @counter-style fix { system: fixed 5; symbols: v w x; }
        @counter-style fix1 { system: fixed; symbols: a b; }
        @counter-style sym { system: symbolic; symbols: "*" "†"; }
        @counter-style alpha { system: alphabetic; symbols: a b; }
        @counter-style num3 { system: numeric; symbols: "0" "1" "2"; pad: 3 "0"; }
        @counter-style negpad { system: numeric; symbols: "0" "1" "2"; negative: "(" ")"; pad: 3 "0"; }
        @counter-style ranged { system: extends upper-roman; range: 1 5; pad: 3 "*"; fallback: lower-alpha; }
        @counter-style dice { system: additive; additive-symbols: 6 \2685, 5 \2684, 4 \2683, 3 \2682, 2 \2681, 1 \2680; }
        @counter-style coarse { system: additive; additive-symbols: 3 "a", 2 "b"; }
        @counter-style zero { system: additive; additive-symbols: 7 \2630, 0 \2637; }
        @counter-style chinese1000 { system: extends simp-chinese-informal; range: 1000 1004; }
        @counter-style loop-a { system: extends loop-b; }
        @counter-style loop-b { system: extends loop-a; }
        @counter-style fb-loop { system: fixed; symbols: x; fallback: fb-loop; }
        @counter-style lower-roman { system: cyclic; symbols: R; }
    "#;
    let doc = doc_with(css, "");
    check(&doc, "cyc", &[(1, "a"), (3, "c"), (4, "a"), (0, "c"), (-1, "b")]);
    check(&doc, "fix", &[(5, "v"), (7, "x"), (8, "8"), (4, "4")]);
    check(&doc, "fix1", &[(1, "a"), (2, "b"), (0, "0"), (-2, "-2")]);
    check(&doc, "sym", &[(1, "*"), (2, "†"), (3, "**"), (4, "††"), (0, "0"), (-2, "-2")]);
    check(&doc, "alpha", &[(1, "a"), (2, "b"), (3, "aa"), (6, "bb"), (0, "0"), (-1, "-1")]);
    check(&doc, "num3", &[(0, "000"), (1, "001"), (4, "011")]);
    check(&doc, "negpad", &[(-2, "(2)"), (0, "000")]);
    // Out of range values use the fallback (no pad: the fallback's own descriptors apply).
    check(&doc, "ranged", &[(4, "*IV"), (5, "**V"), (6, "f"), (0, "0")]);
    check(&doc, "dice", &[(1, "\u{2680}"), (7, "\u{2685}\u{2680}"), (10, "\u{2685}\u{2683}"), (0, "0")]);
    check(&doc, "coarse", &[(2, "b"), (3, "a"), (5, "ab"), (1, "1"), (4, "4")]);
    check(&doc, "zero", &[(0, "\u{2637}"), (7, "\u{2630}")]);
    check(&doc, "chinese1000", &[(1000, "一千"), (1004, "一千零四"), (999, "999")]);
    // Cycles resolve to decimal; author rules override predefined names.
    check(&doc, "loop-a", &[(12, "12")]);
    check(&doc, "fb-loop", &[(5, "5")]);
    check(&doc, "lower-roman", &[(2, "R")]);
    // Unknown names are decimal.
    check(&doc, "no-such-style", &[(7, "7")]);
}

#[test]
fn markers_carry_prefix_and_suffix() {
    let css = r#"@counter-style paren { system: extends decimal; prefix: "("; suffix: ") "; }"#;
    let doc = doc_with(css, "");
    let guard = doc.guard.read();
    let styles = CounterStyles { stylist: &doc.stylist, guard: &guard };
    assert_eq!(styles.marker(3, &name("paren")).as_deref(), Some("(3) "));
    assert_eq!(styles.marker(3, &name("decimal")).as_deref(), Some("3. "));
    assert_eq!(styles.marker(3, &name("disc")).as_deref(), Some("\u{2022} "));
    assert_eq!(styles.marker(2, &name("japanese-informal")).as_deref(), Some("二、"));
    assert_eq!(styles.marker(1, &name("korean-hangul-formal")).as_deref(), Some("일, "));
    assert_eq!(styles.marker(1, &CounterStyle::None), None);
}

/// The list item markers of `body`, in document order.
fn markers(body: &str) -> Vec<String> {
    markers_with("", body)
}

fn markers_with(css: &str, body: &str) -> Vec<String> {
    let doc = doc_with(css, body);
    let mut ids = Vec::new();
    elements(&doc, doc.root_node().id, &mut ids);
    ids.iter()
        .filter_map(|id| doc.scratch.counters.markers.get(id))
        .map(|m| match m {
            Some(crate::node::Marker::String(s)) => s.clone(),
            Some(crate::node::Marker::Char(c)) => c.to_string(),
            None => String::new(),
        })
        .collect()
}

#[test]
fn list_item_counter_follows_html_attributes() {
    assert_eq!(markers("<ol><li>a</li><li>b</li><li>c</li></ol>"), ["1. ", "2. ", "3. "]);
    assert_eq!(markers("<ol start=3><li>C</li><li>D</li><li value=10>J</li><li>K</li></ol>"), ["3. ", "4. ", "10. ", "11. "]);
    assert_eq!(markers("<ol start=-2><li></li><li></li><li value=-5></li><li></li></ol>"), ["-2. ", "-1. ", "-5. ", "-4. "]);
    assert_eq!(markers("<ol reversed><li></li><li></li><li></li></ol>"), ["3. ", "2. ", "1. "]);
    assert_eq!(markers("<ol reversed start=5><li></li><li></li><li></li></ol>"), ["5. ", "4. ", "3. "]);
    assert_eq!(markers("<ol reversed start=10><li></li><li value=4></li><li></li></ol>"), ["10. ", "4. ", "3. "]);
    // A `value` pins a reversed list's count: the items before it count down to it.
    assert_eq!(markers("<ol reversed><li></li><li value=6></li><li></li></ol>"), ["7. ", "6. ", "5. "]);
    // li-value-reversed-0xx.html: the start counts all increments and stops at a set.
    assert_eq!(markers("<ol reversed><li></li><div style='counter-increment: list-item -1'></div><li></li></ol>"), ["3. ", "1. "]);
    assert_eq!(markers("<ol reversed><li style='counter-increment: list-item -2'></li><li></li><li></li></ol>"), ["3. ", "2. ", "1. "]);
    assert_eq!(markers("<ol reversed><li></li><div style='counter-increment: list-item 1'></div><li></li></ol>"), ["1. ", "1. "]);
    assert_eq!(
        markers("<ol reversed><li></li><li></li><li style='counter-set: list-item 7'></li><li style='counter-increment: list-item -1'></li><li style='counter-set: list-item 10; counter-increment: list-item 1'></li><li></li></ol>"),
        ["9. ", "8. ", "7. ", "6. ", "10. ", "9. "]
    );
    assert_eq!(markers("<ol reversed><li></li><li></li><li style='counter-increment: list-item -2'></li></ol>"), ["5. ", "4. ", "2. "]);
    assert_eq!(
        markers("<ol reversed><li>a<div style='counter-increment: list-item -1'></div><ol reversed><li></li><div style='counter-set: list-item 3'></div><li></li></ol></li><li></li></ol>"),
        ["3. ", "4. ", "2. ", "1. "]
    );
    assert_eq!(markers("<ol reversed><li></li><div style='counter-increment: list-item 1; counter-set: list-item 1'></div><li></li></ol>"), ["0. ", "0. "]);
    assert_eq!(markers("<ol reversed><li></li><li value=3 style='counter-increment: list-item -2'></li><li></li></ol>"), ["5. ", "3. ", "2. "]);
    // li-list-item-counter-005.html: other elements may increment and set list-item.
    assert_eq!(
        markers("<ol><li>One<div style='counter-increment: list-item 1'></div><ol><li>One<div style='counter-set: list-item -3'></div></li><li>Minus Two</li></ol></li><li>Three</li></ol>"),
        ["1. ", "1. ", "-2. ", "3. "]
    );
    // Nested lists start their own list-item counter; the outer one continues after.
    assert_eq!(markers("<ol><li>a<ol><li>x</li><li>y</li></ol></li><li>b</li></ol>"), ["1. ", "1. ", "2. ", "2. "]);
    // display:none items generate no counter.
    assert_eq!(markers("<ol><li>a</li><li style='display:none'>b</li><li>c</li></ol>"), ["1. ", "2. "]);
    // Any list item counts, not only <li> in <ol>.
    assert_eq!(markers("<div style='display:list-item;list-style-type:lower-alpha'></div><div style='display:list-item;list-style-type:lower-alpha'></div>"), ["a. ", "b. "]);
    assert_eq!(markers("<ul><li>a</li></ul>"), ["\u{2022}"]);
}

#[test]
fn list_style_uses_counter_style_rules() {
    let css = "@counter-style thumbs { system: cyclic; symbols: \"T\"; suffix: \" \"; } ol { list-style-type: thumbs }";
    assert_eq!(markers_with(css, "<ol><li></li><li></li></ol>"), ["T ", "T "]);
    let css = "ol { list-style-type: symbols(cyclic \"*\" \"+\") }";
    assert_eq!(markers_with(css, "<ol><li></li><li></li><li></li></ol>"), ["* ", "+ ", "* "]);
    let css = "ol { list-style-type: \"> \" }";
    assert_eq!(markers_with(css, "<ol><li></li></ol>"), ["> "]);
}

/// The generated text of every ::before/::after that uses counters, in document order.
fn pseudo_texts(css: &str, body: &str) -> Vec<String> {
    let doc = doc_with(css, body);
    let mut ids = Vec::new();
    elements(&doc, doc.root_node().id, &mut ids);
    let mut out = Vec::new();
    for id in ids {
        for after in [false, true] {
            if let Some(t) = doc.scratch.counters.pseudo_text.get(&(id, after)) {
                out.push(t.iter().map(|piece| match piece {
                    crate::layout::counters::Piece::Text(s) => s.as_str(),
                    crate::layout::counters::Piece::Image(_) => "",
                }).collect());
            }
        }
    }
    out
}

#[test]
fn counter_and_counters_in_content() {
    let css = "body { counter-reset: c } p { counter-increment: c } p::before { content: counter(c) '.' }";
    assert_eq!(pseudo_texts(css, "<p></p><p></p><p></p>"), ["1.", "2.", "3."]);

    // Nested scopes with counters().
    let css = "ol { counter-reset: item; list-style: none } li { counter-increment: item }
               li::before { content: counters(item, '.') ' ' }";
    assert_eq!(
        pseudo_texts(css, "<ol><li>a<ol><li>x</li><li>y</li></ol></li><li>b</li></ol>"),
        ["1 ", "1.1 ", "1.2 ", "2 "]
    );

    // counter-set, styles, and a counter used before any reset (instantiated at 0).
    let css = "p::before { content: counter(n, lower-roman) } p { counter-increment: n } .s { counter-set: n 9 }";
    assert_eq!(pseudo_texts(css, "<p></p><p class=s></p><p></p>"), ["i", "ix", "x"]);
    let css = "p::after { content: counter(never) }";
    assert_eq!(pseudo_texts(css, "<p></p>"), ["0"]);

    // A sibling's reset is inherited by following siblings; display:none generates nothing.
    let css = ".r { counter-reset: k 5 } .i { counter-increment: k } .i::before { content: counter(k) }";
    assert_eq!(pseudo_texts(css, "<div class=r></div><div class=i></div><div class=i style='display:none'></div><div class=i></div>"), ["6", "7"]);

    // Counters used without a reset live at the document level, so display:contents
    // wrappers do not split them (counter-order-display-contents.html).
    let css = ".c { counter-increment: s } .c::before { content: counter(s) }";
    assert_eq!(pseudo_texts(css, "<div style='display:contents'><div class=c></div></div><div style='display:contents'><div class=c></div></div>"), ["1", "2"]);

    // The implicit list-item counter is readable from content.
    let css = "li::before { content: counter(list-item) ')' } ol { list-style: none }";
    assert_eq!(pseudo_texts(css, "<ol start=4><li></li><li></li></ol>"), ["4)", "5)"]);
}
