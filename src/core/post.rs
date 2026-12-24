//! Cross-thread post queue and the idle flush (layout + accessibility).

use super::{REG, flush_models, guarded, lock_unpoison, wake_answered, with};
use crate::backend::{Backend, Native as B};
use crate::layout;
use crate::types::{Size, WidgetId};
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

type Job = Box<dyn FnOnce() + Send>;

/// The closures posted to one UI thread, and whether that thread has been asked to wake up for them.
#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// A wake-up was requested and `drain_posted` has not run since: further posts need none.
    wake_pending: bool,
}

/// Posted jobs, per target (UI) thread, so independent toolkit instances (tests) never steal
/// each other's work. A normal app has exactly one UI thread.
static QUEUES: Mutex<Option<HashMap<std::thread::ThreadId, Queue>>> = Mutex::new(None);
/// The thread that most recently completed `init`: where `post` from other threads is delivered.
pub(super) static UI_THREAD: Mutex<Option<std::thread::ThreadId>> = Mutex::new(None);

// ---------------------------------------------------------------- post queue

/// Queue `f` for the UI thread: the calling thread itself when it owns a toolkit instance,
/// otherwise the thread that called `init`.
pub fn post(f: impl FnOnce() + Send + 'static) {
    let own = REG
        .try_with(|c| c.try_borrow().map_or(true, |g| g.is_some()))
        .unwrap_or(false);
    let me = std::thread::current().id();
    let target = if own {
        me
    } else {
        lock_unpoison(&UI_THREAD).unwrap_or(me)
    };
    post_to(target, f);
}

/// Queue `f` for a specific UI thread.
pub fn post_to(target: std::thread::ThreadId, f: impl FnOnce() + Send + 'static) {
    let need_wake = {
        let mut queues = lock_unpoison(&QUEUES);
        let q = queues
            .get_or_insert_with(HashMap::new)
            .entry(target)
            .or_default();
        q.jobs.push_back(Box::new(f));
        !std::mem::replace(&mut q.wake_pending, true)
    };
    if need_wake {
        B::wake();
    }
}

/// Backend entry point: called on the main thread after `Backend::wake`. Runs queued closures
/// (a snapshot, so closures that post again run on the next wake) and then flushes layout/a11y.
pub fn drain_posted() {
    wake_answered();
    let me = std::thread::current().id();
    // clear the flag before reading the queue, so a closure posted after the read wakes us again
    let batch = lock_unpoison(&QUEUES)
        .as_mut()
        .and_then(|m| m.get_mut(&me))
        .map(|q| {
            q.wake_pending = false;
            std::mem::take(&mut q.jobs)
        })
        .unwrap_or_default();
    for job in batch {
        guarded(job);
    }
    flush();
}

/// Bound cascading layout/a11y passes during a single flush.
const MAX_FLUSH_PASSES: usize = 4;

/// Apply pending layout and notify the backend of accessibility changes. Also available as `App::update()`.
pub fn flush() {
    flush_models();
    for _ in 0..MAX_FLUSH_PASSES {
        let (lay, a11y) = match with(|r| {
            r.scheduled = false;
            (
                std::mem::take(&mut r.dirty_layout),
                std::mem::take(&mut r.dirty_a11y),
            )
        }) {
            Some(x) => x,
            None => return,
        };
        if lay.is_empty() && a11y.is_empty() {
            break;
        }
        for w in lay {
            layout_window(w);
        }
        for w in a11y {
            if with(|r| r.nodes.contains_key(&w)).unwrap_or(false) {
                B::a11y_changed(w);
            }
        }
    }
    flush_canvases();
}

/// Run pending `Canvas::on_paint` callbacks (after layout so bounds are current) and push their
/// display lists to the backend. Runs outside any native paint frame and without holding registry
/// borrows.
pub fn flush_canvases() {
    let pending: Vec<(WidgetId, Size)> = with(|r| {
        r.nodes
            .iter()
            .filter_map(|(&id, n)| {
                let c = n.canvas()?;
                c.paint.as_ref()?;
                let sz = Size::new(n.bounds.w, n.bounds.h);
                let size_changed = sz.w > 0 && sz.h > 0 && sz != c.painted_size;
                (c.dirty || size_changed).then_some((id, sz))
            })
            .collect()
    })
    .unwrap_or_default();
    for (id, sz) in pending {
        let cb = with(|r| {
            let c = r.nodes.get_mut(&id)?.canvas_mut()?;
            c.dirty = false;
            c.painted_size = sz;
            c.paint.take()
        })
        .flatten();
        let Some(mut cb) = cb else { continue };
        let mut p = crate::types::Painter::new();
        guarded(|| cb(&mut p, sz.w, sz.h));
        let cmds = p.finish();
        let alive = with(|r| {
            if let Some(c) = r.nodes.get_mut(&id).and_then(|n| n.canvas_mut()) {
                if c.paint.is_none() {
                    c.paint = Some(cb);
                }
                c.cmds = cmds.clone();
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
        if alive {
            B::set(id, &crate::backend::Prop::Canvas(&cmds));
        }
    }
}

/// Compute and apply layout for one window now.
pub fn layout_window(w: WidgetId) {
    let jobs = with(|r| {
        r.dirty_layout.remove(&w);
        layout::compute(r, w)
    })
    .unwrap_or_default();
    for (id, prop) in jobs {
        B::set(id, &prop);
    }
    flush_canvases();
}
