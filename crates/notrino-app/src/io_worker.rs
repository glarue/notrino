//! The notes folder's writes run here: one thread, `notrino-io`, one job at a time in the order sent. A job is sent
//! (`send`) and nothing waits for it: its result lands later (`Late::then`), and a caller that shows a line for a job
//! not landed in time does so on its own clock (`service::when_stalled`). A job still out past its own limit means the
//! notes folder isn't answering (a network share whose Wi-Fi went off): until it finishes the worker is `stalled()`,
//! and new jobs are refused at once (`Busy`) and never run.
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

/// How long a note's read for an open (the panel's, Browse's: `service::send_read`) may stay out before the window says
/// the notes folder isn't responding. Named for the draft writes it timed once: drafts no longer wait on the notes
/// folder, so it now times only the reads that open a note.
pub const DRAFT_TIMEOUT: Duration = Duration::from_millis(1500);
/// How long a save may stay out before the window says the notes folder isn't responding.
pub const SAVE_TIMEOUT: Duration = Duration::from_secs(4);

/// The waits in use (`AppState::timeouts`): the two constants; tests shorten them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timeouts {
    /// `DRAFT_TIMEOUT`: it now times only the reads that open a note.
    pub draft: Duration,
    pub save: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts { draft: DRAFT_TIMEOUT, save: SAVE_TIMEOUT }
    }
}

/// The worker is stalled: the job was refused and never runs.
#[derive(Debug, PartialEq, Eq)]
pub struct Busy;

type Job = Box<dyn FnOnce() + Send>;

pub struct IoWorker {
    tx: mpsc::Sender<Job>,
    /// The worker thread: a job of its own runs in place (`send`).
    thread: ThreadId,
    shared: Arc<Shared>,
    /// A test rig's worker (`inline`): a job sent while nothing is held or out runs on the caller's thread.
    #[cfg(any(test, feature = "test-support"))]
    inline: bool,
}

#[derive(Default)]
struct Shared {
    out: Mutex<Out>,
    /// No job is out any more (`drain`).
    idle: Condvar,
    /// The next job's number.
    next: AtomicU64,
    /// The holds alive (`IoWorker::hold`).
    #[cfg(any(test, feature = "test-support"))]
    holds: Mutex<usize>,
    /// Jobs sent that haven't started (`IoWorker::queued`).
    #[cfg(any(test, feature = "test-support"))]
    queued: std::sync::atomic::AtomicUsize,
    #[cfg(any(test, feature = "test-support"))]
    unheld: Condvar,
}

impl Shared {
    /// Before each job: waits while a hold is alive.
    #[cfg(any(test, feature = "test-support"))]
    fn wait_while_held(&self) {
        drop(self.unheld.wait_while(lock(&self.holds), |n| *n > 0).unwrap_or_else(|e| e.into_inner()));
    }

    #[cfg(not(any(test, feature = "test-support")))]
    fn wait_while_held(&self) {}
}

/// The jobs sent and not done with.
#[derive(Default)]
struct Out {
    /// Each job sent and not finished, by its number, with its deadline: when it was sent plus its limit (`None`: a
    /// limit too long to count, never reached). `stalled` reads it.
    deadlines: Vec<(u64, Option<Instant>)>,
    /// The jobs sent whose run hasn't ended: the job, then its `then`. `drain` waits for none.
    running: usize,
}

/// A job sent (`Shared::out`): its deadline goes once it finished (`finished`), before its result goes to `then`; it
/// is out until this drops, once its `then` ran too (a panic in either as well).
struct Sending {
    shared: Arc<Shared>,
    id: u64,
}

impl Sending {
    fn new(shared: &Arc<Shared>, deadline: Option<Instant>) -> Sending {
        let id = shared.next.fetch_add(1, Ordering::SeqCst);
        let mut out = lock(&shared.out);
        out.deadlines.push((id, deadline));
        out.running += 1;
        Sending { shared: shared.clone(), id }
    }

