//! sarko patch: the marks behind `open-quote` and `close-quote` (css-content-3 section 2),
//! including `quotes: auto`, which follows the language of the element's parent.

use markup5ever::local_name;
use style::values::specified::list::Quotes;

use crate::{BaseDocument, NodeId};

/// Opening and closing mark of the outer level, then of the inner levels (CLDR).
type Marks = [&'static str; 4];

const DOUBLE: Marks = ["\u{201c}", "\u{201d}", "\u{2018}", "\u{2019}"];
const GUILLEMETS_SINGLE: Marks = ["\u{ab}", "\u{bb}", "\u{2039}", "\u{203a}"];
const CORNERS: Marks = ["\u{300c}", "\u{300d}", "\u{300e}", "\u{300f}"];
const LOW: Marks = ["\u{201e}", "\u{201c}", "\u{201a}", "\u{2018}"];

/// The marks of language tag `lang`; English's for the unknown ones.
fn auto_marks(lang: &str) -> Marks {
    let mut subtags = lang.split('-').map(str::to_ascii_lowercase);
    let primary = subtags.next().unwrap_or_default();
    let rest: Vec<String> = subtags.collect();
    let has = |s: &str| rest.iter().any(|r| r == s);
    match primary.as_str() {
        "am" | "fa" => GUILLEMETS_SINGLE,
        "fr" if has("ch") => GUILLEMETS_SINGLE,
        "fr" => ["\u{ab}", "\u{bb}", "\u{ab}", "\u{bb}"],
        "ar" => ["\u{201d}", "\u{201c}", "\u{2019}", "\u{2018}"],
        "el" => ["\u{ab}", "\u{bb}", "\u{201c}", "\u{201d}"],
        "es" => ["\u{ab}", "\u{bb}", "\u{201c}", "\u{201d}"],
        "ru" => ["\u{ab}", "\u{bb}", "\u{201e}", "\u{201c}"],
        "he" => ["\u{201d}", "\u{201d}", "\u{2019}", "\u{2019}"],
        "hu" => ["\u{201e}", "\u{201d}", "\u{bb}", "\u{ab}"],
        "nl" => ["\u{2018}", "\u{2019}", "\u{2018}", "\u{2019}"],
        "de" | "cs" => LOW,
        "pl" => ["\u{201e}", "\u{201d}", "\u{ab}", "\u{bb}"],
        "sv" | "fi" => ["\u{201d}", "\u{201d}", "\u{2019}", "\u{2019}"],
        "ja" => CORNERS,
        "zh" if has("hant") || has("tw") || has("hk") => CORNERS,
        _ => DOUBLE,
    }
}

/// The opening or closing mark at nesting `depth` for a pseudo-element of `host`.
pub(super) fn mark(doc: &BaseDocument, host: NodeId, quotes: &Quotes, depth: usize, open: bool) -> String {
    match quotes {
        Quotes::QuoteList(list) => {
            let pairs = &list.0;
            let Some(pair) = pairs.get(depth.min(pairs.len().saturating_sub(1))) else {
                return String::new();
            };
            let mark = if open { &pair.opening } else { &pair.closing };
            mark.to_string()
        }
        Quotes::Auto => {
            let mut id = doc.nodes[host].parent;
            let mut lang = "";
            while let Some(node) = id.map(|id| &doc.nodes[id]) {
                if let Some(value) = node.element_data().and_then(|el| el.attr(local_name!("lang"))) {
                    lang = value;
                    break;
                }
                id = node.parent;
            }
            auto_marks(lang)[2 * depth.min(1) + usize::from(!open)].to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_by_language() {
        assert_eq!(auto_marks(""), DOUBLE);
        assert_eq!(auto_marks("en-US"), DOUBLE);
        assert_eq!(auto_marks("fr-CH")[0], "\u{ab}");
        assert_eq!(auto_marks("fr-CH")[2], "\u{2039}");
        assert_eq!(auto_marks("zh-Hant"), CORNERS);
        assert_eq!(auto_marks("zh-Hans"), DOUBLE);
    }
}
