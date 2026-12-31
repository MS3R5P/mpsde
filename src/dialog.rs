// The system's file dialogs. They must not block: they are opened while a frame is drawn, so inside
// winit's event handler. winit queues the mouse events that arrive meanwhile, and on macOS a click in
// a blocking dialog can run that queue, which enters the handler again and aborts the program. So the
// dialog is waited for on its own thread, and a later frame picks up the choice, under the id it was
// opened with.

use crate::egui::{Context, Id};
use rfd::AsyncFileDialog;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context as Task, Poll, Wake};
use std::thread::{self, Thread};

pub enum Kind {
    File,
    Folder,
    Save,
}

// one dialog at a time
static OPEN: AtomicBool = AtomicBool::new(false);

struct Closed;

impl Drop for Closed {
    fn drop(&mut self) {
        OPEN.store(false, Ordering::Release);
    }
}

pub fn open(ctx: &Context, id: Id, kind: Kind, dialog: AsyncFileDialog) {
    if OPEN.swap(true, Ordering::AcqRel) {
        return;
    }
    ctx.data_mut(|d| d.remove::<PathBuf>(id));
    let ctx = ctx.clone();
    thread::spawn(move || {
        let _closed = Closed;
        let picked = match kind {
            Kind::File => wait(dialog.pick_file()),
            Kind::Folder => wait(dialog.pick_folder()),
            Kind::Save => wait(dialog.save_file()),
        };
        if let Some(f) = picked {
            give(&ctx, id, f.path().to_path_buf());
        }
    });
}

fn give(ctx: &Context, id: Id, path: PathBuf) {
    ctx.data_mut(|d| d.insert_temp(id, path));
    ctx.request_repaint();
}

// What was chosen in the dialog opened with this id, once.
pub fn picked(ctx: &Context, id: Id) -> Option<PathBuf> {
    ctx.data_mut(|d| d.remove_temp(id))
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn wait<T>(f: impl Future<Output = T>) -> T {
    let waker = Arc::new(Unpark(thread::current())).into();
    let mut f = pin!(f);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut Task::from_waker(&waker)) {
            return v;
        }
        thread::park();
    }
}

// As if this was chosen in the dialog.
#[cfg(test)]
pub fn choose(ctx: &Context, id: Id, path: PathBuf) {
    give(ctx, id, path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_an_answer_from_another_thread() {
        let (mut waker, mut polls) = (None, 0);
        let done = Arc::new(AtomicBool::new(false));
        let answer = wait(std::future::poll_fn(|cx| {
            polls += 1;
            if done.load(Ordering::Acquire) {
                return Poll::Ready(7);
            }
            if waker.is_none() {
                waker = Some(cx.waker().clone());
                let (w, done) = (cx.waker().clone(), done.clone());
                thread::spawn(move || {
                    thread::sleep(std::time::Duration::from_millis(50));
                    done.store(true, Ordering::Release);
                    w.wake();
                });
            }
            Poll::Pending
        }));
        assert_eq!(answer, 7);
        assert!(polls < 10, "it sleeps while it waits, {polls} polls");
    }
}
