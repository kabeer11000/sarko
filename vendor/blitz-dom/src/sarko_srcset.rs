//! sarko patch: responsive images. HTML "select an image source" for `<img>`: `srcset`, `sizes`
//! and `<picture>`/`<source>` (https://html.spec.whatwg.org/multipage/images.html).
//! `load_image` asks here which URL to fetch; the chosen URL and pixel density are kept in
//! `BaseDocument::sarko_image_source` for `currentSrc` and the natural (layout) size.

use crate::{BaseDocument, NodeId};
use markup5ever::{LocalName, local_name, ns};
use style::stylesheets::CssRuleType;
use style::values::specified::source_size_list::SourceSizeList;

/// One `srcset` candidate: URL, width descriptor, density descriptor.
struct Candidate<'a> {
    url: &'a str,
    width: Option<u32>,
    density: Option<f32>,
}

fn is_space(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' ')
}

/// https://html.spec.whatwg.org/multipage/images.html#parse-a-srcset-attribute
fn parse_srcset(input: &str) -> Vec<Candidate<'_>> {
    let mut out = Vec::new();
    let mut rest = input;
    loop {
        rest = rest.trim_start_matches(|c| is_space(c) || c == ',');
        if rest.is_empty() {
            return out;
        }
        let end = rest.find(is_space).unwrap_or(rest.len());
        let (mut url, tail) = rest.split_at(end);
        rest = tail;
        let mut descriptors: Vec<&str> = Vec::new();
        if url.ends_with(',') {
            url = url.trim_end_matches(',');
        } else {
            // Descriptors end at a comma outside parentheses.
            let (mut start, mut depth, mut consumed) = (None, false, rest.len());
            for (i, c) in rest.char_indices() {
                if depth {
                    depth = c != ')';
                    continue;
                }
                if is_space(c) || c == ',' {
                    if let Some(s) = start.take() {
                        descriptors.push(&rest[s..i]);
                    }
                    if c == ',' {
                        consumed = i + 1;
                        break;
                    }
                } else {
                    start.get_or_insert(i);
                    depth = c == '(';
                }
            }
            if let Some(s) = start {
                descriptors.push(&rest[s..]);
            }
            rest = &rest[consumed..];
        }
        if let Some((width, density)) = parse_descriptors(&descriptors) {
            out.push(Candidate { url, width, density });
        }
    }
}

/// (width, density) of a candidate's descriptors; `None` drops the candidate.
fn parse_descriptors(list: &[&str]) -> Option<(Option<u32>, Option<f32>)> {
    let (mut w, mut x, mut h) = (None, None, false);
    for d in list {
        let unit = d.chars().last()?;
        let number = &d[..d.len() - unit.len_utf8()];
        let integer = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
        match unit {
            'w' if w.is_none() && x.is_none() && integer => w = Some(number.parse::<u32>().ok().filter(|v| *v > 0)?),
            'x' if w.is_none() && x.is_none() && !h => x = Some(float(number).filter(|v| *v >= 0.0)?),
            'h' if x.is_none() && !h && integer && number.bytes().any(|b| b != b'0') => h = true,
            _ => return None,
        }
    }
    (!h || w.is_some()).then_some((w, x))
}

/// A "valid floating-point number" (no leading `+`, no trailing `.`, no `inf`/`nan`).
fn float(s: &str) -> Option<f32> {
    let first = s.bytes().next()?;
    let mantissa = s.split(['e', 'E']).next()?;
    if !(first.is_ascii_digit() || first == b'.' || first == b'-') || mantissa.ends_with('.') || mantissa.contains("-.") && !s.starts_with("-.") {
        return None;
    }
    s.parse::<f32>().ok().filter(|v| v.is_finite())
}

/// `<source type>` values whose images decode here.
fn supported_type(t: &str) -> bool {
    let essence = t.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "" | "image/png" | "image/apng" | "image/jpeg" | "image/gif" | "image/webp" | "image/bmp" | "image/x-icon" | "image/vnd.microsoft.icon"
    ) || cfg!(feature = "svg") && essence == "image/svg+xml"
}

impl BaseDocument {
    fn sarko_attr(&self, id: NodeId, name: &LocalName) -> Option<&str> {
        self.nodes[id].element_data()?.attr(name.clone())
    }

    fn sarko_is_html(&self, id: NodeId, tag: &LocalName) -> bool {
        self.nodes[id].element_data().is_some_and(|e| e.name.ns == ns!(html) && e.name.local == *tag)
    }

    /// The `<img>`'s source size in CSS px (`sizes`, default 100vw).
    fn sarko_source_size(&self, sizes: Option<&str>) -> f32 {
        let mut context = self.stylo_parser_context(CssRuleType::Style);
        let list = SourceSizeList::parse(&mut context, &mut cssparser::Parser::new(sizes.unwrap_or("")));
        list.evaluate(self.stylist.device(), self.stylist.quirks_mode()).to_f32_px()
    }

