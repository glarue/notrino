//! The input queue, and the one way other threads reach the UI thread. Every event (hotkey, tray, signal, key)
//! becomes a `shell::Input` that the shared `Shell` handles on the main thread (`Queue`); other threads send it, or a
//! closure to run there, through one channel (`Job`) that wakes a GPUI foreground task (`run_jobs`). A native window
//! call asked for inside a GPUI handler waits for that task's next turn (`defer_native`): AppKit and Win32 call back
//! into GPUI synchronously, and GPUI's state is borrowed during a handler.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, PoisonError};

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use futures::StreamExt;
use notrino_app::shell::{Host, Input, Shell};

/// What another thread sends the UI thread.
pub enum Job {
    /// For the queue (`dispatch_later`).
    Input(Input),
    /// To run there (`post`).
    Run(Box<dyn FnOnce() + Send>),
    /// Only the turn, which runs what `defer_native` queued.
    Wake,
}

/// The job channel's sender, once the loop exists: what `dispatch_later` and `post` send through. The process has one
/// (`DISPATCHER`); a test makes its own, which no other test's `install` reaches.
struct Dispatcher(Mutex<Option<UnboundedSender<Job>>>);

impl Dispatcher {
    const fn new() -> Dispatcher {
        Dispatcher(Mutex::new(None))
    }

    /// Sends through `tx` from now on, in place of any earlier sender (whose loop then ends once it has taken what was
    /// sent).
    fn set(&self, tx: UnboundedSender<Job>) {
        *self.sender() = Some(tx);
    }

    fn dispatch_later(&self, i: Input) {
        self.send(Job::Input(i));
    }

    fn post(&self, f: Box<dyn FnOnce() + Send>) {
        self.send(Job::Run(f));
    }

    /// Sends `job`, or drops it when there is no loop (none yet, or it has ended).
    fn send(&self, job: Job) {
        let unsent = match &*self.sender() {
            Some(tx) => tx.unbounded_send(job).err().map(|e| e.into_inner()),
            None => Some(job),
        };
        // Dropped once the lock is let go: a closure's captures may post as they drop.
        drop(unsent);
    }

    fn sender(&self) -> MutexGuard<'_, Option<UnboundedSender<Job>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

static DISPATCHER: Dispatcher = Dispatcher::new();

/// The native calls `defer_native` queued on this thread, and the sender that wakes this thread's job task for them.
#[derive(Default)]
struct Deferred {
    calls: VecDeque<Box<dyn FnOnce()>>,
    wake: Option<UnboundedSender<Job>>,
}

thread_local! {
    static DEFERRED: RefCell<Deferred> = RefCell::default();
}

/// Makes the channel and keeps its sender for `dispatch_later`, `post` and `defer_native`.
///
/// The app calls it once, on the main thread, where the job task runs: `defer_native` wakes that task from the thread
/// that installed. A later call replaces the sender (a test binary installs more than once); a test that installs holds
/// `exclusive()` first.
pub fn install() -> UnboundedReceiver<Job> {
    let (tx, rx) = unbounded();
    DEFERRED.with(|d| d.borrow_mut().wake = Some(tx.clone()));
    DISPATCHER.set(tx);
    rx
}

/// From any thread. Dropped when the loop doesn't exist yet or has ended.
pub fn dispatch_later(i: Input) {
    DISPATCHER.dispatch_later(i)
}

/// From any thread. Dropped when the loop doesn't exist yet or has ended. A test that sends through it holds
/// `exclusive()`.
pub fn post(f: Box<dyn FnOnce() + Send>) {
    DISPATCHER.post(f)
}

/// Main thread: runs `f` on the job task's next turn, outside any GPUI update. For every native window call asked for
/// from inside a GPUI handler.
pub fn defer_native(f: impl FnOnce() + 'static) {
    let wake = DEFERRED.with(|d| {
        let mut d = d.borrow_mut();
        d.calls.push_back(Box::new(f));
        d.wake.clone()
    });
    // Without a loop on this thread, the call waits for the next `run_deferred`.
    if let Some(tx) = wake {
        let _ = tx.unbounded_send(Job::Wake);
    }
}

/// Runs what `defer_native` queued (the job task calls it for every job it takes), oldest first, and what those calls
/// defer meanwhile.
pub fn run_deferred() {
    // No borrow is held while a call runs: it may defer another.
    while let Some(f) = DEFERRED.with(|d| d.borrow_mut().calls.pop_front()) {
        f();
    }
}

/// The Shell, its host and the inputs waiting for them. Main thread.
pub struct Queue<H: Host> {
    state: RefCell<State<H>>,
    waiting: RefCell<VecDeque<Input>>,
}

/// What runs right after the Shell handled the first Quit (`Queue::new`).
type AfterQuit<H> = Box<dyn FnMut(&mut H)>;

struct State<H> {
    shell: Shell,
    host: H,
    /// Taken when it runs: once.
    after_quit: Option<AfterQuit<H>>,
}

impl<H: Host> Queue<H> {
    /// `after_quit` runs once, right after the Shell handled the first `Input::Quit`.
    pub fn new(shell: Shell, host: H, after_quit: impl FnMut(&mut H) + 'static) -> Rc<Self> {
        Rc::new(Queue {
            state: RefCell::new(State { shell, host, after_quit: Some(Box::new(after_quit)) }),
            waiting: RefCell::default(),
        })
    }

