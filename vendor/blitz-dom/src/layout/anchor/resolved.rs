//! sarko patch: `getComputedStyle()` of sizes that use `anchor-size()`.

use super::*;
use style_traits::ToCss;

impl BaseDocument {
    /// `None` if the `min-*`/`max-*` property uses no anchor function. Else its value with each
    /// function replaced by the anchor's size or the fallback; `Some(None)` if it has neither,
    /// which leaves the property at its initial value.
    pub(crate) fn anchored_size_value(
        &self,
        node_id: NodeId,
        style: &ComputedValues,
        property: &str,
    ) -> Option<Option<String>> {
        let pos = style.get_position();
        let horizontal = property.ends_with("width");
        let (min, max) = match property {
            "min-width" => (Some(&pos.min_width), None),
            "min-height" => (Some(&pos.min_height), None),
            "max-width" => (None, Some(&pos.max_width)),
            _ => (None, Some(&pos.max_height)),
        };
        let anchored = matches!(
            min,
            Some(GenericSize::AnchorSizeFunction(_) | GenericSize::AnchorContainingCalcFunction(_))
        ) || matches!(
            max,
            Some(
                GenericMaxSize::AnchorSizeFunction(_)
                    | GenericMaxSize::AnchorContainingCalcFunction(_)
            )
        );
        if !anchored {
            return None;
        }
        // Only absolutely positioned boxes have anchors.
        let names;
        let resolver = match self
            .nodes
            .get(node_id)
            .filter(|n| n.is_out_of_flow())
            .and_then(|_| containing_block(self, node_id, self.root_element().id))
        {
            Some(cb) => {
                names = collect_names(self);
                let mut resolver = Resolver {
                    doc: self,
                    names: &names,
                    boxed: node_id,
                    cb,
                    default: None,
                    // Sizes of anchors do not depend on the area.
                    area: Rect {
                        left: 0.0,
                        right: 0.0,
                        top: 0.0,
                        bottom: 0.0,
                    },
                    cb_rtl: false,
                    self_rtl: false,
                };
                resolver.default = resolver.default_anchor(style);
                Some(resolver)
            }
            None => None,
        };
        let lookup = |what: SarkoAnchorRef<'_>| resolver.as_ref()?.lookup(what, None, horizontal);
        let px = |px: f32| CSSPixelLength::new(px.max(0.0)).to_css_string();
        let calc = |lp: &LengthPercentage| match lp.unpack() {
            Unpacked::Calc(calc) => Some(calc.sarko_substitute_anchors(&lookup)?.to_css_string()),
            _ => Some(lp.to_css_string()),
        };
        Some(match (min, max) {
            (Some(v), _) => size(v, &lookup, &px, &calc),
            (_, Some(v)) => max_size(v, &lookup, &px, &calc),
            _ => None,
        })
    }
}

type Lookup<'a> = dyn Fn(SarkoAnchorRef<'_>) -> Option<f32> + 'a;
type Px<'a> = dyn Fn(f32) -> String + 'a;
type Calc<'a> = dyn Fn(&LengthPercentage) -> Option<String> + 'a;

fn size(v: &SizeValue, lookup: &Lookup, px: &Px, calc: &Calc) -> Option<String> {
    match v {
        GenericSize::AnchorSizeFunction(f) => {
            lookup(SarkoAnchorRef::Size(&f.target_element, f.size))
                .map(px)
                .or_else(|| size(f.fallback.as_ref()?, lookup, px, calc))
        }
        GenericSize::AnchorContainingCalcFunction(lp) => calc(&lp.0),
        _ => Some(v.to_css_string()),
    }
}

fn max_size(v: &MaxSizeValue, lookup: &Lookup, px: &Px, calc: &Calc) -> Option<String> {
    match v {
        GenericMaxSize::AnchorSizeFunction(f) => {
            lookup(SarkoAnchorRef::Size(&f.target_element, f.size))
                .map(px)
                .or_else(|| max_size(f.fallback.as_ref()?, lookup, px, calc))
        }
        GenericMaxSize::AnchorContainingCalcFunction(lp) => calc(&lp.0),
        _ => Some(v.to_css_string()),
    }
}
