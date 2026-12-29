//! The plain copy of the built chrome the render thread draws from while the engine is blocked
//! (src/blocked.rs). Everything here is on the system heap.

use crate::arena;
use crate::blocked::{Shell, Tab};
use super::chrome_h;
use crate::engine::App;
use crate::press::Rect;
use blitz_dom::BaseDocument;

fn rgb(app: &App, name: &str) -> u32 {
    u32::from_str_radix(&super::html::colour(&app.shell, name)[1..], 16).unwrap_or(0)
}

impl App {
    /// What does not need the laid out documents (`boxes` adds the rest).
    pub(super) fn shell_snapshot(&self, wc: f32, dpi: f32) -> Shell {
        crate::blocked::set_fonts(&self.files);
        let tabs = self.tabs.iter().map(|t| Tab { id: t.id, rect: Rect::default(), url: t.url().to_string() }).collect();
        let edit = self.edit.as_ref().map(|e| (e.clone(), self.shell.caret.min(e.chars().count()), self.shell.select_all));
        let loading = self.tabs.get(self.active).and_then(|t| self.shell.loads.get(&t.id));
        let row = (0, ((76.0 - 3.0) * dpi).round() as u32, (wc * dpi).round() as u32, (3.0 * dpi).round() as u32);
        Shell {
            tabs,
            active: self.tabs.get(self.active).map_or(0, |t| t.id),
            page_top: (chrome_h() as f32 * dpi).round() as u32,
            font: 13.5 * dpi,
            ink: rgb(self, "text"),
            paper: rgb(self, "bar"),
            edit,
            bar: loading.map(|b| (row, b.value)),
            ..Default::default()
        }
    }
}

/// Tab and address bar boxes of the built bar. Called inside the chrome arena.
pub(super) fn boxes(bar: &BaseDocument, dpi: f32, shell: &mut Shell) {
    let rect = |selector: &str| {
        let id = bar.query_selector(selector).ok().flatten()?;
        let r = bar.get_client_bounding_rect(id)?;
        let px = |v: f64| (v * dpi as f64).round().max(0.0) as u32;
        Some((px(r.x), px(r.y), px(r.width), px(r.height)))
    };
    for (i, tab) in shell.tabs.iter_mut().enumerate() {
        let selector = arena::outside(|| format!("#tab-{i}"));
        tab.rect = rect(&selector).unwrap_or_default();
    }
    shell.url = rect("#url").unwrap_or_default();
    if let Some(text) = rect("#url .ut") {
        let (x, y, w, h) = shell.url;
        let pad = (2.0 * dpi).round() as u32;
        let right = (x + w).saturating_sub((14.0 * dpi) as u32);
        shell.field = (text.0, y + pad, right.saturating_sub(text.0), h.saturating_sub(2 * pad));
    }
}
