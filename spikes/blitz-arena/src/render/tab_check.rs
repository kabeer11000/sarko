//! A tab never shows another tab's page, whatever overflows vello's buffers on the way
//! (render_guard.rs `poison`). Runs on the inline GPU renderer, whose output texture is read
//! after every frame; skipped without a GPU.

use super::{Backend, GpuDevice, Link, Renderer};
use crate::arena::Arena;
use blitz_dom::DocumentConfig;
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use vello::low_level::vello_encoding::BumpAllocators;
use vello::wgpu;

const W: u32 = 640;
const H: u32 = 480;

struct Window {
    dev: GpuDevice,
    r: Renderer,
    out: wgpu::Texture,
    arena: Arena,
    /// Tabs 1 and 2.
    pages: [HtmlDocument; 2],
}

fn page(colour: &str) -> HtmlDocument {
    let text = "@%&k gm%h ".repeat(900);
    let html = format!("<style>body{{margin:0;background:{colour};color:#fff;font:7px sans-serif}}</style><body>{text}");
    let mut doc = HtmlDocument::from_html(&html, DocumentConfig { viewport: Some(Viewport::new(W, H, 1.0, ColorScheme::Light)), ..Default::default() });
    doc.resolve_at_time_origin();
    doc
}

impl Window {
    fn open() -> Option<Window> {
        let dev = GpuDevice::open().ok()?;
        let mut r = Renderer::on_device(&dev, W, H).ok()?;
        let out = dev.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        assert!(r.set_output(&out.create_view(&Default::default())));
        Some(Window { dev, r, out, arena: Arena::create().expect("arena"), pages: [page("#c00000"), page("#0030c0")] })
    }

    fn gpu(&mut self) -> &mut crate::render_gpu::GpuRender {
        match &mut self.r.backend {
            Backend::Gpu(g) => match &mut g.link {
                Link::Inline(r) => r,
                Link::Thread(_) => unreachable!("on_device is inline"),
            },
            _ => unreachable!("on_device is the GPU"),
        }
    }

    /// Buffers so small that the next frames overflow, one buffer after another.
    fn shrink(&mut self) {
        let k = 64;
        self.gpu().vello.dynamic_sizes = Some(BumpAllocators { failed: 0, binning: k, ptcl: 8 * k, tile: k, seg_counts: k, segments: k, blend: k, lines: k });
    }

    fn frame(&mut self, tab: u64) {
        self.r.set_tab(tab);
        self.r.paint_document(&self.arena, &mut self.pages[tab as usize - 1], (0, 0, W, H));
        self.r.present();
    }

    fn wait(&self) {
        let _ = self.dev.device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// Frames until one was not held back.
    fn settle(&mut self, tab: u64) -> Vec<u8> {
        for _ in 0..30 {
            self.frame(tab);
            self.wait();
            if !self.r.take_repaint() {
                return self.shown();
            }
        }
        panic!("tab {tab}: every frame is held back");
    }

    fn shown(&self) -> Vec<u8> {
        let stride = (W * 4).next_multiple_of(256);
        let buf = self.dev.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: (stride * H) as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut enc = self.dev.device.create_command_encoder(&Default::default());
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None };
        enc.copy_texture_to_buffer(self.out.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout }, self.out.size());
        self.dev.queue.submit([enc.finish()]);
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        self.wait();
        let data = buf.slice(..).get_mapped_range().expect("mapped");
        data.chunks_exact(stride as usize).flat_map(|row| &row[..W as usize * 4]).copied().collect()
    }
}

/// Pixels of `a` and `b` that differ by more than rounding: (count, first).
fn diff(a: &[u8], b: &[u8]) -> Option<(usize, (usize, usize))> {
    let far: Vec<usize> = (0..a.len() / 4).filter(|&i| (0..4).any(|k| a[4 * i + k].abs_diff(b[4 * i + k]) > 2)).collect();
    far.first().map(|&i| (far.len(), (i % W as usize, i / W as usize)))
}

fn same(a: &[u8], b: &[u8]) -> bool {
    diff(a, b).is_none()
}

#[test]
fn overflowing_tab_switch_shows_one_page() {
    let Some(mut w) = Window::open() else { return };
    let one = w.settle(1);
    let two = w.settle(2);
    assert!(!same(&one, &two));
    // `asks`: how often the main thread looks for held-back frames (never: it paints on).
    for asks in [1, 3, usize::MAX] {
        assert_eq!(diff(&w.settle(1), &one), None, "asks {asks}");
        w.shrink();
        let mut held = 0;
        for i in 1..40 {
            w.frame(2);
            let shown = w.shown();
            assert!(same(&shown, &one) || same(&shown, &two), "asks {asks}, frame {i}: {:?} px from tab 1, {:?} from tab 2", diff(&shown, &one), diff(&shown, &two));
            held += u32::from(same(&shown, &one));
            if i % asks == 0 {
                w.r.take_repaint();
            }
        }
        assert!(held > 0, "asks {asks}: nothing overflowed");
        assert_eq!(diff(&w.shown(), &two), None, "asks {asks}: the switch never showed");
    }
    // Another tab's frame is never a partial repaint.
    w.r.set_tab(1);
    assert!(!w.r.paint_document_partial(&mut w.pages[0], (0, 0, W, H), [0.0, 0.0, 20.0, 20.0]));
}

/// `only_region` (the load line): that rectangle changes, the rest of the shown frame stays.
#[test]
fn only_region_keeps_the_rest_of_the_frame() {
    let Some(mut w) = Window::open() else { return };
    let one = w.settle(1);
    // Never right after a tab switch.
    w.r.set_tab(2);
    assert!(!w.r.only_region((0, 0, W, 40)));
    w.r.set_tab(1);
    w.frame(1);
    assert!(w.r.only_region((0, 0, W, 40)));
    w.r.fill((0, 0, W, H), 0x00ff00);
    w.r.present();
    let shown = w.shown();
    let row = W as usize * 4;
    assert_eq!(shown[..4], [0, 255, 0, 255]);
    assert_eq!(diff(&shown[40 * row..], &one[40 * row..]), None);
}

/// A frame whose counters found no free slot is still found out.
#[test]
fn overflow_with_a_full_ring_is_reported() {
    let Some(mut w) = Window::open() else { return };
    let two = w.settle(2);
    let one = w.settle(1);
    w.shrink();
    w.gpu().guard.hold_ring(true);
    w.frame(2);
    assert_eq!(diff(&w.shown(), &one), None);
    w.gpu().guard.hold_ring(false);
    assert!(w.gpu().guard.pending() && !w.gpu().guard.idle());
    // Its items are kept by the next frame, which overflows nothing.
    w.frame(2);
    assert_eq!(diff(&w.shown(), &one), None);
    assert_eq!(diff(&w.settle(2), &two), None);
    assert!(w.gpu().guard.idle());
}