    /// The job finished: it no longer stalls the worker.
    fn finished(&self) {
        lock(&self.shared.out).deadlines.retain(|(id, _)| *id != self.id);
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        let mut out = lock(&self.shared.out);
        out.deadlines.retain(|(id, _)| *id != self.id);
        out.running -= 1;
        if out.running == 0 {
            self.shared.idle.notify_all();
        }
    }
}

/// One job's outcome, shared by the worker and the caller (`Late`).
struct Slot<R> {
    state: Mutex<SlotState<R>>,
    /// The outcome is in `state` (`Late::wait`).
    filled: Condvar,
    /// The job finished (`Arrived`).
    arrived: Arc<AtomicBool>,
    sent: Instant,
}

struct SlotState<R> {
    /// The job finished and nothing took its result yet: its result, or its panic.
    outcome: Option<thread::Result<R>>,
    /// Where the result goes (`Late::then`).
    then: Option<Box<dyn FnOnce(R) + Send>>,
}

impl<R> Slot<R> {
    fn new() -> Arc<Slot<R>> {
        let state = Mutex::new(SlotState { outcome: None, then: None });
        Arc::new(Slot { state, filled: Condvar::new(), arrived: Arc::default(), sent: Instant::now() })
    }

    /// The job finished with `outcome`: it has arrived, then it goes to `then`, or waits in the slot for one (or for a
    /// wait). A panic never goes to `then`: it is logged.
    fn finish(&self, outcome: thread::Result<R>) {
        let mut st = lock(&self.state);
        self.arrived.store(true, Ordering::SeqCst);
        match (st.then.take(), outcome) {
            (Some(f), Ok(r)) => {
                drop(st);
                f(r);
            }
            (Some(_), Err(_)) => log::error!("a notes folder write panicked"),
            (None, outcome) => {
                st.outcome = Some(outcome);
                drop(st);
                self.filled.notify_all();
            }
        }
    }
}

/// Poison-tolerant: a job that panicked must not wedge the worker.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Default for IoWorker {
    fn default() -> Self {
        Self::new()
    }
}

impl IoWorker {
    /// Starts the thread. It ends once the worker is dropped and the jobs sent before have run.
    pub fn new() -> IoWorker {
        let (tx, rx) = mpsc::channel::<Job>();
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        // As `thread::spawn` would: a process that can't start a thread can't run the app.
        let handle = thread::Builder::new().name("notrino-io".into()).spawn(move || work(rx, &s)).expect("start the notes folder's I/O thread");
        IoWorker {
            tx,
            thread: handle.thread().id(),
            shared,
            #[cfg(any(test, feature = "test-support"))]
            inline: false,
        }
    }

