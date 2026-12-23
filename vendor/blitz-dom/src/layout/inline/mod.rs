mod build;
mod layout;

pub(crate) use build::{build_inline_layout_into, line_clamp};
#[cfg(test)]
mod edge_tests; // sarko patch