    /// The candidate of `srcset` (plus `src` as a 1x fallback) for this device's pixel ratio:
    /// the smallest density that covers it, else the largest.
    fn sarko_pick(&self, srcset: &str, sizes: Option<&str>, src: Option<&str>) -> Option<(String, f32)> {
        let mut candidates = parse_srcset(srcset);
        if let Some(src) = src.filter(|s| !s.is_empty()) {
            if candidates.iter().all(|c| c.width.is_none() && c.density.is_some_and(|d| d != 1.0)) {
                candidates.push(Candidate { url: src, width: None, density: None });
            }
        }
        let size = candidates.iter().any(|c| c.width.is_some()).then(|| self.sarko_source_size(sizes)).unwrap_or(0.0);
        let dpr = self.viewport().scale();
        let mut best: Option<(&str, f32)> = None;
        for c in &candidates {
            let density = match c.width {
                Some(w) => w as f32 / size, // a zero source size gives infinity
                None => c.density.unwrap_or(1.0),
            };
            let better = match best {
                None => true,
                Some((_, b)) => if b >= dpr { density >= dpr && density < b } else { density > b },
            };
            if better {
                best = Some((c.url, density));
            }
        }
        best.map(|(url, density)| (url.to_string(), density))
    }

    /// The URL (as written) and density an HTML `<img>` should show: the first matching
    /// `<source>` of its `<picture>`, else its own `srcset`/`src`.
    pub(crate) fn sarko_select_image_source(&self, img: NodeId) -> Option<(String, f32)> {
        if let Some(parent) = self.nodes[img].parent.filter(|p| self.sarko_is_html(*p, &local_name!("picture"))) {
            for &child in &self.nodes[parent].children {
                if child == img {
                    break;
                }
                if !self.sarko_is_html(child, &local_name!("source")) {
                    continue;
                }
                let Some(srcset) = self.sarko_attr(child, &local_name!("srcset")) else { continue };
                if !self.sarko_attr(child, &local_name!("media")).is_none_or(|m| self.match_media(m))
                    || !self.sarko_attr(child, &local_name!("type")).is_none_or(supported_type)
                {
                    continue;
                }
                if let Some(picked) = self.sarko_pick(srcset, self.sarko_attr(child, &local_name!("sizes")), None) {
                    return Some(picked);
                }
            }
        }
        let src = self.sarko_attr(img, &local_name!("src"));
        match self.sarko_attr(img, &local_name!("srcset")) {
            Some(srcset) => self.sarko_pick(srcset, self.sarko_attr(img, &local_name!("sizes")), src),
            None => src.filter(|s| !s.is_empty()).map(|s| (s.to_string(), 1.0)),
        }
    }

    /// Whether the environment (viewport, media) now selects a different source for `img`.
    pub(crate) fn sarko_selection_changed(&self, img: NodeId) -> bool {
        let new = self.sarko_select_image_source(img).map(|(u, d)| (self.resolve_url(&u).map_or(u, |u| u.to_string()), d));
        new.as_ref().map(|(u, d)| (u, d)) != self.sarko_image_source.get(&img).map(|(u, d, _)| (u, d))
    }

    /// The `crossorigin` and `referrerpolicy` states an `<img>` request is made with: a change
    /// of either restarts the request.
    pub(crate) fn sarko_image_policy(&self, img: NodeId) -> String {
        let cors = self.sarko_attr(img, &LocalName::from("crossorigin")).map_or("", |v| {
            if v.eq_ignore_ascii_case("use-credentials") { "include" } else { "anonymous" }
        });
        let referrer = self.sarko_attr(img, &LocalName::from("referrerpolicy")).unwrap_or("").to_ascii_lowercase();
        let known = ["no-referrer", "no-referrer-when-downgrade", "same-origin", "origin", "strict-origin",
            "origin-when-cross-origin", "strict-origin-when-cross-origin", "unsafe-url"];
        format!("{cors} {}", if known.contains(&&*referrer) { &*referrer } else { "" })
    }

    /// `HTMLImageElement.currentSrc`: the selected URL, resolved; "" with no request.
    pub fn sarko_current_src(&self, img: NodeId) -> &str {
        self.sarko_image_source.get(&img).map_or("", |(url, _, _)| url)
    }

    /// Image pixels per CSS px of an `<img>` (1 unless `srcset`/`sizes` chose otherwise).
    pub(crate) fn sarko_image_density(&self, img: NodeId) -> f32 {
        self.sarko_image_source.get(&img).map_or(1.0, |(_, d, _)| *d)
    }

    /// The `<img>` elements a change to `id` can re-source: itself, or the images after a
    /// `<source>` in the same `<picture>`.
    pub(crate) fn sarko_images_affected_by(&self, id: NodeId) -> Vec<NodeId> {
        if self.sarko_is_html(id, &local_name!("img")) {
            return vec![id];
        }
        let parent = self.nodes[id].parent.filter(|p| self.sarko_is_html(*p, &local_name!("picture")));
        match parent {
            Some(p) if self.sarko_is_html(id, &local_name!("source")) => {
                self.nodes[p].children.iter().copied().filter(|c| self.sarko_is_html(*c, &local_name!("img"))).collect()
            }
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_srcset;

    #[test]
    fn srcset_parsing() {
        let c = parse_srcset(" a.png 1x,b.png 2x , c,d.png 100w 50h, e.png 1x 2x, f.png,, g.png (x, y) ");
        let got: Vec<_> = c.iter().map(|c| (c.url, c.width, c.density)).collect();
        assert_eq!(
            got,
            [("a.png", None, Some(1.0)), ("b.png", None, Some(2.0)), ("c,d.png", Some(100), None), ("f.png", None, None)]
        );
    }
}