    /// A test rig's worker (`AppState::open` in tests): a job sent while no `hold` is alive and no job is out runs on
    /// the caller's thread, so it has landed before `send` returns, as a job done in time did when callers waited.
    /// Otherwise it queues on the thread as `new`'s do, in order.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inline() -> IoWorker {
        IoWorker { inline: true, ..IoWorker::new() }
    }

    /// Runs `job` on the worker after the jobs sent before it, and returns at once: its result lands through the
    /// `Late`. While `stalled()`, it is `Busy`: the job never runs. Out past `limit` from now, the job makes the worker
    /// stalled until it finishes. A job's panic is held for whoever waits for it (`Late::wait`), and logged when its
    /// result goes to `then`. Called from a job on the worker itself (a save clearing the current draft), the job runs
    /// in place, at once: the `Late` holds its result already.
    pub fn send<R: Send + 'static>(&self, limit: Duration, job: impl FnOnce() -> R + Send + 'static) -> Result<Late<R>, Busy> {
        let slot = Slot::new();
        if thread::current().id() == self.thread {
            slot.finish(panic::catch_unwind(AssertUnwindSafe(job)));
            return Ok(Late { slot });
        }
        if self.stalled() {
            return Err(Busy);
        }
        #[cfg(any(test, feature = "test-support"))]
        if self.inline && *lock(&self.shared.holds) == 0 && lock(&self.shared.out).running == 0 {
            slot.finish(panic::catch_unwind(AssertUnwindSafe(job)));
            return Ok(Late { slot });
        }
        let sending = Sending::new(&self.shared, slot.sent.checked_add(limit));
        let s = slot.clone();
        let run: Job = Box::new(move || {
            let outcome = panic::catch_unwind(AssertUnwindSafe(job));
            sending.finished();
            s.finish(outcome);
            drop(sending);
        });
        #[cfg(any(test, feature = "test-support"))]
        self.shared.queued.fetch_add(1, Ordering::SeqCst);
        if let Err(mpsc::SendError(run)) = self.tx.send(run) {
            // Never: the thread runs until the worker is dropped, and a job's panic never ends it.
            #[cfg(any(test, feature = "test-support"))]
            self.shared.queued.fetch_sub(1, Ordering::SeqCst);
            drop(run);
            return Err(Busy);
        }
        Ok(Late { slot })
    }

    /// A job sent is out past its own limit and hasn't finished: the notes folder isn't answering.
    pub fn stalled(&self) -> bool {
        let now = Instant::now();
        lock(&self.shared.out).deadlines.iter().any(|(_, deadline)| deadline.is_some_and(|d| d <= now))
    }

    /// Waits until no job is out (each ran, and its `then` did), at most `wait`: true when none is.
    pub fn drain(&self, wait: Duration) -> bool {
        let out = lock(&self.shared.out);
        let out = self.shared.idle.wait_timeout_while(out, wait, |o| o.running > 0).unwrap_or_else(|e| e.into_inner()).0;
        out.running == 0
    }

    /// Until the `Hold` drops, the thread waits before its next job. A hold is untimed: it never makes the worker
    /// stalled (a job waiting behind it does, once it is out past its limit).
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold(&self) -> Hold {
        *lock(&self.shared.holds) += 1;
        Hold(self.shared.clone())
    }

    /// How many jobs were sent and haven't started: a test sees a caller waiting on the worker.
    #[cfg(any(test, feature = "test-support"))]
    pub fn queued(&self) -> usize {
        self.shared.queued.load(Ordering::SeqCst)
    }

    /// Waits until the queue is empty and every job sent has run, its `then` too (a hold was dropped, and what it held
    /// finished). Tests drop the hold, settle, then assert.
    #[cfg(any(test, feature = "test-support"))]
    pub fn settle(&self) {
        assert!(self.drain(Duration::from_secs(60)), "the I/O worker never settled: a hold is still alive?");
    }
}

/// The worker thread: each job in turn, until the worker is dropped.
fn work(rx: mpsc::Receiver<Job>, shared: &Shared) {
    for job in rx {
        shared.wait_while_held();
        #[cfg(any(test, feature = "test-support"))]
        shared.queued.fetch_sub(1, Ordering::SeqCst);
        // A result's `then` runs here too: a panic in it is logged by the panic hook, and the thread goes on.
        let _ = panic::catch_unwind(AssertUnwindSafe(job));
    }
}

/// A job's result still to come: it lands in `then` (or `wait`).
pub struct Late<R> {
    slot: Arc<Slot<R>>,
}

impl<R> std::fmt::Debug for Late<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Late")
    }
}

/// Whether a job sent has finished, and when it was sent (`Late::arrived`): what the window's thread keeps to show a
/// line for a job not landed in time (`service::when_stalled`).
#[derive(Clone, Debug)]
pub struct Arrived {
    done: Arc<AtomicBool>,
    sent: Instant,
}

