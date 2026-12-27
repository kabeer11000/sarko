//! sarko patch: counter styles (css-counter-styles-3): turning a counter value into text.
//!
//! Counter styles come from `@counter-style` rules in the Stylist (author first, then the UA
//! sheet, which carries the simple predefined styles as rules: assets/counter-styles.css),
//! from `symbols()`, and from built-ins here: the six names the spec forbids redefining
//! (decimal, disc, circle, square, disclosure-open/closed) and the complex predefined styles
//! (7: longhand CJK and ethiopic-numeric). One generic algorithm runs them all.
//!
//! The longhand CJK and ethiopic algorithms follow the spec text; the WPT expectations decide
//! where the spec prose is ambiguous (see `cjk`).

use style::counter_style::{
    AdditiveTuple, CounterBound, CounterStyle, CounterStyleRule, Symbol, SymbolsType, System,
};
use style::shared_lock::SharedRwLockReadGuard;
use style::stylesheets::Origin;
use style::stylist::Stylist;
use style::Atom;

/// Longest generated representation (in symbols) before falling back: `symbolic` and
/// `additive` grow linearly with the value, and `pad` is author-controlled.
const MAX_REPEAT: usize = 1000;
/// Bound on `extends`/`fallback` chains (the spec resolves cycles to decimal).
const MAX_DEPTH: u8 = 16;

const DECIMAL: &[&str] = &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

/// Lookup of counter styles for one document.
pub(crate) struct CounterStyles<'a> {
    pub stylist: &'a Stylist,
    pub guard: &'a SharedRwLockReadGuard<'a>,
}

enum Syms<'a> {
    Static(&'static [&'static str]),
    Rule(&'a [Symbol]),
}

impl Syms<'_> {
    fn len(&self) -> usize {
        match self {
            Syms::Static(s) => s.len(),
            Syms::Rule(s) => s.len(),
        }
    }
    fn get(&self, i: usize) -> &str {
        match self {
            Syms::Static(s) => s[i],
            Syms::Rule(s) => symbol_str(&s[i]),
        }
    }
}

