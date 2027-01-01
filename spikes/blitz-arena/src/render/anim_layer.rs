//! Compositor animation (tasks/compositor-layers.md, H3): while the only thing moving is one
//! element's CSS transform / opacity animation, the frame is three textures (what is painted
//! before the element, the element without its transform at full opacity, what is painted after
//! it) and one compute pass that puts them together with this frame's matrix and alpha. vello
//! runs only when one of the three changes, so normally once per animation.
//!
//! The document is still painted (recorded and cut, render_layers.rs `paint_parts`) every frame,
//! so a change to anything it draws re-renders that part. Whole-frame paints, and so static and
//! finished frames, do not come here. Pixels differ slightly from a whole paint while the
//! animation runs: the element is resampled bilinearly. SARKO_ANIM_LAYER=0 turns it off (A/B).
//!
//! The textures are GPU resources and the scenes hold outside blobs only (invariants 2 and 4).

use crate::render::Mirror;
use crate::render_fx::FxJob;
use crate::render_guard::{FrameGuard, Part};
use crate::render_layers::{paint_parts, scene_hash};
use crate::render_list::Rect;
use anyrender::recording::RenderCommand;
use anyrender::Scene as Recording;
use anyrender_vello::VelloScenePainter;
use std::cell::RefCell;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use vello::kurbo::{Affine, Rect as KRect};
use vello::peniko::{Color, Fill};
use vello::wgpu;

/// One composited animation frame.
#[derive(Clone)]
pub(crate) struct AnimFrame {
    /// The window rectangle it replaces; `below` and `above` are painted from its origin.
    pub rect: Rect,
    /// The element's own rectangle before its transform (window px); `element` starts there.
    pub source: Rect,
    /// Below the element, the element, above it.
    pub scenes: [Arc<vello::Scene>; 3],
    /// Window px to window px before the element's transform; None: the element has no area.
    pub inverse: Option<[f64; 6]>,
    pub alpha: f32,
    /// Where the element is this frame (anim/throttle.rs).
    pub motion: crate::anim::throttle::Motion,
}

impl AnimFrame {
    /// The same frame in coordinates of which (x, y) is (`to.0`, `to.1`) here: a page process's
    /// frame (ipc/scene/layers.rs) is relative to the page's region.
    pub fn moved(mut self, from: (u32, u32), to: (u32, u32)) -> AnimFrame {
        let at = |r: Rect| (r.0 - from.0 + to.0, r.1 - from.1 + to.1, r.2, r.3);
        (self.rect, self.source) = (at(self.rect), at(self.source));
        let d = vello::kurbo::Vec2::new(to.0 as f64 - from.0 as f64, to.1 as f64 - from.1 as f64);
        self.inverse = self.inverse.map(|m| (Affine::translate(d) * Affine::new(m) * Affine::translate(-d)).as_coeffs());
        self.motion.quad.chunks_exact_mut(2).for_each(|p| (p[0], p[1]) = (p[0] + d.x, p[1] + d.y));
        self
    }

    /// What each part draws, with its size.
    pub fn hashes(&self) -> [u64; 3] {
        std::array::from_fn(|i| {
            let size = if i == 1 { self.source } else { self.rect };
            let mut h = foldhash::fast::FixedState::default().build_hasher();
            scene_hash(&mut h, &self.scenes[i]);
            h.write_u32(size.2);
            h.write_u32(size.3);
            h.finish()
        })
    }

