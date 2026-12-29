//! The one engine-to-embedder wake-up: something (a frame, a content process's message, a
//! popup call, a drag event) waits for the embedder's loop. Process-wide; does nothing until
//! the browser or a canvas host sets it (the last `set` wins).

use crate::arena;
use std::sync::{Arc, Mutex};

pub type Waker = Arc<dyn Fn() + Send + Sync>;

static WAKER: Mutex<Option<Waker>> = Mutex::new(None);

pub fn set(w: Option<Waker>) {
    arena::outside(|| *WAKER.lock().unwrap_or_else(|e| e.into_inner()) = w);
}

/// Any thread, also inside a tab arena: the closure runs outside it, without the lock held.
pub fn wake() {
    arena::outside(|| {
        let w = WAKER.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(w) = w {
            w();
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn wakes_from_inside_an_arena_on_another_thread() {
        let count = Arc::new(AtomicUsize::new(0));
        let n = count.clone();
        super::set(Some(Arc::new(move || {
            n.fetch_add(1, Ordering::Relaxed);
        })));
        std::thread::spawn(|| crate::arena::Arena::create().unwrap().enter(super::wake)).join().unwrap();
        super::set(None);
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
