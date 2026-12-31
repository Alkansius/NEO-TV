//! Zero-idle-polling main-thread event dispatcher for GTK4 worker threads.
//!
//! Uses an `Arc<AtomicBool>` coalescing flag so bursts of background events
//! schedule at most one `glib::MainContext::default().invoke` wakeup on the UI thread,
//! keeping idle CPU wakeups at 0 Hz.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use gtk4::glib;

thread_local! {
    static DRAINERS: RefCell<Vec<Rc<dyn Fn()>>> = RefCell::new(Vec::new());
}

enum Storage<T> {
    Fifo(VecDeque<T>),
    Latest(Option<T>),
}

struct Shared<T: Send + 'static> {
    storage: Arc<Mutex<Storage<T>>>,
    pending: AtomicBool,
    slot: usize,
}

pub struct UiSender<T: Send + 'static> {
    shared: Arc<Shared<T>>,
}

impl<T: Send + 'static> Clone for UiSender<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T: Send + 'static> UiSender<T> {
    pub fn send(&self, item: T) -> bool {
        {
            let Ok(mut guard) = self.shared.storage.lock() else {
                return false;
            };
            match &mut *guard {
                Storage::Fifo(q) => q.push_back(item),
                Storage::Latest(opt) => *opt = Some(item),
            }
        }
        if !self.shared.pending.swap(true, Ordering::AcqRel) {
            let slot = self.shared.slot;
            let shared = Arc::clone(&self.shared);
            glib::MainContext::default().invoke(move || {
                // Reset flag BEFORE draining so concurrent sends always schedule a follow-up wakeup.
                shared.pending.store(false, Ordering::Release);
                let drainer = DRAINERS.with(|d| d.borrow().get(slot).cloned());
                if let Some(f) = drainer {
                    f();
                }
            });
        }
        true
    }
}

pub fn channel<T: Send + 'static, F: Fn(T) + 'static>(on_item: F) -> UiSender<T> {
    let storage = Arc::new(Mutex::new(Storage::Fifo(VecDeque::new())));
    let st_drain = Arc::clone(&storage);
    let slot = DRAINERS.with(|d| {
        let mut vec = d.borrow_mut();
        let idx = vec.len();
        vec.push(Rc::new(move || {
            let items: Vec<T> = {
                let Ok(mut guard) = st_drain.lock() else {
                    return;
                };
                match &mut *guard {
                    Storage::Fifo(q) => q.drain(..).collect(),
                    Storage::Latest(_) => Vec::new(),
                }
            };
            for item in items {
                on_item(item);
            }
        }));
        idx
    });
    UiSender {
        shared: Arc::new(Shared {
            storage,
            pending: AtomicBool::new(false),
            slot,
        }),
    }
}

pub fn channel_latest<T: Send + 'static, F: Fn(T) + 'static>(on_latest: F) -> UiSender<T> {
    let storage = Arc::new(Mutex::new(Storage::Latest(None)));
    let st_drain = Arc::clone(&storage);
    let slot = DRAINERS.with(|d| {
        let mut vec = d.borrow_mut();
        let idx = vec.len();
        vec.push(Rc::new(move || {
            let item = {
                let Ok(mut guard) = st_drain.lock() else {
                    return;
                };
                match &mut *guard {
                    Storage::Latest(opt) => opt.take(),
                    Storage::Fifo(q) => q.pop_back(),
                }
            };
            if let Some(val) = item {
                on_latest(val);
            }
        }));
        idx
    });
    UiSender {
        shared: Arc::new(Shared {
            storage,
            pending: AtomicBool::new(false),
            slot,
        }),
    }
}
