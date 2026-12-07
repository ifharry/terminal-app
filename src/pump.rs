//! Lock-free-feeling asynchronous `FramePump` render thread with zero-allocation buffer recycling.
//!
//! Decouples capture + input from terminal PTY writes so:
//! 1. Input and X11/macOS events NEVER stall when the PTY backpressures.
//! 2. Intermediate frames are dropped automatically — always presenting the freshest frame.
//! 3. Capture and Kitty SIMD diff/swizzle/upload overlap in parallel!

use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use crate::kitty::{KittyRenderer, RenderStats};
use crate::tty::{KittyTransport, Tty};

#[derive(Debug, Clone, Copy)]
pub struct ResetSpec {
    pub cell_w: usize,
    pub cell_h: usize,
    pub pane_w: usize,
    pub pane_h: usize,
    pub cols: u16,
    pub rows: u16,
    pub use_cell_fit: bool,
}

struct PumpState {
    pending: Option<(Vec<u8>, usize, usize)>,
    recycled: Option<Vec<u8>>,
    reset_req: Option<ResetSpec>,
    stats: RenderStats,
    dropped: u64,
    stop: bool,
}

pub struct FramePump {
    shared: Arc<(Mutex<PumpState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl FramePump {
    pub fn spawn(tty: Arc<Tty>, transport: KittyTransport, initial_reset: ResetSpec) -> Self {
        let shared = Arc::new((
            Mutex::new(PumpState {
                pending: None,
                recycled: None,
                reset_req: Some(initial_reset),
                stats: RenderStats::default(),
                dropped: 0,
                stop: false,
            }),
            Condvar::new(),
        ));

        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("tapp-render".into())
            .spawn(move || {
                let mut renderer = KittyRenderer::new(transport);
                let (lock, cvar) = &*worker_shared;

                loop {
                    let (reset_req, frame) = {
                        let mut st = lock.lock().unwrap();
                        while st.reset_req.is_none() && st.pending.is_none() && !st.stop {
                            st = cvar.wait(st).unwrap();
                        }
                        if st.stop {
                            break;
                        }
                        (st.reset_req.take(), st.pending.take())
                    };

                    if let Some(r) = reset_req {
                        renderer.reset(
                            &tty,
                            r.cell_w,
                            r.cell_h,
                            r.pane_w,
                            r.pane_h,
                            r.cols,
                            r.rows,
                            r.use_cell_fit,
                        );
                    }

                    if let Some((mut buf, w, h)) = frame {
                        renderer.render_bgra(&tty, &mut buf, w, h);
                        let mut st = lock.lock().unwrap();
                        st.stats = renderer.stats.clone();
                        // Return the spent buffer to the capture thread for zero-alloc reuse
                        st.recycled = Some(buf);
                    }
                }
            })
            .expect("failed to spawn render thread");

        Self {
            shared,
            handle: Some(handle),
        }
    }

    /// Submits a freshly captured BGRA buffer to the render thread and returns a recycled buffer
    /// for the next capture (zero heap allocations once warmed up).
    pub fn submit(&self, buf: Vec<u8>, w: usize, h: usize) -> Vec<u8> {
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().unwrap();
        let displaced = st.pending.replace((buf, w, h));
        let recycle = if let Some((old_buf, _, _)) = displaced {
            st.dropped += 1;
            old_buf
        } else {
            st.recycled.take().unwrap_or_default()
        };
        cvar.notify_one();
        recycle
    }

    /// Resets renderer geometry on resize, dropping any stale queued frame.
    pub fn reset(&self, spec: ResetSpec) {
        let (lock, cvar) = &*self.shared;
        let mut st = lock.lock().unwrap();
        if let Some((old_buf, _, _)) = st.pending.take() {
            st.recycled = Some(old_buf);
        }
        st.reset_req = Some(spec);
        cvar.notify_one();
    }

    pub fn stats(&self) -> (RenderStats, u64) {
        let (lock, _) = &*self.shared;
        let st = lock.lock().unwrap();
        (st.stats.clone(), st.dropped)
    }

    pub fn stop(&mut self) {
        let (lock, cvar) = &*self.shared;
        {
            let mut st = lock.lock().unwrap();
            st.stop = true;
            cvar.notify_all();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for FramePump {
    fn drop(&mut self) {
        self.stop();
    }
}
