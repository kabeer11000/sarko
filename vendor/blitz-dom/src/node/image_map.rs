//! sarko patch: client-side image maps. A point on an `<img usemap>` hits the first `<area>` of
//! the named `<map>` whose shape holds it.
//! https://html.spec.whatwg.org/multipage/image-maps.html#image-map-processing-model

use crate::{BaseDocument, NodeId};
use markup5ever::local_name;

impl BaseDocument {
    /// The `<area>` under (x, y), in CSS px from the image's border box.
    pub(crate) fn sarko_area_at(&self, img: NodeId, x: f32, y: f32) -> Option<NodeId> {
        let node = self.get_node(img)?;
        if !node.data.is_element_with_tag_name(&local_name!("img")) {
            return None;
        }
        let usemap = node.attr(local_name!("usemap"))?;
        let name = &usemap[usemap.find('#')? + 1..];
        if name.is_empty() {
            return None;
        }
        // The first map in the image's tree with that name or id.
        let mut top = node;
        while let Some(parent) = top.parent.and_then(|id| self.get_node(id)) {
            top = parent;
        }
        let map = self.sarko_find(top.id, &|n| {
            n.data.is_element_with_tag_name(&local_name!("map"))
                && (n.attr(local_name!("name")) == Some(name) || n.attr(local_name!("id")) == Some(name))
        })?;
        let layout = node.final_layout();
        let (x, y) = (x - layout.content_box_x(), y - layout.content_box_y());
        self.sarko_find(map, &|n| {
            n.data.is_element_with_tag_name(&local_name!("area"))
                && area_holds(n.attr(local_name!("shape")).unwrap_or(""), n.attr(local_name!("coords")).unwrap_or(""), x, y)
        })
    }

    /// First node of `root`'s subtree, in tree order, that matches.
    fn sarko_find(&self, root: NodeId, want: &dyn Fn(&crate::Node) -> bool) -> Option<NodeId> {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let Some(n) = self.get_node(id) else { continue };
            if want(n) {
                return Some(id);
            }
            stack.extend(n.children.iter().rev().copied());
        }
        None
    }
}

/// HTML "rules for parsing a list of floating-point numbers": separators are whitespace, commas
/// and semicolons; an entry is its leading number, or 0.
fn coord_list(s: &str) -> Vec<f32> {
    s.split(|c: char| c.is_ascii_whitespace() || c == ',' || c == ';')
        .filter(|t| !t.is_empty())
        .map(|t| {
            let t = t.trim_start_matches(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'));
            t[..number_len(t.as_bytes())].parse::<f32>().ok().filter(|v| v.is_finite()).unwrap_or(0.0)
        })
        .collect()
}

/// Length of the leading `-12.5e3` in `b`. One pass: `coords` comes from the page and is read on
/// every pointer move.
fn number_len(b: &[u8]) -> usize {
    let digits = |mut i: usize| {
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        i
    };
    let mut n = digits(usize::from(b.first() == Some(&b'-')));
    if b.get(n) == Some(&b'.') {
        n = digits(n + 1);
    }
    if matches!(b.get(n), Some(b'e' | b'E')) {
        let exp = n + 1 + usize::from(matches!(b.get(n + 1), Some(b'+' | b'-')));
        if b.get(exp).is_some_and(u8::is_ascii_digit) {
            n = digits(exp);
        }
    }
    n
}

fn area_holds(shape: &str, coords: &str, x: f32, y: f32) -> bool {
    let c = coord_list(coords);
    let is = |names: &[&str]| names.iter().any(|n| shape.eq_ignore_ascii_case(n));
    if is(&["default"]) {
        x >= 0.0 && y >= 0.0
    } else if is(&["circle", "circ"]) {
        c.len() >= 3 && c[2] > 0.0 && (x - c[0]).powi(2) + (y - c[1]).powi(2) <= c[2] * c[2]
    } else if is(&["poly", "polygon"]) {
        if c.len() < 6 {
            return false;
        }
        let p: Vec<(f32, f32)> = c.chunks_exact(2).map(|p| (p[0], p[1])).collect();
        let mut inside = false;
        let mut j = p.len() - 1;
        for i in 0..p.len() {
            let ((xi, yi), (xj, yj)) = (p[i], p[j]);
            // The boundary counts as inside, as in other engines.
            if (xj - xi) * (y - yi) == (yj - yi) * (x - xi) && x >= xi.min(xj) && x <= xi.max(xj) && y >= yi.min(yj) && y <= yi.max(yj) {
                return true;
            }
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
        inside
    } else {
        // Missing or unknown shapes are rectangles.
        c.len() >= 4 && x >= c[0].min(c[2]) && x < c[0].max(c[2]) && y >= c[1].min(c[3]) && y < c[1].max(c[3])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        assert_eq!(coord_list("1, 2;3 abc4px,x"), [1.0, 2.0, 3.0, 4.0, 0.0]);
        assert_eq!(coord_list("-.5 2e1x 3e . 7.px"), [-0.5, 20.0, 3.0, 0.0, 7.0]);
        assert!(area_holds("", "10,10,2,2", 3.0, 3.0));
        assert!(area_holds("CIRC", "5,5,3", 5.0, 7.0));
        assert!(!area_holds("circle", "5,5,-3", 5.0, 5.0));
        assert!(area_holds("poly", "0,0 10,0 0,10 7", 2.0, 2.0));
        assert!(!area_holds("poly", "0,0 10,0 0,10", 8.0, 8.0));
        assert!(area_holds("default", "", 0.0, 0.0));
    }
}