impl Arrived {
    /// The job finished: set before its result goes to `then`.
    pub fn get(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// When the job was sent.
    pub fn sent(&self) -> Instant {
        self.sent
    }
}

impl<R: Send + 'static> Late<R> {
    /// A result no worker job gives: whoever holds the `Promise` hands it over (`Promise::keep`), on the thread it runs
    /// on, and it goes to `then` (or `wait`) as a late job's does. For work that runs elsewhere and that nothing waits
    /// for: a save carrying pictures, on the copy thread (`service::run_save_on_copy_thread`).
    pub fn promised() -> (Late<R>, Promise<R>) {
        let slot = Slot::new();
        (Late { slot: slot.clone() }, Promise { slot })
    }

    /// Whether the job has finished, and when it was sent.
    pub fn arrived(&self) -> Arrived {
        Arrived { done: self.slot.arrived.clone(), sent: self.slot.sent }
    }

    /// Hands the result to `f` once it arrives, on the worker thread; at once, here, when it already has. A job that
    /// panicked never calls it.
    pub fn then(self, f: impl FnOnce(R) + Send + 'static) {
        let mut st = lock(&self.slot.state);
        match st.outcome.take() {
            Some(Ok(r)) => {
                drop(st);
                f(r);
            }
            Some(Err(_)) => log::error!("a notes folder write panicked"),
            None => st.then = Some(Box::new(f)),
        }
    }

    /// Waits for the result.
    #[cfg(any(test, feature = "test-support"))]
    pub fn wait(self) -> R {
        let st = lock(&self.slot.state);
        let mut st = self.slot.filled.wait_while(st, |s| s.outcome.is_none()).unwrap_or_else(|e| e.into_inner());
        match st.outcome.take() {
            Some(Ok(r)) => r,
            Some(Err(p)) => {
                drop(st);
                panic::resume_unwind(p)
            }
            None => unreachable!("waited for it"),
        }
    }
}

/// Hands over the result of a `Late` made by `Late::promised`.
pub struct Promise<R> {
    slot: Arc<Slot<R>>,
}

impl<R: Send + 'static> Promise<R> {
    /// The result is `r`: it goes to the `Late`'s `then` now, here, when one was given; else it waits for one, or for
    /// `wait`.
    pub fn keep(self, r: R) {
        self.slot.finish(Ok(r));
    }
}

/// Holds the worker before its next job until dropped (`IoWorker::hold`).
#[cfg(any(test, feature = "test-support"))]
pub struct Hold(Arc<Shared>);

#[cfg(any(test, feature = "test-support"))]
impl Drop for Hold {
    fn drop(&mut self) {
        *lock(&self.0.holds) -= 1;
        self.0.unheld.notify_all();
    }
}

/// Test rigs' landings (`Rig::deliver` in browse, `land` in the panel's): a delivery pushed on the thread that made
/// the hop (an inline worker's job, landing in place) runs at once, as a job done in time did; one pushed on any other
/// thread (the worker's) waits in the queue until `run_queued`, which runs it on the test's thread. What runs the
/// deliveries stays on that thread (it holds the window's `Rc`s): the hop keeps only its number.
#[cfg(any(test, feature = "test-support"))]
pub struct TestHop<D> {
    maker: ThreadId,
    id: u64,
    queued: Mutex<Vec<D>>,
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// What runs each test hop's deliveries, by its number: an `Rc<dyn Fn(D)>` each.
    static TEST_HOP_RUNS: std::cell::RefCell<std::collections::HashMap<u64, Box<dyn std::any::Any>>> = Default::default();
}

#[cfg(any(test, feature = "test-support"))]
static TEST_HOP_IDS: AtomicU64 = AtomicU64::new(0);

