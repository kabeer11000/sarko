//! DirectComposition exists only on Windows (render/dcomp.rs); elsewhere the tree type is
//! uninhabited and the renderer presents through one swapchain.

use crate::render_list::Rect;
use vello::wgpu;

pub(crate) enum Tree {}

impl Tree {
    pub(crate) fn new(_: &wgpu::Instance, _: &wgpu::Adapter, _: isize) -> Result<Tree, String> {
        Err("not Windows".into())
    }

    pub(crate) fn layout(&mut self, _: &wgpu::Device, _: (u32, u32), _: u32) -> Result<(), String> {
        match *self {}
    }

    pub(crate) fn damage(&mut self, _: &[Rect]) {
        match *self {}
    }

    pub(crate) fn present(&mut self, _: &wgpu::Device, _: &wgpu::Queue, _: &wgpu::Texture) -> Option<(f64, f64, bool)> {
        match *self {}
    }
}