    /// Draw it with vello, for a frame that is painted whole.
    pub fn flat(&self, into: &mut vello::Scene) {
        let r = |r: Rect| KRect::new(r.0 as f64, r.1 as f64, (r.0 + r.2) as f64, (r.1 + r.3) as f64);
        let at = |r: Rect| Affine::translate((r.0 as f64, r.1 as f64));
        into.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &r(self.rect));
        into.fill(Fill::NonZero, Affine::IDENTITY, Color::WHITE, None, &r(self.rect));
        into.append(&self.scenes[0], Some(at(self.rect)));
        if let Some(m) = self.inverse {
            let m = Affine::new(m).inverse();
            into.push_layer(Fill::NonZero, vello::peniko::Mix::Normal, self.alpha, m, &r(self.source));
            into.append(&self.scenes[1], Some(m * at(self.source)));
            into.pop_layer();
        }
        into.append(&self.scenes[2], Some(at(self.rect)));
        into.pop_layer();
    }
}

fn union(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.0.min(b.0), a.1.min(b.1));
    (x, y, (a.0 + a.2).max(b.0 + b.2) - x, (a.1 + a.3).max(b.1 + b.3) - y)
}

fn contains(outer: KRect, r: KRect) -> bool {
    r.x0 >= outer.x0 - 0.5 && r.y0 >= outer.y0 - 0.5 && r.x1 <= outer.x1 + 0.5 && r.y1 <= outer.y1 + 0.5
}

/// Paint `node` of `doc` for the compositor. `region` is the content region and `damage` what
/// the animation changes (window px), `grow` how far the element paints outside its boxes
/// (device px, 1 of it antialiasing). None: not possible this frame, paint it as before.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint(
    doc: &blitz_dom::BaseDocument,
    scale: f64,
    region: Rect,
    damage: Rect,
    node: blitz_dom::NodeId,
    grow: f64,
    mirror: &RefCell<Mirror>,
    fx: &RefCell<blitz_paint::EffectsCache>,
    jobs: &mut Vec<FxJob>,
    keeps: &mut Vec<u64>,
) -> Option<AnimFrame> {
    let (x, y, w, h) = region;
    let window = KRect::new(x as f64, y as f64, (x + w) as f64, (y + h) as f64);
    let mut rect = damage;
    // A second pass only when the element's own box reaches outside what was painted.
    for _ in 0..2 {
        let cull = KRect::new((rect.0 - x) as f64, (rect.1 - y) as f64, (rect.0 - x + rect.2) as f64, (rect.1 - y + rect.3) as f64);
        let parts = paint_parts(node, mirror, jobs, keeps, |p| {
            use anyrender::PaintScene;
            p.push_clip_layer(Fill::NonZero, Affine::IDENTITY, &window);
            blitz_paint::paint_scene_culled(p, doc, scale, w, h, x, y, fx, cull);
            p.pop_layer();
        })?;
        let d = parts.detached;
        let own = d.bounds.inflate(grow, grow).expand();
        let [a, b, c, dd, ..] = d.matrix.as_coeffs();
        // Enlarged, the texture would blur; cut by a clip once moved, it would not be.
        // ponytail: render the element at its largest scale to lift the first.
        if !contains(window, own) || a * a + b * b > 1.002 || c * c + dd * dd > 1.002 || !contains(parts.clip, d.matrix.transform_rect_bbox(d.bounds.inflate(grow - 1.0, grow - 1.0))) {
            return None;
        }
        if own.width() < 1.0 || own.height() < 1.0 {
            return None;
        }
        let source = (own.x0 as u32, own.y0 as u32, own.width() as u32, own.height() as u32);
        let all = union(rect, source);
        if all != rect {
            rect = all;
            continue;
        }
        if rect.2 as u64 * rect.3 as u64 * 2 > w as u64 * h as u64 {
            return None;
        }
        let scene = |cmds: Vec<RenderCommand>, at: Rect| {
            let mut s = vello::Scene::new();
            Recording { tolerance: 0.1, commands: cmds }.replay(&mut VelloScenePainter::new(&mut s), Affine::translate((-(at.0 as f64), -(at.1 as f64))));
            Arc::new(s)
        };
        let k = d.matrix.as_coeffs();
        let at = |x: f64, y: f64| [k[0] * x + k[2] * y + k[4], k[1] * x + k[3] * y + k[5]];
        let b = d.bounds;
        let q = [at(b.x0, b.y0), at(b.x1, b.y0), at(b.x0, b.y1), at(b.x1, b.y1)];
        let quad = [q[0][0], q[0][1], q[1][0], q[1][1], q[2][0], q[2][1], q[3][0], q[3][1]];
        return Some(AnimFrame {
            motion: crate::anim::throttle::Motion { quad, alpha: d.alpha },
            rect,
            source,
            scenes: [scene(parts.below, rect), scene(parts.element, source), scene(parts.above, rect)],
            inverse: (d.matrix.determinant().abs() > 1e-6).then(|| d.matrix.inverse().as_coeffs()),
            alpha: d.alpha,
        });
    }
    None
}