    /// Queues `i` and handles everything waiting, unless a `push` further up the stack is already handling: then that
    /// one handles it, after the input it is on.
    pub fn push(&self, i: Input) {
        self.waiting.borrow_mut().push_back(i);
        self.handle_waiting();
    }

    /// `None` while an input is being handled. An input pushed from inside `f` waits for it, and is handled once it
    /// returns, before `with` does: the host calls that input makes may run before `with` returns.
    pub fn with<R>(&self, f: impl FnOnce(&mut Shell, &mut H) -> R) -> Option<R> {
        let r = {
            let mut st = self.state.try_borrow_mut().ok()?;
            let State { shell, host, .. } = &mut *st;
            f(shell, host)
        };
        self.handle_waiting();
        Some(r)
    }

    /// Handles the waiting inputs in order, and those raised meanwhile; a no-op while they are being handled further up
    /// the stack.
    fn handle_waiting(&self) {
        let Ok(mut st) = self.state.try_borrow_mut() else { return };
        let State { shell, host, after_quit } = &mut *st;
        while let Some(i) = self.next_waiting() {
            shell.handle(i, host);
            if i == Input::Quit {
                if let Some(mut f) = after_quit.take() {
                    f(host);
                }
            }
        }
    }

    /// The oldest waiting input. No borrow of `waiting` is held once it returns: the host may raise another while it is
    /// handled.
    fn next_waiting(&self) -> Option<Input> {
        self.waiting.borrow_mut().pop_front()
    }
}

/// The job task's body: takes jobs until the sender is gone. `Input` → `queue.push`, `Run` → runs it, then
/// `run_deferred`. It ends only once both senders are gone: the global one and the installing thread's copy that
/// `defer_native` wakes it with. So a second `install` on another thread (tests only) leaves the first loop running.
pub async fn run_jobs<H: Host>(mut rx: UnboundedReceiver<Job>, queue: Rc<Queue<H>>) {
    while let Some(job) = rx.next().await {
        match job {
            Job::Input(i) => queue.push(i),
            Job::Run(f) => f(),
            Job::Wake => {}
        }
        run_deferred();
    }
}

/// Holds the job channel for one test at a time: a test that installs it, or sends through it, takes this first, so
/// no other test's job reaches its loop (`cargo test` runs a crate's tests in one process, in parallel).
#[cfg(test)]
pub(crate) fn exclusive() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::mpsc::TryRecvError;
    use notrino_app::shell::fakes::FakeHost;
    use notrino_app::window::DockPolicy;
    use notrino_core::WindowBehavior;
    use std::cell::{Cell, OnceCell};
    use std::rc::Weak;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// A host whose `hide` raises ResignActive, as AppKit does from inside an order-out. It logs `app_active` in
    /// `calls` (the Shell asks it only while handling ResignActive beside another window of ours), which shows where
    /// the raised input ran.
    struct Raising {
        host: RefCell<FakeHost>,
        queue: Rc<OnceCell<Weak<Queue<Raising>>>>,
        /// What `with` gave inside `hide`: `None` while an input is being handled.
        with_in_hide: Option<bool>,
    }

    impl Host for Raising {
        fn show(&mut self) {
            self.host.get_mut().show()
        }
        fn raise(&mut self) {
            self.host.get_mut().raise()
        }
        fn returned(&mut self) {
            self.host.get_mut().returned()
        }
        fn hide(&mut self) {
            self.host.get_mut().hide();
            let queue = self.queue.get().and_then(Weak::upgrade).expect("the queue");
            self.with_in_hide = Some(queue.with(|_, _| ()).is_some());
            queue.push(Input::ResignActive);
        }
        fn release(&mut self) -> bool {
            self.host.get_mut().release()
        }
        fn is_key(&self) -> bool {
            self.host.borrow().is_key()
        }
        fn set_dock(&mut self, p: DockPolicy) {
            self.host.get_mut().set_dock(p)
        }
        fn record_front(&mut self) {
            self.host.get_mut().record_front()
        }
        fn restore_front(&mut self) -> bool {
            self.host.get_mut().restore_front()
        }
        fn show_settings(&mut self) -> bool {
            self.host.get_mut().show_settings()
        }
        fn hide_settings(&mut self) {
            self.host.get_mut().hide_settings()
        }
        fn show_about(&mut self) -> bool {
            self.host.get_mut().show_about()
        }
        fn hide_about(&mut self) {
            self.host.get_mut().hide_about()
        }
        fn show_browse(&mut self) -> bool {
            self.host.get_mut().show_browse()
        }
        fn release_browse(&mut self) -> bool {
            self.host.get_mut().release_browse()
        }
        fn hide_browse(&mut self) {
            self.host.get_mut().hide_browse()
        }
        fn app_active(&self) -> bool {
            let mut h = self.host.borrow_mut();
            h.calls.push("app_active");
            h.active
        }
        fn request_shot(&mut self) {
            self.host.get_mut().request_shot()
        }
        fn show_viewer(&mut self) -> bool {
            self.host.get_mut().show_viewer()
        }
        fn hide_viewer(&mut self) {
            self.host.get_mut().hide_viewer()
        }
        fn focus_browse(&mut self) {
            self.host.get_mut().focus_browse()
        }
        fn check_for_updates(&mut self) {
            self.host.get_mut().check_for_updates()
        }
        fn restart_to_update(&mut self) {
            self.host.get_mut().restart_to_update()
        }
        fn move_to_applications(&mut self) {
            self.host.get_mut().move_to_applications()
        }
    }

