//! Broker side of one content process: spawn (sandboxed), message pipe, frame section, and
//! the network service. `Fetch` requests are answered on worker threads with `net.rs`, so
//! the broker's cookie jar, proxy and user agent apply to every tab.

use super::win::{self, Child, Sandbox, Section};
use super::{recv, send, Msg};
use std::fs::File;
use std::io;
use std::os::windows::io::FromRawHandle;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Spawn<'a> {
    pub exe: &'a std::path::Path,
    pub sandbox: Sandbox,
    /// Frame size in pixels (the section holds one w * h 0RGB frame).
    pub w: u32,
    pub h: u32,
    /// Per-profile hash seed: every arena of a profile must hash identically.
    pub seed: u64,
    /// Job memory cap per content process (0 = none).
    pub memory_limit: usize,
    /// Serve file: URLs to this process (off: a content process could read any file).
    pub allow_file: bool,
}

pub struct Content {
    pub child: Child,
    tx: Arc<Mutex<File>>,
    pub rx: Receiver<Msg>,
    section: Section,
    pub w: u32,
    pub h: u32,
    pub spawned: Instant,
}

impl Content {
    pub fn spawn(o: &Spawn) -> io::Result<Content> {
        let spawned = Instant::now();
        let (to_r, to_w) = win::pipe(true)?;
        let (from_r, from_w) = win::pipe(false)?;
        let bytes = (o.w * o.h * 4) as usize;
        let section = Section::create(bytes)?;
        let cmd = format!(
            "\"{}\" --content {} {} {} {} {} {}",
            o.exe.display(),
            to_r.0 as usize,
            from_w.0 as usize,
            section.handle.0 as usize,
            o.w,
            o.h,
            o.seed
        );
        let child = win::spawn(&cmd, &[to_r.0, from_w.0, section.handle.0], o.sandbox, o.memory_limit)?;
        drop((to_r, from_w)); // the child's ends; our copies would keep EOF from arriving
        // Safety: we own these pipe ends; File closes them.
        let tx = Arc::new(Mutex::new(unsafe { File::from_raw_handle(to_w.into_raw()) }));
        let mut from = unsafe { File::from_raw_handle(from_r.into_raw()) };
        let (mtx, rx) = channel();
        let (net_tx, allow_file, pid) = (tx.clone(), o.allow_file, child.pid);
        std::thread::spawn(move || loop {
            match recv(&mut from) {
                Ok(Some(Msg::Fetch { id, url, method, kind, headers, body })) => {
                    let tx = net_tx.clone();
                    std::thread::spawn(move || {
                        let res = if url.starts_with("file:") && !allow_file {
                            Err("file: URLs are not served to content processes".into())
                        } else {
                            crate::net::fetch_kind(&url, &method, body, &headers, &kind)
                        };
                        let _ = send(&mut *tx.lock().unwrap(), &Msg::FetchDone { id, res });
                    });
                }
                Ok(Some(m)) => {
                    if mtx.send(m).is_err() {
                        return;
                    }
                }
                Ok(None) => return,
                Err(e) => {
                    eprintln!("broker: content process {pid}: {e}; dropping it");
                    return;
                }
            }
        });
        Ok(Content { child, tx, rx, section, w: o.w, h: o.h, spawned })
    }

    pub fn send(&self, m: &Msg) -> io::Result<()> {
        send(&mut *self.tx.lock().unwrap(), m)
    }

    /// Next message, None on timeout; Err when the process is gone (pipe closed).
    pub fn recv(&self, timeout: Duration) -> Result<Option<Msg>, String> {
        match self.rx.recv_timeout(timeout) {
            Ok(m) => Ok(Some(m)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(match self.child.wait(1000) {
                Some(c) => format!("content process exited ({c:#x})"),
                None => "content process closed its pipe".into(),
            }),
        }
    }

    /// Wait for the first message `pick` accepts, skipping others (`Error` is returned as Err).
    pub fn wait_for<T>(&self, secs: u64, mut pick: impl FnMut(&Msg) -> Option<T>) -> Result<T, String> {
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(secs) {
            if let Some(m) = self.recv(Duration::from_millis(100))? {
                if let Msg::Error { text } = &m {
                    return Err(text.clone());
                }
                if let Some(v) = pick(&m) {
                    return Ok(v);
                }
            }
        }
        Err("timed out".into())
    }

    /// The last frame the process reported with `Frame` (valid until the next `Render`).
    pub fn frame(&self) -> &[u32] {
        // Safety: the section holds w * h u32s and lives as long as self.
        unsafe { std::slice::from_raw_parts(self.section.ptr as *const u32, (self.w * self.h) as usize) }
    }
}

impl Drop for Content {
    fn drop(&mut self) {
        if self.child.job.is_none() {
            self.child.kill(); // with a job, closing it kills the process
        }
    }
}
