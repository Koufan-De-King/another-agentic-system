//! A [`Cell`]: state that code with no `await` (a `Drop`, a callback, a plain getter, a non-async port method)
//! changes in place, with no lock of `std`'s (ADR 0115).
//!
//! The orchestrator uses `tokio::sync` for every synchronisation primitive. An awaited `tokio::sync::Mutex` is the
//! right lock where the caller is async. Where it is not, and where the state is only ever touched for a moment
//! (a counter, a captured log, an in-memory fake), a `tokio::sync::watch` channel does the same job from any thread
//! with no receiver and no wait: [`Cell::with`] is `send_modify` and [`Cell::get`] is `borrow`.
//!
//! A `Cell` is **never held across an await**: `with` takes a closure, so the state cannot leave it. Calling `with`
//! on the same cell from inside its own closure deadlocks, as locking a mutex twice does.

use std::fmt;
use std::future::Future;

pub use tokio::sync::OnceCell;
use tokio::sync::watch;

/// The value of `cell`, made by `init` the first time and never again: [`OnceCell::get_or_init`] for code with no
/// `await` (a `static`, a plain getter).
///
/// `init` runs **at most once**, even when threads arrive together on an empty cell: the thread that wins runs it
/// to completion (it has no await, so its first poll finishes), and the others yield until the value is there.
/// `init` must not call `get_or_init` on the same cell (it would wait for itself).
pub fn get_or_init<T>(cell: &OnceCell<T>, init: impl FnOnce() -> T) -> &T {
    if let Some(value) = cell.get() {
        return value;
    }
    let mut future = std::pin::pin!(cell.get_or_init(|| async { init() }));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
        // another thread is running `init`: wait for it
        std::thread::yield_now();
    }
}

/// State behind a `tokio::sync::watch` channel with no receiver.
///
/// `T` must be `Send + Sync` (a `watch` channel lends `&T` to readers on any thread); a value that is only `Send`
/// (a database connection, a boxed future) belongs in an awaited `tokio::sync::Mutex`.
pub struct Cell<T>(watch::Sender<T>);

impl<T> Cell<T> {
    /// A cell holding `value`.
    pub fn new(value: T) -> Self {
        Self(watch::Sender::new(value))
    }

    /// Runs `f` on the state, in place, and gives back what it returns. Never hold the result's borrow across an
    /// await: there is none, `f` cannot return a reference into the state.
    #[allow(clippy::expect_used)] // `send_modify` calls its closure exactly once, so `out` is set
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        let mut out = None;
        self.0.send_modify(|state| out = Some(f(state)));
        out.expect("send_modify runs its closure")
    }

    /// Runs `f` on the state, read only.
    pub fn read<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        f(&self.0.borrow())
    }

    /// Replaces the state and gives back the old one.
    pub fn replace(&self, value: T) -> T {
        self.0.send_replace(value)
    }

    /// Replaces the state.
    pub fn set(&self, value: T) {
        self.0.send_replace(value);
    }
}

impl<T: Clone> Cell<T> {
    /// A copy of the state.
    pub fn get(&self) -> T {
        self.0.borrow().clone()
    }
}

impl<T: Default> Cell<T> {
    /// Takes the state, leaving its default.
    pub fn take(&self) -> T {
        self.0.send_replace(T::default())
    }
}

impl<T: Default> Default for Cell<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> fmt::Debug for Cell<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The state may hold a secret or a very large value: say that it is a cell and nothing else.
        f.debug_struct("Cell").finish_non_exhaustive()
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{Cell, OnceCell, get_or_init};

    #[test]
    fn threads_that_race_for_an_empty_cell_all_read_one_value() {
        for _ in 0..200 {
            let cell: Arc<OnceCell<usize>> = Arc::new(OnceCell::new());
            let threads: Vec<_> = (0..8)
                .map(|n| {
                    let cell = Arc::clone(&cell);
                    std::thread::spawn(move || *get_or_init(&cell, || n))
                })
                .collect();
            let seen: Vec<usize> = threads
                .into_iter()
                .map(|t| t.join().expect("a thread"))
                .collect();
            assert!(seen.iter().all(|v| *v == seen[0]), "{seen:?}");
        }
    }

    #[test]
    fn concurrent_first_calls_run_the_closure_once() {
        for _ in 0..200 {
            let cell: Arc<OnceCell<usize>> = Arc::new(OnceCell::new());
            let made = Arc::new(AtomicUsize::new(0));
            let threads: Vec<_> = (0..16)
                .map(|_| {
                    let (cell, made) = (Arc::clone(&cell), Arc::clone(&made));
                    std::thread::spawn(move || {
                        *get_or_init(&cell, || {
                            made.fetch_add(1, Ordering::SeqCst);
                            std::thread::yield_now();
                            5
                        })
                    })
                })
                .collect();
            for t in threads {
                assert_eq!(t.join().expect("a thread"), 5);
            }
            assert_eq!(made.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn get_or_init_makes_the_value_once() {
        static CELL: OnceCell<usize> = OnceCell::const_new();
        let made = AtomicUsize::new(0);
        for _ in 0..3 {
            let v = get_or_init(&CELL, || {
                made.fetch_add(1, Ordering::SeqCst);
                7
            });
            assert_eq!(*v, 7);
        }
        assert_eq!(made.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn with_changes_the_state_in_place_and_returns_a_value() {
        let cell = Cell::new(vec![1]);
        let len = cell.with(|v| {
            v.push(2);
            v.len()
        });
        assert_eq!(len, 2);
        assert_eq!(cell.get(), vec![1, 2]);
    }

    #[test]
    fn set_replace_take_and_read() {
        let cell = Cell::new(String::from("a"));
        cell.set("b".to_owned());
        assert_eq!(cell.read(String::len), 1);
        assert_eq!(cell.replace("c".to_owned()), "b");
        assert_eq!(cell.take(), "c");
        assert_eq!(cell.get(), "");
    }

    #[test]
    fn is_debug_without_showing_the_state() {
        let cell = Cell::new("a secret".to_owned());
        assert!(!format!("{cell:?}").contains("secret"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn many_tasks_add_up() {
        let cell = Arc::new(Cell::new(0_u64));
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let cell = Arc::clone(&cell);
            tasks.push(tokio::spawn(async move {
                for _ in 0..1000 {
                    cell.with(|n| *n += 1);
                }
            }));
        }
        for t in tasks {
            t.await.expect("a task adds");
        }
        assert_eq!(cell.get(), 8000);
    }
}
