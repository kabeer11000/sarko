mod build;
mod layout;

pub(crate) use build::{build_inline_layout_into, inline_edges, line_clamp};
#[cfg(test)]
mod edge_tests; // sarko patch
