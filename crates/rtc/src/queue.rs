//! Single-threaded queue with async drain, for shard-local producer/consumer
//! pairs (room logic → a participant's WebSocket writer task).
//!
//! No atomics: everything on a shard runs on one thread.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::poll_fn;
use std::rc::Rc;
use std::task::{Poll, Waker};

struct Inner<T> {
    items: RefCell<VecDeque<T>>,
    waker: Cell<Option<Waker>>,
    closed: Cell<bool>,
}

/// Cloneable handle; all clones share the same queue.
pub struct LocalQueue<T> {
    inner: Rc<Inner<T>>,
}

impl<T> Clone for LocalQueue<T> {
    fn clone(&self) -> Self {
        Self { inner: self.inner.clone() }
    }
}

impl<T> Default for LocalQueue<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> LocalQueue<T> {
    pub fn new() -> Self {
        Self {
            inner: Rc::new(Inner {
                items: RefCell::new(VecDeque::new()),
                waker: Cell::new(None),
                closed: Cell::new(false),
            }),
        }
    }

    /// Enqueue; returns `false` (dropping `item`) if the queue is closed.
    pub fn push(&self, item: T) -> bool {
        if self.inner.closed.get() {
            return false;
        }
        self.inner.items.borrow_mut().push_back(item);
        if let Some(w) = self.inner.waker.take() {
            w.wake();
        }
        true
    }

    /// Everything queued right now.
    pub fn take_all(&self) -> Vec<T> {
        self.inner.items.borrow_mut().drain(..).collect()
    }

    pub fn len(&self) -> usize {
        self.inner.items.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.items.borrow().is_empty()
    }

    pub fn close(&self) {
        self.inner.closed.set(true);
        if let Some(w) = self.inner.waker.take() {
            w.wake();
        }
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.get()
    }

    /// Whether two handles refer to the same queue.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.inner, &other.inner)
    }

    /// Wait until items are available, then move them all into `out`.
    /// Returns `false` once closed and drained.
    pub async fn drain_into(&self, out: &mut Vec<T>) -> bool {
        poll_fn(|cx| {
            let mut items = self.inner.items.borrow_mut();
            if !items.is_empty() {
                out.extend(items.drain(..));
                return Poll::Ready(true);
            }
            if self.inner.closed.get() {
                return Poll::Ready(false);
            }
            self.inner.waker.set(Some(cx.waker().clone()));
            Poll::Pending
        })
        .await
    }
}

/// Edge-triggered wake-up for a single waiting task.
#[derive(Default)]
pub struct Notify {
    flag: Cell<bool>,
    waker: Cell<Option<Waker>>,
}

impl Notify {
    pub fn notify(&self) {
        self.flag.set(true);
        if let Some(w) = self.waker.take() {
            w.wake();
        }
    }

    pub async fn notified(&self) {
        poll_fn(|cx| {
            if self.flag.replace(false) {
                Poll::Ready(())
            } else {
                self.waker.set(Some(cx.waker().clone()));
                Poll::Pending
            }
        })
        .await
    }
}
