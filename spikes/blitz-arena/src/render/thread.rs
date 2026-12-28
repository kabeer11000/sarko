//! `GpuRender` on its own thread (render_gpu.rs module doc): frames in, what the main thread
//! must know back without blocking it.

use super::{Frame, GpuRender};
use crate::offthread;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;

enum Msg {
    /// The frame, and when it was handed over (us since the epoch).
    Frame(Frame, u64),
    Resize(u32, u32),
    Trim,
    /// The wheel moved or a press landed (src/offthread.rs, src/press.rs).
    Wake,
}

/// What the render thread reports back without blocking the main thread.
#[derive(Default)]
struct Shared {
    repaint: AtomicBool,
    /// The main thread found no frame credit: wake the window when the queued frame is taken.
    wanted: AtomicBool,
    /// `FrameGuard::poisoned`.
    poisoned: AtomicBool,
    /// f64 bits of the last GPU frame time, ms, and its parts (render_guard::Part).
    gpu_ms: AtomicU64,
    gpu_parts: [AtomicU64; 4],
}

/// `GpuRender` on its own thread.
pub(crate) struct RenderThread {
    tx: Option<mpsc::Sender<Msg>>,
    /// The render thread took the frame sent.
    taken: mpsc::Receiver<()>,
    /// A frame is queued and `taken` has not said otherwise: the one credit is used.
    queued: Cell<bool>,
    /// Rendered frames come back for reuse (scene and job vectors keep their capacity).
    back: mpsc::Receiver<Frame>,
    shared: Arc<Shared>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl RenderThread {
    pub(crate) fn spawn(mut r: GpuRender) -> RenderThread {
        // One frame credit: at most one frame waits while another renders (the main thread is
        // never more than a frame ahead). The main thread asks `ready` before painting and never
        // waits. The channel itself never blocks: the window thread sends scroll wakes through it.
        // SARKO_RENDER_DELAY_MS=<ms> (tests): an artificially slow render thread, which logs when
        // each frame was handed over and presented.
        let delay = std::env::var("SARKO_RENDER_DELAY_MS").ok().and_then(|v| v.parse().ok()).map(std::time::Duration::from_millis);
        let (tx, rx) = mpsc::channel::<Msg>();
        let (took, taken) = mpsc::channel();
        let wake = std::sync::Mutex::new(tx.clone());
        offthread::set_wake(Some(Box::new(move || {
            let _ = wake.lock().map(|tx| tx.send(Msg::Wake));
        })));
        r.threaded = true;
        let (back_tx, back) = mpsc::channel();
        let shared = Arc::new(Shared::default());
        let sh = shared.clone();
        let handle = std::thread::Builder::new()
            .name("sarko-render".into())
            .spawn(move || {
                // SARKO_PROF_RENDER=<file>: sample this thread (src/prof.rs) for SARKO_PROF_SECS
                // (default 20) s, then write the samples (scripts/perf/prof.py, tasks/gpu-cost.md).
                let secs = std::env::var("SARKO_PROF_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(20u64);
                let mut prof = std::env::var_os("SARKO_PROF_RENDER").and_then(|p| Some((crate::prof::Prof::start()?, std::path::PathBuf::from(p), std::time::Instant::now() + std::time::Duration::from_secs(secs))));
                // A message read while collapsing wakes.
                let mut held_back = None;
                loop {
                    if prof.as_ref().is_some_and(|(_, _, end)| std::time::Instant::now() >= *end)
                        && let Some((p, path, _)) = prof.take()
                    {
                        let _ = p.finish(&path);
                    }
                    // While a frame's counters are on their way, look for them: a held-back frame
                    // must be repainted even if nothing else changes. Otherwise (idle) wait for
                    // the next message without waking.
                    let msg = if let Some(m) = held_back.take() {
                        Ok(m)
                    } else if r.scrolling() {
                        // Present paces the steps; a new frame or resize goes first.
                        rx.try_recv().map_err(|e| match e {
                            mpsc::TryRecvError::Empty => {
                                r.redraw();
                                mpsc::RecvTimeoutError::Timeout
                            }
                            mpsc::TryRecvError::Disconnected => mpsc::RecvTimeoutError::Disconnected,
                        })
                    } else if let Some(wait) = r.overlay_wait() {
                        rx.recv_timeout(wait)
                    } else if r.in_flight.is_empty() && !r.guard.pending() {
                        rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    } else {
                        rx.recv_timeout(std::time::Duration::from_millis(16))
                    };
                    match msg {
                        Ok(Msg::Wake) => {
                            held_back = std::iter::from_fn(|| rx.try_recv().ok()).find(|m| !matches!(m, Msg::Wake));
                            r.press_tick();
                            r.redraw();
                        }
                        Ok(Msg::Frame(mut f, handed)) => {
                            let _ = took.send(());
                            if sh.wanted.swap(false, Ordering::SeqCst) {
                                crate::chrome::win::wake_window();
                            }
                            if let Some(d) = delay {
                                std::thread::sleep(d);
                            }
                            r.frame(&mut f, &mut []);
                            if delay.is_some() {
                                eprintln!("slow render: handed={handed} presented={}", crate::framelog::now_us());
                            }
                            let _ = back_tx.send(f);
                        }
                        Ok(Msg::Resize(w, h)) => r.resize(w, h),
                        Ok(Msg::Trim) => r.trim(),
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            r.press_tick();
                            if !r.scrolling() {
                                r.redraw();
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                    let repaint = r.take_repaint();
                    sh.poisoned.store(r.guard.poisoned(), Ordering::Release);
                    if repaint {
                        sh.repaint.store(true, Ordering::Release);
                        crate::chrome::win::wake_window(); // an idle main loop sleeps
                    }
                    sh.gpu_ms.store(r.guard.gpu_ms.to_bits(), Ordering::Relaxed);
                    for (a, v) in sh.gpu_parts.iter().zip(r.guard.gpu_parts) {
                        a.store(v.to_bits(), Ordering::Relaxed);
                    }
                }
            })
            .expect("spawn render thread");
        RenderThread { tx: Some(tx), taken, queued: Cell::new(false), back, shared, handle: Some(handle) }
    }

    /// A frame to paint into: one the render thread finished with, or a new one.
    pub(crate) fn recycled(&self) -> Option<Frame> {
        self.back.try_recv().ok()
    }

    /// A frame can be sent without waiting. If not, the render thread wakes the window when it
    /// takes the queued one.
    pub(crate) fn ready(&self) -> bool {
        if self.queued.get() {
            // Before looking: a take after the look must see the flag.
            self.shared.wanted.swap(true, Ordering::SeqCst);
            self.queued.set(matches!(self.taken.try_recv(), Err(mpsc::TryRecvError::Empty)));
        }
        !self.queued.get()
    }

    /// Hand `f` over; false if the render thread is gone. Waits only if a frame is still queued
    /// (callers that did not ask `ready`): frames carry layer deltas, none is ever dropped.
    pub(crate) fn send(&self, f: Frame) -> bool {
        let Some(tx) = &self.tx else { return false };
        if self.queued.replace(false) && self.taken.recv().is_err() {
            return false;
        }
        self.queued.set(tx.send(Msg::Frame(f, crate::framelog::now_us())).is_ok());
        self.queued.get()
    }

    pub(crate) fn resize(&self, w: u32, h: u32) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Resize(w, h));
        }
    }

    pub(crate) fn trim(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Trim);
        }
    }

    pub(crate) fn take_repaint(&self) -> bool {
        self.shared.repaint.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn poisoned(&self) -> bool {
        self.shared.poisoned.load(Ordering::Acquire)
    }

    pub(crate) fn gpu_ms(&self) -> f64 {
        f64::from_bits(self.shared.gpu_ms.load(Ordering::Relaxed))
    }

    pub(crate) fn gpu_parts(&self) -> [f64; 4] {
        self.shared.gpu_parts.each_ref().map(|a| f64::from_bits(a.load(Ordering::Relaxed)))
    }
}

impl Drop for RenderThread {
    /// Stop the thread and wait for it: the surface it owns must go before the window.
    fn drop(&mut self) {
        offthread::set_wake(None); // holds a sender
        offthread::set_hint(Err("no-render-thread"));
        self.tx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