#[cfg(any(test, feature = "test-support"))]
impl<D: 'static> TestHop<D> {
    /// A hop whose deliveries `run` runs, on this thread.
    pub fn new(run: impl Fn(D) + 'static) -> Arc<TestHop<D>> {
        let id = TEST_HOP_IDS.fetch_add(1, Ordering::SeqCst);
        let run: std::rc::Rc<dyn Fn(D)> = std::rc::Rc::new(run);
        TEST_HOP_RUNS.with(|r| r.borrow_mut().insert(id, Box::new(run)));
        Arc::new(TestHop { maker: thread::current().id(), id, queued: Mutex::new(Vec::new()) })
    }

    /// Runs `d` now when pushed on the thread that made the hop; else queues it for `run_queued`.
    pub fn push(&self, d: D) {
        if thread::current().id() == self.maker {
            self.run(d);
        } else {
            lock(&self.queued).push(d);
        }
    }

    /// Runs the deliveries queued, oldest first, here (the thread that made the hop), and those they queue meanwhile.
    pub fn run_queued(&self) {
        assert_eq!(thread::current().id(), self.maker, "a test hop runs on the thread that made it");
        loop {
            let next = {
                let mut q = lock(&self.queued);
                (!q.is_empty()).then(|| q.remove(0))
            };
            let Some(d) = next else { break };
            self.run(d);
        }
    }

    /// Runs `d` with no borrow held: a delivery may push again.
    fn run(&self, d: D) {
        let run = TEST_HOP_RUNS.with(|r| r.borrow().get(&self.id).and_then(|f| f.downcast_ref::<std::rc::Rc<dyn Fn(D)>>()).cloned());
        match run {
            Some(f) => f(d),
            None => log::debug!("a test hop's delivery arrived with nowhere to go"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    /// Past it, a held job is late.
    const SHORT: Duration = Duration::from_millis(20);
    /// A bound for a job that isn't held: never reached.
    const LONG: Duration = Duration::from_secs(30);

    /// A job sent lands with its result; inside its limit, it never stalls the worker.
    #[test]
    fn a_job_sent_lands_with_its_result() {
        let w = IoWorker::new();
        assert_eq!(w.send(LONG, || 42).unwrap().wait(), 42);
        w.settle();
        assert!(!w.stalled());
    }

    /// A job out past its limit stalls the worker; its result still arrives, and then the worker no longer is.
    #[test]
    fn a_job_past_its_limit_still_lands() {
        let w = IoWorker::new();
        let hold = w.hold();
        let late = w.send(SHORT, || 42).unwrap();
        std::thread::sleep(SHORT + Duration::from_millis(10));
        assert!(w.stalled());
        drop(hold);
        assert_eq!(late.wait(), 42);
        w.settle();
        assert!(!w.stalled());
    }

    #[test]
    fn while_stalled_new_jobs_are_refused_and_never_run() {
        let w = IoWorker::new();
        let hold = w.hold();
        let late = w.send(SHORT, || 1).unwrap();
        std::thread::sleep(SHORT + Duration::from_millis(10));
        let ran = Arc::new(AtomicBool::new(false));
        let r = ran.clone();
        assert!(matches!(w.send(LONG, move || r.store(true, Ordering::SeqCst)), Err(Busy)));
        drop(hold);
        assert_eq!(late.wait(), 1);
        // The worker is past everything sent to it before this one: the refused job was never among it.
        assert_eq!(w.send(LONG, || 2).unwrap().wait(), 2);
        assert!(!ran.load(Ordering::SeqCst));
    }

    /// `then` gets a late result once it arrives, or at once when it already has.
    #[test]
    fn a_late_result_goes_to_then() {
        let w = IoWorker::new();
        let (tx, rx) = std::sync::mpsc::channel();
        let hold = w.hold();
        let late = w.send(LONG, || 7).unwrap();
        let t = tx.clone();
        late.then(move |r| t.send(r).unwrap());
        drop(hold);
        assert_eq!(rx.recv_timeout(LONG), Ok(7));
        let hold = w.hold();
        let late = w.send(LONG, || 8).unwrap();
        drop(hold);
        w.settle();
        late.then(move |r| tx.send(r).unwrap());
        assert_eq!(rx.try_recv(), Ok(8), "already there: at once");
    }

    /// A promised result goes to `then` once it is kept, on the keeping thread, or at once when it was kept before; and
    /// to `wait`.
    #[test]
    fn a_promised_result_goes_where_a_late_one_does() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (late, promise) = Late::promised();
        let t = tx.clone();
        late.then(move |r| t.send(r).unwrap());
        std::thread::spawn(move || promise.keep(5));
        assert_eq!(rx.recv_timeout(LONG), Ok(5));
        let (late, promise) = Late::promised();
        promise.keep(6);
        late.then(move |r| tx.send(r).unwrap());
        assert_eq!(rx.try_recv(), Ok(6), "kept before: at once");
        let (late, promise) = Late::promised();
        std::thread::spawn(move || promise.keep(7));
        assert_eq!(late.wait(), 7);
    }

    /// A job that panics panics in whoever waits for it, as it would have run there; the worker goes on.
    #[test]
    fn a_job_that_panics_leaves_the_worker_running() {
        let w = IoWorker::new();
        let late = w.send(LONG, || -> u8 { panic!("a job that panics") }).unwrap();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| late.wait()));
        assert!(r.is_err());
        assert_eq!(w.send(LONG, || 4).unwrap().wait(), 4);
    }

    #[test]
    fn the_worker_can_be_shared_between_threads() {
        fn shared<T: Send + Sync>() {}
        shared::<IoWorker>();
    }

    /// Sent jobs run one at a time, in the order sent.
    #[test]
    fn sent_jobs_run_in_the_order_sent() {
        let w = IoWorker::new();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let hold = w.hold();
        for i in 1..=3 {
            let r = ran.clone();
            assert!(w.send(LONG, move || r.lock().unwrap().push(i)).is_ok());
        }
        assert!(ran.lock().unwrap().is_empty(), "held");
        drop(hold);
        w.settle();
        assert_eq!(*ran.lock().unwrap(), [1, 2, 3]);
    }

    /// A job sent counts toward `stalled()` only once its own limit has passed, and no longer once it finished.
    #[test]
    fn a_sent_job_is_stalled_only_past_its_limit() {
        let w = IoWorker::new();
        let hold = w.hold();
        let _late = w.send(SHORT, || 1).unwrap();
        assert!(!w.stalled(), "inside its limit");
        std::thread::sleep(SHORT + Duration::from_millis(10));
        assert!(w.stalled(), "past it");
        drop(hold);
        w.settle();
        assert!(!w.stalled(), "finished");
    }

    /// A job on the worker that sends another (a save clearing the current draft) runs it in place: its `Late` holds
    /// the result already.
    #[test]
    fn a_send_from_the_worker_runs_in_place() {
        let w = Arc::new(IoWorker::new());
        let inner = w.clone();
        let late = w.send(LONG, move || {
            let l = inner.send(Duration::ZERO, || 3).unwrap();
            (l.arrived().get(), l.wait())
        });
        assert_eq!(late.unwrap().wait(), (true, 3));
    }

    #[test]
    fn drain_waits_for_what_is_out_and_gives_up_at_its_limit() {
        let w = IoWorker::new();
        assert!(w.drain(Duration::ZERO), "nothing out");
        let hold = w.hold();
        let _late = w.send(LONG, || 1).unwrap();
        assert!(!w.drain(SHORT), "held");
        drop(hold);
        assert!(w.drain(Duration::from_secs(5)));
    }

    /// `Arrived` turns true once the job finished, before its `then` runs; `sent` is when it was sent.
    #[test]
    fn arrived_is_set_before_then_runs() {
        let w = IoWorker::new();
        let hold = w.hold();
        let before = std::time::Instant::now();
        let late = w.send(LONG, || 1).unwrap();
        let arrived = late.arrived();
        assert!(arrived.sent() >= before && arrived.sent() <= std::time::Instant::now());
        assert!(!arrived.get());
        let (tx, rx) = std::sync::mpsc::channel();
        let a = arrived.clone();
        late.then(move |r| tx.send((r, a.get())).unwrap());
        drop(hold);
        assert_eq!(rx.recv_timeout(LONG), Ok((1, true)));
        assert!(arrived.get());
    }

    /// An inline worker (test rigs) runs a job on the caller's thread while nothing is held or out; held, or behind a
    /// job out, it queues on its thread as any worker does, in order.
    #[test]
    fn an_inline_worker_runs_in_place_unless_held() {
        let w = IoWorker::inline();
        let here = std::thread::current().id();
        let late = w.send(LONG, || std::thread::current().id()).unwrap();
        assert!(late.arrived().get(), "landed before send returned");
        assert_eq!(late.wait(), here);
        let hold = w.hold();
        // `first` stays out until `second` is sent: once released, the worker could otherwise finish it first, and
        // `second` would then run in place.
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let first = w
            .send(LONG, move || {
                let _ = gate.recv_timeout(LONG);
                std::thread::current().id()
            })
            .unwrap();
        drop(hold);
        let second = w.send(LONG, || std::thread::current().id()).unwrap();
        go.send(()).unwrap();
        let (a, b) = (first.wait(), second.wait());
        assert_ne!(a, here, "held: on the worker");
        assert_eq!(b, a, "behind a job out: on the worker too");
    }

    /// A limit too long to count is never reached.
    #[test]
    fn a_limit_past_any_time_never_stalls_the_worker() {
        let w = IoWorker::new();
        let hold = w.hold();
        let _late = w.send(Duration::MAX, || 1).unwrap();
        assert!(!w.stalled());
        drop(hold);
        w.settle();
    }

    /// A job past its limit stalls the worker until it finished: no longer by the time its result goes to `then`, so
    /// a caller that sees it land may send again.
    #[test]
    fn a_finished_job_no_longer_stalls_the_worker_as_its_then_runs() {
        let w = Arc::new(IoWorker::new());
        let hold = w.hold();
        let late = w.send(SHORT, || 1).unwrap();
        std::thread::sleep(SHORT + Duration::from_millis(10));
        assert!(w.stalled());
        let (tx, rx) = std::sync::mpsc::channel();
        let inner = w.clone();
        late.then(move |_| tx.send(inner.stalled()).unwrap());
        drop(hold);
        assert_eq!(rx.recv_timeout(LONG), Ok(false));
        w.settle();
    }

    /// `settle` returns once every sent job's `then` has run.
    #[test]
    fn settle_waits_for_every_landing() {
        let w = IoWorker::new();
        let landed = Arc::new(AtomicBool::new(false));
        let hold = w.hold();
        let l = landed.clone();
        w.send(LONG, || 1).unwrap().then(move |_| {
            std::thread::sleep(SHORT);
            l.store(true, Ordering::SeqCst);
        });
        drop(hold);
        w.settle();
        assert!(landed.load(Ordering::SeqCst));
    }

    /// A test hop runs a delivery pushed on the thread that made it at once; one pushed on any other thread waits for
    /// `run_queued`, which runs it here.
    #[test]
    fn a_test_hop_runs_here_and_queues_the_rest() {
        let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let g = got.clone();
        let hop = TestHop::new(move |d: (u32, std::thread::ThreadId)| g.borrow_mut().push((d.0, d.1 == std::thread::current().id())));
        let here = std::thread::current().id();
        hop.push((1, here));
        assert_eq!(*got.borrow(), [(1, true)], "at once");
        let h = hop.clone();
        std::thread::spawn(move || h.push((2, here))).join().unwrap();
        assert_eq!(got.borrow().len(), 1, "queued");
        hop.run_queued();
        assert_eq!(*got.borrow(), [(1, true), (2, true)], "run here");
    }
}
