//! Containment and wakeup at the live RPC worker boundary.

use std::cell::Cell;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::rpc::RpcWaker;

thread_local! {
    pub(crate) static CONTAINED: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static FAIL_SPAWN: Cell<Option<&'static str>> = const { Cell::new(None) };
}

pub(crate) fn spawn(name: &'static str, run: impl FnOnce() + Send + 'static) -> io::Result<()> {
    #[cfg(test)]
    if FAIL_SPAWN.with(|slot| slot.get() == Some(name) && slot.take().is_some()) {
        return Err(io::Error::other("injected worker spawn failure"));
    }
    thread::Builder::new()
        .name(name.into())
        .spawn(run)
        .map(drop)
}

#[cfg(test)]
pub(crate) fn fail_next_spawn(name: &'static str) {
    FAIL_SPAWN.with(|slot| slot.set(Some(name)));
}

/// The caller must retire, not resume, work after a panic.
pub(crate) fn contain<T>(run: impl FnOnce() -> T) -> Option<T> {
    let previous = CONTAINED.replace(true);
    let result = catch_unwind(AssertUnwindSafe(run));
    CONTAINED.set(previous);
    match result {
        Ok(result) => Some(result),
        Err(payload) => {
            // An arbitrary payload can itself panic on drop. Leave it untouched.
            std::mem::forget(payload);
            None
        }
    }
}

/// Keep a wake that occurs before the frontend registers its callback.
#[derive(Default)]
pub(crate) struct WakeSlot(Mutex<(Option<RpcWaker>, bool)>);

impl WakeSlot {
    pub(crate) fn set(&self, callback: RpcWaker) {
        let pending = if let Ok(mut slot) = self.0.lock() {
            let pending = std::mem::take(&mut slot.1).then(|| Arc::clone(&callback));
            slot.0 = Some(callback);
            pending
        } else {
            None
        };
        if let Some(callback) = pending {
            callback();
        }
    }

    pub(crate) fn notify(&self) {
        let callback = self.0.lock().ok().and_then(|mut slot| {
            slot.1 = slot.0.is_none();
            slot.0.clone()
        });
        if let Some(callback) = callback {
            callback();
        }
    }
}