    /// A host whose `hide` raises ResignActive, as AppKit does from inside an order-out.
    #[test]
    fn an_input_raised_while_one_is_handled_runs_after_it() {
        let slot = Rc::new(OnceCell::new());
        let host = Raising { host: RefCell::default(), queue: slot.clone(), with_in_hide: None };
        let queue = Queue::new(Shell::new(WindowBehavior::Normal), host, |_| {});
        slot.set(Rc::downgrade(&queue)).unwrap();
        queue.push(Input::Hotkey);
        assert_eq!(queue.with(|s, _| s.visible), Some(true), "the hotkey shows");
        // Settings beside the panel: the Shell asks `app_active` when it handles ResignActive, which marks when it ran.
        queue.push(Input::OpenSettings);
        queue.with(|_, h| h.host.get_mut().calls.clear());
        queue.push(Input::Esc); // its hide raises ResignActive: no panic (no second borrow)
        let (visible, calls, with_in_hide) =
            queue.with(|s, h| (s.visible, h.host.get_mut().calls.clone(), h.with_in_hide)).unwrap();
        assert!(!visible, "Esc hides");
        assert_eq!(calls, ["release", "hide", "dock:Regular", "app_active"], "ResignActive ran after Esc had finished");
        assert_eq!(calls.iter().filter(|c| **c == "hide").count(), 1, "hidden once");
        assert_eq!(with_in_hide, Some(false), "`with` is None while an input is being handled");
    }

    #[test]
    fn quit_runs_the_after_quit_step_once() {
        let ran = Rc::new(Cell::new(0));
        let r = ran.clone();
        let queue = Queue::new(Shell::new(WindowBehavior::Normal), FakeHost::default(), move |_| r.set(r.get() + 1));
        queue.push(Input::Quit);
        queue.push(Input::Quit);
        assert_eq!(ran.get(), 1);
    }

    /// Quit's step raises inputs on its own queue (a window it closes may): the host sees the step end before any of
    /// them. The hotkey comes first because Esc shows in the host's calls only while the panel does.
    #[test]
    fn an_input_raised_inside_after_quit_is_handled_after_it() {
        let slot: Rc<OnceCell<Weak<Queue<FakeHost>>>> = Rc::default();
        let s = slot.clone();
        let queue = Queue::new(Shell::new(WindowBehavior::Normal), FakeHost::default(), move |h: &mut FakeHost| {
            let queue = s.get().and_then(Weak::upgrade).expect("the queue");
            queue.push(Input::Hotkey);
            queue.push(Input::Esc); // no panic (no second borrow)
            h.calls.push("quit's step ends");
        });
        slot.set(Rc::downgrade(&queue)).unwrap();
        queue.push(Input::Quit);
        let (visible, calls) = queue.with(|s, h| (s.visible, h.calls.clone())).unwrap();
        let at = |call: &str| calls.iter().position(|c| *c == call).unwrap_or_else(|| panic!("no {call}: {calls:?}"));
        assert!(at("quit's step ends") < at("show") && at("show") < at("hide"), "{calls:?}");
        assert!(!visible, "Esc hid it");
    }

    /// On an uninstalled `Dispatcher`, the type `install` fills, so another test's `install` can't race it.
    #[test]
    fn a_job_sent_before_the_loop_exists_is_dropped() {
        let d = Dispatcher::new();
        let ran = Arc::new(AtomicBool::new(false));
        let r = ran.clone();
        d.dispatch_later(Input::Hotkey);
        d.post(Box::new(move || r.store(true, Ordering::SeqCst)));
        assert!(!ran.load(Ordering::SeqCst), "nothing ran");
        assert_eq!(Arc::strong_count(&ran), 1, "the closure was dropped, not kept");
        // Nor kept for a loop made later.
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        d.set(tx);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)), "nothing waits in the new loop's channel");
    }

    #[test]
    fn a_native_call_asked_inside_an_update_runs_after_it() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        defer_native(move || l.borrow_mut().push("native"));
        log.borrow_mut().push("handler done");
        run_deferred();
        assert_eq!(*log.borrow(), ["handler done", "native"]);
        // A deferred call that defers another: that one runs in the same `run_deferred`.
        let l = log.clone();
        defer_native(move || {
            l.borrow_mut().push("outer");
            let l = l.clone();
            defer_native(move || l.borrow_mut().push("inner"));
        });
        run_deferred();
        assert_eq!(*log.borrow(), ["handler done", "native", "outer", "inner"]);
    }
}