const WGSL: &str = r#"
struct Op { rect: vec4<i32>, source: vec4<i32>, m: vec4<f32>, t: vec4<f32> };
@group(0) @binding(0) var below: texture_2d<f32>;
@group(0) @binding(1) var element: texture_2d<f32>;
@group(0) @binding(2) var above: texture_2d<f32>;
@group(0) @binding(3) var dst: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(4) var<uniform> op: Op;

// An element texel, premultiplied; transparent outside it.
fn texel(p: vec2<i32>) -> vec4<f32> {
    if (p.x < 0 || p.y < 0 || p.x >= op.source.z || p.y >= op.source.w) { return vec4<f32>(0.0); }
    let c = textureLoad(element, p, 0);
    return vec4<f32>(c.rgb * c.a, c.a);
}

@compute @workgroup_size(8, 8)
fn composite(@builtin(global_invocation_id) id: vec3<u32>) {
    let l = vec2<i32>(id.xy);
    if (l.x >= op.rect.z || l.y >= op.rect.w) { return; }
    let p = l + op.rect.xy;
    var c = textureLoad(below, l, 0).rgb;
    let c0 = vec2<f32>(p) + 0.5;
    let q = vec2<f32>(op.m.x * c0.x + op.m.z * c0.y + op.t.x, op.m.y * c0.x + op.m.w * c0.y + op.t.y) - vec2<f32>(op.source.xy) - 0.5;
    let f = floor(q);
    let k = q - f;
    let i = vec2<i32>(f);
    let e = mix(mix(texel(i), texel(i + vec2<i32>(1, 0)), k.x), mix(texel(i + vec2<i32>(0, 1)), texel(i + vec2<i32>(1, 1)), k.x), k.y) * op.t.z;
    c = e.rgb + c * (1.0 - e.a);
    let a = textureLoad(above, l, 0);
    c = a.rgb * a.a + c * (1.0 - a.a);
    textureStore(dst, p, vec4<f32>(c, 1.0));
}
"#;

struct Gpu {
    pipeline: wgpu::ComputePipeline,
    uniform: wgpu::Buffer,
}

/// The render side: the three textures and the composite.
#[derive(Default)]
pub(crate) struct AnimLayers {
    gpu: Option<Gpu>,
    /// Scene hash and texture of each part.
    parts: [Option<(u64, wgpu::TextureView)>; 3],
    /// What the shown frame holds, if its last change was a composite of this.
    shown: Option<u64>,
    /// The composite's bind group and the target it writes; dropped when a part changes.
    bind: Option<(wgpu::TextureView, wgpu::BindGroup)>,
    /// The last `render` rendered a part with vello.
    pub rendered: bool,
}

impl AnimLayers {
    /// Forget everything (overflow, resize: the textures or the shown frame may be wrong).
    pub fn clear(&mut self) {
        self.parts = Default::default();
        self.bind = None;
        self.shown = None;
    }

    /// The shown frame was written by something else.
    pub fn dirty(&mut self) {
        self.shown = None;
    }

