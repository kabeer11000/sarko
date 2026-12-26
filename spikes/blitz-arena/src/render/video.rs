//! Video frames the render side puts on screen itself (tasks/media.md): the player publishes its
//! latest frame into an `Out`; a page painted as retained layers records the element's place as
//! its own item (render_layers `Body::Video`); the compositor samples the latest frame there and
//! the render thread redraws it without a frame from the engine, which may be blocked in a
//! script. There is no queue: a frame replaced before it was drawn is dropped.
//!
//! All of it is system heap, outside arenas (invariant 4).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use vello::peniko::{Blob, ImageAlphaType, ImageData, ImageFormat};

/// A frame on the GPU (media/share.rs): handles the renderer's device opens.
pub struct Surface {
    /// Unique per texture (the renderer keeps what it opened).
    pub(crate) id: u64,
    pub(crate) size: (u32, u32),
    /// NT handles of the texture and of the fence that reaches `value` once it is written.
    pub(crate) texture: isize,
    pub(crate) fence: isize,
    pub(crate) value: u64,
    /// A CPU copy, on demand; it also keeps the texture alive and out of reuse.
    pub(crate) pixels: Box<dyn Fn() -> Option<ImageData> + Send + Sync>,
}

/// What a player shows now.
#[derive(Clone)]
pub enum Picture {
    Pixels(ImageData),
    Surface(Arc<Surface>),
}

impl Picture {
    pub(crate) fn size(&self) -> (u32, u32) {
        match self {
            Picture::Pixels(i) => (i.width, i.height),
            Picture::Surface(s) => s.size,
        }
    }

    pub(crate) fn pixels(&self) -> Option<ImageData> {
        match self {
            Picture::Pixels(i) => Some(i.clone()),
            Picture::Surface(s) => (s.pixels)(),
        }
    }
}

/// The LUID of the renderer's adapter where it can open shared textures, else 0.
static ADAPTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn adapter() -> u64 {
    ADAPTER.load(Relaxed)
}

pub(crate) fn set_adapter(luid: u64) {
    ADAPTER.store(luid, Relaxed);
}

/// One player's frames as the renderer sees them.
#[derive(Default)]
pub struct Out {
    /// The latest frame, how far behind the media clock it was published (s), and when.
    latest: Mutex<Option<(Picture, f64, Instant)>>,
    serial: AtomicU64,
    /// The render thread's composite holds this video: new frames need no page paint.
    live: AtomicBool,
}

/// Any video in the composite (render.rs: no partial repaints then).
static ANY_LIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn any_live() -> bool {
    ANY_LIVE.load(Relaxed)
}

impl Out {
    /// The player thread: a frame to show now, `late` s after its time on the media clock.
    pub fn publish(&self, frame: Picture, late: f64) {
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some((frame, late, Instant::now()));
        self.serial.fetch_add(1, Relaxed);
        if self.live() {
            crate::offthread::wake();
        }
    }

    pub fn live(&self) -> bool {
        self.live.load(Relaxed)
    }

    pub(crate) fn set_live(&self, on: bool) {
        self.live.store(on, Relaxed);
        if on {
            ANY_LIVE.store(true, Relaxed);
        }
    }

    pub(crate) fn serial(&self) -> u64 {
        self.serial.load(Relaxed)
    }

    /// The latest frame, its serial and how far behind the media clock it is now (ms).
    pub(crate) fn latest(&self) -> Option<(u64, Picture, f64)> {
        let l = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        l.as_ref().map(|(f, late, at)| (self.serial(), f.clone(), (late + at.elapsed().as_secs_f64()) * 1e3))
    }
}

pub(crate) fn none_live() {
    ANY_LIVE.store(false, Relaxed);
}

thread_local! {
    /// Painting thread, while a page is recorded as layers: (placeholder blob id, source, frame)
    /// of the videos drawn and not yet taken by the recorder.
    static OFFERED: RefCell<Option<Vec<(u64, Arc<Out>, Picture)>>> = const { RefCell::new(None) };
}

/// Record a page as layers with `paint`; true with the result if a video was drawn somewhere the
/// recorder did not see it (under a CSS filter): that frame cannot be used.
pub(crate) fn capture<R>(paint: impl FnOnce() -> R) -> (R, bool) {
    OFFERED.set(Some(Vec::new()));
    let r = paint();
    (r, OFFERED.take().is_some_and(|v| !v.is_empty()))
}

/// The media painter, about to draw `out`'s latest frame: inside `capture`, a 1x1 stand-in to
/// draw scaled to the frame's place instead, and the frame's size. None: draw the pixels.
pub(crate) fn offer(out: &Arc<Out>) -> Option<(ImageData, (u32, u32))> {
    OFFERED.with_borrow_mut(|o| {
        let o = o.as_mut()?;
        let (_, picture, _) = out.latest()?;
        let size = picture.size();
        let stand_in = ImageData { data: Blob::from(vec![0, 0, 0, 255]), format: ImageFormat::Rgba8, alpha_type: ImageAlphaType::Alpha, width: 1, height: 1 };
        o.push((stand_in.data.id(), out.clone(), picture));
        Some((stand_in, size))
    })
}

/// The recorder met an image: the video it stands in for, if any.
pub(crate) fn take(id: u64) -> Option<(Arc<Out>, Picture)> {
    OFFERED.with_borrow_mut(|o| {
        let o = o.as_mut()?;
        let i = o.iter().position(|v| v.0 == id)?;
        let (_, out, frame) = o.swap_remove(i);
        Some((out, frame))
    })
}