fn symbol_str(s: &Symbol) -> &str {
    match s {
        Symbol::String(s) => s,
        Symbol::Ident(i) => &i.0,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Complex {
    Cjk(&'static Cjk),
    Ethiopic,
}

enum Algo<'a> {
    Cyclic(Syms<'a>),
    Numeric(Syms<'a>),
    Alphabetic(Syms<'a>),
    Symbolic(Syms<'a>),
    Fixed(i64, Syms<'a>),
    Additive(&'a [AdditiveTuple]),
    Complex(Complex),
}

/// A counter style with every descriptor resolved (extends applied, defaults filled in).
struct Style<'a> {
    algo: Algo<'a>,
    negative: (&'a str, &'a str),
    prefix: &'a str,
    suffix: &'a str,
    /// `None` is `auto`.
    range: Option<&'a [style::counter_style::CounterRange]>,
    pad: (usize, &'a str),
    fallback: Option<&'a Atom>,
}

impl<'a> Style<'a> {
    fn new(algo: Algo<'a>) -> Self {
        Style {
            algo,
            negative: ("-", ""),
            prefix: "",
            suffix: ". ",
            range: None,
            pad: (0, ""),
            fallback: None,
        }
    }

    fn uses_negative(&self) -> bool {
        !matches!(self.algo, Algo::Cyclic(_) | Algo::Fixed(..))
    }

    fn in_range(&self, v: i64) -> bool {
        match self.range {
            Some(ranges) => ranges.iter().any(|r| {
                let bound = |b: &CounterBound, inf: i64| match b {
                    CounterBound::Integer(i) => i.resolve().map_or(inf, i64::from),
                    CounterBound::Infinite => inf,
                };
                bound(&r.start, i64::MIN) <= v && v <= bound(&r.end, i64::MAX)
            }),
            None => match &self.algo {
                Algo::Alphabetic(_) | Algo::Symbolic(_) | Algo::Complex(Complex::Ethiopic) => v >= 1,
                Algo::Additive(_) => v >= 0,
                _ => true,
            },
        }
    }
}

impl<'a> CounterStyles<'a> {
    /// The `@counter-style` rule named `name`, author origin first.
    fn rule(&self, name: &Atom) -> Option<&'a CounterStyleRule> {
        let mut best: Option<(&'a CounterStyleRule, u8)> = None;
        for (data, origin) in self.stylist.iter_extra_data_origins() {
            // UA rules may be keyed by an atom of another table (see `counters::same`)
            let by_text = || (origin == Origin::UserAgent).then(|| data.counter_styles.get_by_text(name)).flatten();
            let Some(rule) = data.counter_styles.get(name).or_else(by_text) else { continue };
            let rank = match origin {
                Origin::Author => 3,
                Origin::User => 2,
                Origin::UserAgent => 1,
            };
            if best.is_none_or(|(_, r)| rank > r) {
                best = Some((rule.read_with(self.guard), rank));
            }
        }
        best.map(|(rule, _)| rule)
    }

    fn named(&self, name: &'a Atom, depth: u8) -> Style<'a> {
        if let Some(style) = builtin(name) {
            return style;
        }
        if depth < MAX_DEPTH {
            if let Some(rule) = self.rule(name) {
                if let Some(style) = self.from_rule(rule, depth) {
                    return style;
                }
            }
        }
        decimal()
    }

    /// A style from a rule; `None` if the rule is invalid (it then defines nothing).
    fn from_rule(&self, rule: &'a CounterStyleRule, depth: u8) -> Option<Style<'a>> {
        let d = rule.descriptors();
        let symbols = d.symbols.as_ref().map(|s| Syms::Rule(&s.0));
        let mut style = match rule.resolved_system() {
            // An extended style keeps the base's algorithm and descriptors; the extending rule
            // overrides the ones it sets. An unknown base (or a cycle) is decimal.
            System::Extends(base) => self.named(&base.0, depth + 1),
            System::Cyclic => Style::new(Algo::Cyclic(symbols.filter(|s| s.len() >= 1)?)),
            System::Numeric => Style::new(Algo::Numeric(symbols.filter(|s| s.len() >= 2)?)),
            System::Alphabetic => Style::new(Algo::Alphabetic(symbols.filter(|s| s.len() >= 2)?)),
            System::Symbolic => Style::new(Algo::Symbolic(symbols.filter(|s| s.len() >= 1)?)),
            System::Fixed { first_symbol_value } => {
                let first = first_symbol_value.as_ref().and_then(|i| i.resolve()).unwrap_or(1);
                Style::new(Algo::Fixed(first.into(), symbols.filter(|s| s.len() >= 1)?))
            }
            System::Additive => {
                let tuples = &d.additive_symbols.as_ref()?.0;
                if tuples.is_empty() {
                    return None;
                }
                Style::new(Algo::Additive(tuples))
            }
        };
        if let Some(n) = &d.negative {
            style.negative = (symbol_str(&n.0), n.1.as_ref().map_or("", symbol_str));
        }
        if let Some(p) = &d.prefix {
            style.prefix = symbol_str(p);
        }
        if let Some(s) = &d.suffix {
            style.suffix = symbol_str(s);
        }
        if let Some(r) = &d.range {
            style.range = (!r.0.is_empty()).then_some(&r.0[..]);
        }
        if let Some(p) = &d.pad {
            let n = p.0.resolve().unwrap_or(0).max(0) as usize;
            style.pad = (n.min(MAX_REPEAT), symbol_str(&p.1));
        }
        if let Some(f) = &d.fallback {
            style.fallback = Some(&f.0 .0);
        }
        Some(style)
    }

    fn resolve(&self, style: &'a CounterStyle) -> Option<Style<'a>> {
        Some(match style {
            CounterStyle::None | CounterStyle::String(_) => return None,
            CounterStyle::Name(name) => self.named(&name.0, 0),
            CounterStyle::Symbols { ty, symbols } => {
                let syms = Syms::Rule(&symbols.0);
                let algo = match ty {
                    SymbolsType::Cyclic => Algo::Cyclic(syms),
                    SymbolsType::Numeric if syms.len() >= 2 => Algo::Numeric(syms),
                    SymbolsType::Alphabetic if syms.len() >= 2 => Algo::Alphabetic(syms),
                    SymbolsType::Numeric | SymbolsType::Alphabetic => return Some(decimal()),
                    SymbolsType::Symbolic => Algo::Symbolic(syms),
                    SymbolsType::Fixed => Algo::Fixed(1, syms),
                };
                Style { suffix: " ", ..Style::new(algo) }
            }
        })
    }

    /// The counter representation of `value` (what `counter()` shows): no prefix or suffix.
    pub fn representation(&self, value: i32, style: &CounterStyle) -> String {
        match self.resolve(style) {
            Some(s) => self.generate(value.into(), &s, 0),
            None => String::new(),
        }
    }

    /// The text of a list marker: prefix, representation and suffix; `None` for `none`.
    pub fn marker(&self, value: i32, style: &CounterStyle) -> Option<String> {
        if let CounterStyle::String(s) = style {
            return Some(s.as_ref().to_owned());
        }
        let s = self.resolve(style)?;
        let repr = self.generate(value.into(), &s, 0);
        Some(format!("{}{repr}{}", s.prefix, s.suffix))
    }

    /// Generate a counter representation (css-counter-styles-3 3.1 / 3.1.1 steps).
    fn generate(&self, value: i64, style: &Style<'a>, depth: u8) -> String {
        let fallback = |this: &Self| {
            let fb = style.fallback.filter(|_| depth < MAX_DEPTH);
            match fb {
                Some(name) => this.generate(value, &this.named(name, depth + 1), depth + 1),
                None => this.generate(value, &decimal(), MAX_DEPTH),
            }
        };
        if !style.in_range(value) {
            return fallback(self);
        }
        let negative = value < 0 && style.uses_negative();
        let Some(repr) = represent(&style.algo, if negative { -value } else { value }) else {
            return fallback(self);
        };
        let mut len = repr.chars().count();
        if negative {
            len += style.negative.0.chars().count() + style.negative.1.chars().count();
        }
        let mut out = String::with_capacity(repr.len() + 8);
        if negative {
            out.push_str(style.negative.0);
        }
        for _ in len..style.pad.0 {
            out.push_str(style.pad.1);
        }
        out.push_str(&repr);
        if negative {
            out.push_str(style.negative.1);
        }
        out
    }
}

fn decimal() -> Style<'static> {
    Style::new(Algo::Numeric(Syms::Static(DECIMAL)))
}

fn bullet(symbol: &'static [&'static str]) -> Style<'static> {
    Style { suffix: " ", ..Style::new(Algo::Cyclic(Syms::Static(symbol))) }
}

/// Whether a list marker in `style` is a bullet drawn in the bullet font.
pub(crate) fn is_bullet_name(name: &str) -> bool {
    matches!(name, "disc" | "circle" | "square" | "disclosure-open" | "disclosure-closed")
}

fn builtin(name: &Atom) -> Option<Style<'static>> {
    let cjk = |table: &'static Cjk, suffix: &'static str| Style {
        suffix,
        negative: (table.negative, ""),
        // The extended implementation (7.1.2): -(10^16 - 1) ..= 10^16 - 1 covers all i32.
        fallback: None,
        ..Style::new(Algo::Complex(Complex::Cjk(table)))
    };
    Some(match &**name {
        "decimal" => decimal(),
        "disc" => bullet(&["\u{2022}"]),
        "circle" => bullet(&["\u{25E6}"]),
        "square" => bullet(&["\u{25AA}"]),
        "disclosure-open" => bullet(&["\u{25BE}"]),
        "disclosure-closed" => bullet(&["\u{25B8}"]),
        "japanese" | "japanese-informal" => cjk(&JAPANESE, "\u{3001}"),
        "japanese-formal" => cjk(&JAPANESE_FORMAL, "\u{3001}"),
        "korean-hangul" | "korean-hangul-formal" => cjk(&KOREAN_HANGUL, ", "),
        "korean-hanja" | "korean-hanja-informal" => cjk(&KOREAN_HANJA, ", "),
        "korean-hanja-formal" => cjk(&KOREAN_HANJA_FORMAL, ", "),
        "simp-chinese" | "simp-chinese-informal" => cjk(&SIMP_CHINESE, "\u{3001}"),
        "simp-chinese-formal" => cjk(&SIMP_CHINESE_FORMAL, "\u{3001}"),
        "trad-chinese" | "trad-chinese-informal" | "cjk-ideographic" => cjk(&TRAD_CHINESE, "\u{3001}"),
        "trad-chinese-formal" => cjk(&TRAD_CHINESE_FORMAL, "\u{3001}"),
        "ethiopic-numeric" => Style { suffix: "/ ", ..Style::new(Algo::Complex(Complex::Ethiopic)) },
        _ => return None,
    })
}

/// The initial representation of `v` (non-negative when the style uses a negative sign);
/// `None` when the algorithm cannot represent it.
fn represent(algo: &Algo<'_>, v: i64) -> Option<String> {
    let mut out = String::new();
    match algo {
        Algo::Cyclic(s) => out.push_str(s.get((v - 1).rem_euclid(s.len() as i64) as usize)),
        Algo::Fixed(first, s) => {
            let i = v.checked_sub(*first)?;
            if i < 0 || i >= s.len() as i64 {
                return None;
            }
            out.push_str(s.get(i as usize));
        }
        Algo::Symbolic(s) => {
            if v < 1 {
                return None;
            }
            let n = s.len() as i64;
            let reps = ((v - 1) / n + 1) as usize;
            if reps > MAX_REPEAT {
                return None;
            }
            out.push_str(&s.get(((v - 1) % n) as usize).repeat(reps));
        }
        Algo::Alphabetic(s) => {
            if v < 1 {
                return None;
            }
            let n = s.len() as i64;
            let mut digits = Vec::new();
            let mut v = v;
            while v != 0 {
                v -= 1;
                digits.push(s.get((v % n) as usize));
                v /= n;
            }
            digits.iter().rev().for_each(|d| out.push_str(d));
        }
        Algo::Numeric(s) => {
            let n = s.len() as i64;
            if v == 0 {
                return Some(s.get(0).to_owned());
            }
            let mut digits = Vec::new();
            let mut v = v;
            while v != 0 {
                digits.push(s.get((v % n) as usize));
                v /= n;
            }
            digits.iter().rev().for_each(|d| out.push_str(d));
        }
        Algo::Additive(tuples) => {
            let weight = |t: &AdditiveTuple| i64::from(t.weight.resolve().unwrap_or(0));
            if v == 0 {
                return tuples.iter().find(|t| weight(t) == 0).map(|t| symbol_str(&t.symbol).to_owned());
            }
            let mut v = v;
            let mut count = 0;
            for t in tuples.iter() {
                let w = weight(t);
                if w <= 0 || w > v {
                    continue;
                }
                let reps = v / w;
                count += reps as usize;
                if count > MAX_REPEAT {
                    return None;
                }
                out.push_str(&symbol_str(&t.symbol).repeat(reps as usize));
                v -= w * reps;
                if v == 0 {
                    return Some(out);
                }
            }
            return None;
        }
        Algo::Complex(Complex::Cjk(table)) => return Some(cjk(v as u64, table)),
        Algo::Complex(Complex::Ethiopic) => return Some(ethiopic(v as u64)),
    }
    Some(out)
}

/// Characters of a longhand East Asian style (css-counter-styles-3 7.1.2 tables).
#[derive(Debug, PartialEq)]
pub(crate) struct Cjk {
    digits: [&'static str; 10],
    /// Markers of the second, third and fourth digit of a group (tens, hundreds, thousands).
    digit_markers: [&'static str; 3],
    /// Markers of the second, third and fourth group (10^4, 10^8, 10^12).
    group_markers: [&'static str; 3],
    negative: &'static str,
    kind: CjkKind,
    informal: bool,
}

#[derive(Debug, PartialEq, Clone, Copy)]
enum CjkKind {
    Chinese,
    Japanese,
    Korean,
}

#[rustfmt::skip]
mod cjk_tables {
    use super::{Cjk, CjkKind::*};
    pub(crate) static SIMP_CHINESE: Cjk = Cjk { digits: ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"], digit_markers: ["十", "百", "千"], group_markers: ["万", "亿", "万亿"], negative: "负", kind: Chinese, informal: true };
    pub(crate) static SIMP_CHINESE_FORMAL: Cjk = Cjk { digits: ["零", "壹", "贰", "叁", "肆", "伍", "陆", "柒", "捌", "玖"], digit_markers: ["拾", "佰", "仟"], group_markers: ["万", "亿", "万亿"], negative: "负", kind: Chinese, informal: false };
    pub(crate) static TRAD_CHINESE: Cjk = Cjk { digits: ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"], digit_markers: ["十", "百", "千"], group_markers: ["萬", "億", "兆"], negative: "負", kind: Chinese, informal: true };
    pub(crate) static TRAD_CHINESE_FORMAL: Cjk = Cjk { digits: ["零", "壹", "貳", "參", "肆", "伍", "陸", "柒", "捌", "玖"], digit_markers: ["拾", "佰", "仟"], group_markers: ["萬", "億", "兆"], negative: "負", kind: Chinese, informal: false };
    pub(crate) static JAPANESE: Cjk = Cjk { digits: ["〇", "一", "二", "三", "四", "五", "六", "七", "八", "九"], digit_markers: ["十", "百", "千"], group_markers: ["万", "億", "兆"], negative: "マイナス", kind: Japanese, informal: true };
    pub(crate) static JAPANESE_FORMAL: Cjk = Cjk { digits: ["零", "壱", "弐", "参", "四", "伍", "六", "七", "八", "九"], digit_markers: ["拾", "百", "阡"], group_markers: ["萬", "億", "兆"], negative: "マイナス", kind: Japanese, informal: false };
    pub(crate) static KOREAN_HANGUL: Cjk = Cjk { digits: ["영", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"], digit_markers: ["십", "백", "천"], group_markers: ["만", "억", "조"], negative: "마이너스 ", kind: Korean, informal: false };
    pub(crate) static KOREAN_HANJA: Cjk = Cjk { digits: ["零", "一", "二", "三", "四", "五", "六", "七", "八", "九"], digit_markers: ["十", "百", "千"], group_markers: ["萬", "億", "兆"], negative: "마이너스 ", kind: Korean, informal: true };
    pub(crate) static KOREAN_HANJA_FORMAL: Cjk = Cjk { digits: ["零", "壹", "貳", "參", "四", "五", "六", "七", "八", "九"], digit_markers: ["拾", "百", "仟"], group_markers: ["萬", "億", "兆"], negative: "마이너스 ", kind: Korean, informal: false };
}
use cjk_tables::*;

/// The longhand CJK representation of `v` (7.1.2 Extended Implementation).
///
/// "Drop ones" for the Japanese and Korean informal styles removes a 1 before any digit
/// marker (百 for 100, 十兆 for 10^13), which is what the spec's examples and WPT expect;
/// the prose's "not the first digit of the group" would keep 一百.
fn cjk(v: u64, t: &Cjk) -> String {
    use CjkKind::*;
    if v == 0 {
        return t.digits[0].to_owned();
    }
    // Groups of four digits, least significant first.
    let mut groups = Vec::new();
    let mut rest = v;
    while rest > 0 {
        groups.push((rest % 10_000) as usize);
        rest /= 10_000;
    }
    let mut out = String::new();
    // Chinese writes one zero for each run of zeros (across groups) that a non-zero digit
    // follows; trailing zeros of a non-zero group are dropped.
    let mut zero_pending = false;
    for (gi, &g) in groups.iter().enumerate().rev() {
        if g != 0 && t.kind == Korean && !out.is_empty() {
            out.push(' ');
        }
        let digits = [g / 1000, g / 100 % 10, g / 10 % 10, g % 10];
        for (di, &d) in digits.iter().enumerate() {
            let place = 3 - di;
            if d == 0 {
                let trailing = g != 0 && digits[di..].iter().all(|d| *d == 0);
                if !trailing && !out.is_empty() {
                    zero_pending = true;
                }
                continue;
            }
            if zero_pending && t.kind == Chinese {
                out.push_str(t.digits[0]);
            }
            zero_pending = false;
            let drop = t.informal
                && d == 1
                && match t.kind {
                    Chinese => place == 1 && (10..20).contains(&g),
                    Japanese => place > 0,
                    Korean => place > 0 || (gi == 1 && g == 1),
                };
            if !drop {
                out.push_str(t.digits[d]);
            }
            if place > 0 {
                out.push_str(t.digit_markers[place - 1]);
            }
        }
        if g != 0 && gi > 0 {
            out.push_str(t.group_markers[gi - 1]);
        }
    }
    out
}

/// ethiopic-numeric (7.2).
fn ethiopic(v: u64) -> String {
    const UNITS: [&str; 10] = ["", "፩", "፪", "፫", "፬", "፭", "፮", "፯", "፰", "፱"];
    const TENS: [&str; 10] = ["", "፲", "፳", "፴", "፵", "፶", "፷", "፸", "፹", "፺"];
    if v == 1 {
        return "፩".to_owned();
    }
    let mut groups = Vec::new();
    let mut rest = v;
    while rest > 0 {
        groups.push((rest % 100) as usize);
        rest /= 100;
    }
    let last = groups.len() - 1;
    let mut out = String::new();
    for (i, &g) in groups.iter().enumerate().rev() {
        let drop = g == 0 || (g == 1 && (i == last || i % 2 == 1));
        if !drop {
            out.push_str(TENS[g / 10]);
            out.push_str(UNITS[g % 10]);
        }
        if i % 2 == 1 && g != 0 {
            out.push('፻');
        } else if i % 2 == 0 && i != 0 {
            out.push('፼');
        }
    }
    out
}

#[cfg(test)]
#[path = "counter_style_tests.rs"]
pub(super) mod tests;