    /// Render the parts of `f` that changed. False: the shown frame already holds exactly this
    /// composite (the animation is between two visible steps).
    pub fn render(&mut self, f: &AnimFrame, vello: &mut vello::Renderer, guard: &mut FrameGuard, device: &wgpu::Device, queue: &wgpu::Queue) -> Result<bool, vello::Error> {
        self.rendered = false;
        let hasher = foldhash::fast::FixedState::default();
        let mut all = hasher.build_hasher();
        for v in [f.rect, f.source] {
            for v in [v.0, v.1, v.2, v.3] {
                all.write_u32(v);
            }
        }
        for v in f.inverse.unwrap_or_default() {
            all.write_u64(v.to_bits());
        }
        all.write_u32(f.alpha.to_bits());
        for (i, (scene, hash)) in f.scenes.iter().zip(f.hashes()).enumerate() {
            let size = if i == 1 { f.source } else { f.rect };
            all.write_u64(hash);
            if self.parts[i].as_ref().is_some_and(|(old, _)| *old == hash) {
                continue;
            }
            let view = crate::render_gpu::target_view(device, size.2, size.3, wgpu::TextureUsages::TEXTURE_BINDING);
            let base_color = if i == 0 { Color::WHITE } else { Color::TRANSPARENT };
            let params = vello::RenderParams { base_color, width: size.2, height: size.3, antialiasing_method: vello::AaConfig::Area };
            self.parts[i] = None;
            self.bind = None;
            self.rendered = true;
            guard.render(vello, device, queue, scene, &view, &params, Part::Items)?;
            self.parts[i] = Some((hash, view));
        }
        let all = Some(all.finish());
        Ok(std::mem::replace(&mut self.shown, all) != all)
    }

    /// Record the composite of `f` (after `render`) into `target` (window-sized).
    pub fn composite(&mut self, f: &AnimFrame, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, device: &wgpu::Device, queue: &wgpu::Queue) {
        let [Some((_, below)), Some((_, element)), Some((_, above))] = &self.parts else { return };
        let gpu = self.gpu.get_or_insert_with(|| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("sarko-anim"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
            Gpu {
                pipeline: device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label: Some("sarko-anim"), layout: None, module: &module, entry_point: Some("composite"), compilation_options: Default::default(), cache: None }),
                uniform: device.create_buffer(&wgpu::BufferDescriptor { label: Some("sarko-anim"), size: 64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false }),
            }
        });
        // No inverse (scale(0)): alpha 0 draws nothing of the element.
        let m = f.inverse.unwrap_or_default().map(|v| v as f32);
        let alpha = if f.inverse.is_some() { f.alpha } else { 0.0 };
        let (r, s) = (f.rect, f.source);
        let words: [u32; 16] = [
            r.0, r.1, r.2, r.3,
            s.0, s.1, s.2, s.3,
            m[0].to_bits(), m[1].to_bits(), m[2].to_bits(), m[3].to_bits(),
            m[4].to_bits(), m[5].to_bits(), alpha.to_bits(), 0,
        ];
        let mut bytes = [0u8; 64];
        for (b, w) in bytes.chunks_exact_mut(4).zip(words) {
            b.copy_from_slice(&w.to_le_bytes());
        }
        queue.write_buffer(&gpu.uniform, 0, &bytes);
        let view = |binding, v| wgpu::BindGroupEntry { binding, resource: wgpu::BindingResource::TextureView(v) };
        if self.bind.as_ref().is_none_or(|(t, _)| t != target) {
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sarko-anim"),
                layout: &gpu.pipeline.get_bind_group_layout(0),
                entries: &[view(0, below), view(1, element), view(2, above), view(3, target), wgpu::BindGroupEntry { binding: 4, resource: gpu.uniform.as_entire_binding() }],
            });
            self.bind = Some((target.clone(), bind));
        }
        let Some((_, bind)) = &self.bind else { return };
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(&gpu.pipeline);
        pass.set_bind_group(0, bind, &[]);
        pass.dispatch_workgroups(r.2.div_ceil(8), r.3.div_ceil(8), 1);
    }
}
