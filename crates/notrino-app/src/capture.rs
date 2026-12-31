//! The one pending screenshot per panel show. Capture blocks (<= 3 s): callers run it off the main thread.
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset};
use notrino_core::image::{encode_png, thumbnail_data_url, thumbnail_from_frame, Frame};

use crate::platform::{CaptureError, Permission, ScreenCapture};

pub const THUMB_W: u32 = 320;

/// Fits a thumbnail inside the chip's 160x64 box like the WebKit panel: never upscaled, aspect kept.
pub fn fit_thumb(w: u32, h: u32) -> (f32, f32) {
    let (w, h) = (w.max(1) as f32, h.max(1) as f32);
    let s = (160.0 / w).min(64.0 / h).min(1.0);
    ((w * s).round(), (h * s).round())
}

#[derive(Clone, Debug)]
pub struct PendingShot {
    pub png: Arc<notrino_core::pagebuf::PageBuf>,
    pub thumb: String,
    pub captured: DateTime<FixedOffset>,
}

impl PendingShot {
    /// Builds a shot from PNG bytes (thumbnail regenerated).
    pub fn from_png(png: impl Into<notrino_core::pagebuf::PageBuf>, captured: DateTime<FixedOffset>) -> Result<PendingShot, String> {
        let png = png.into();
        let thumb = thumbnail_data_url(&png, THUMB_W).map_err(|e| e.to_string())?;
        Ok(PendingShot { png: Arc::new(png), thumb, captured })
    }
}

/// PNG + thumbnail from a captured frame. The frame's pages go back to the OS when it drops here.
pub fn shot_from_frame(frame: Frame, captured: DateTime<FixedOffset>) -> Result<PendingShot, CaptureError> {
    let png = encode_png(&frame).map_err(|e| CaptureError::Failed(e.to_string()))?;
    let thumb = thumbnail_from_frame(&frame, THUMB_W).map_err(|e| CaptureError::Failed(e.to_string()))?;
    Ok(PendingShot { png: Arc::new(png), thumb, captured })
}

#[derive(Default)]
struct Inner {
    shot: Option<PendingShot>,
    inflight: bool,
    /// Bumped by `clear`; a capture that finishes under an older generation is discarded.
    gen: u64,
    /// The OS permission prompt was already requested this launch; later presses go straight to capture().
    asked: bool,
}

#[derive(Default)]
pub struct Shots {
    m: Mutex<Inner>,
    cv: Condvar,
}

/// A screenshot compose asked for (`Shots::capture_asked`), shared by its capture and the save that claims it
/// (`Shots::claim`): once claimed it is that save's alone. Its result goes here, never to the pending shot, so the
/// next show's screenshots are its own; the save takes it from here (`take`). Locked after `Shots`' lock, never before.
#[derive(Default)]
pub struct Asked {
    state: Mutex<AskedState>,
    cv: Condvar,
}

#[derive(Default)]
enum AskedState {
    /// Being taken; no save claimed it.
    #[default]
    Running,
    /// Taken, or failed, with no save claiming it: its result went where any capture's goes.
    Finished,
    /// A save claimed it while it is still being taken.
    Claimed,
    /// A save claimed it, and here is its result (`None`: it failed), for the save to take.
    Done(Option<PendingShot>),
    /// The save took it, or stopped waiting for it.
    Taken,
}

impl std::fmt::Debug for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Asked")
    }
}

impl Asked {
    fn lock(&self) -> std::sync::MutexGuard<'_, AskedState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A save claimed it (`Shots::claim`): its result is that save's, whatever the show does meanwhile.
    pub fn claimed(&self) -> bool {
        matches!(*self.lock(), AskedState::Claimed | AskedState::Done(_) | AskedState::Taken)
    }

    /// The claiming save takes it, waiting up to `wait` while it is still being taken. `None` when it failed or came too
    /// late: then it goes nowhere.
    pub fn take(&self, wait: Duration) -> Option<PendingShot> {
        let deadline = Instant::now() + wait;
        let mut g = self.lock();
        while matches!(*g, AskedState::Claimed) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            g = self.cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        match std::mem::replace(&mut *g, AskedState::Taken) {
            AskedState::Done(s) => s,
            _ => None,
        }
    }

    /// Its capture is over with `r` (under `Shots`' lock): claimed, the result is the save's (`Done`), and true; else it
    /// is `Finished`, and false (the result goes where any capture's goes).
    fn finish(&self, r: Option<&PendingShot>) -> bool {
        let mut a = self.lock();
        match *a {
            AskedState::Claimed => {
                *a = AskedState::Done(r.cloned());
                self.cv.notify_all();
                true
            }
            AskedState::Running => {
                *a = AskedState::Finished;
                false
            }
            // Taken, or a second capture for one already over: nobody wants it.
            _ => true,
        }
    }
}

impl Shots {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Without `retake`: the existing shot, or waits for an in-flight capture, else captures.
    pub fn capture(&self, cap: &dyn ScreenCapture, retake: bool, now: DateTime<FixedOffset>) -> Result<PendingShot, CaptureError> {
        self.capture_inner(None, None, cap, retake, now)
    }

    /// `capture`, of the screenshot compose asked for, `asked`: once a save claimed it (`claim`), what it gets is that
    /// save's (`Asked::take`), never the pending shot. That includes the pending shot an earlier capture left (without
    /// `retake`, the one this capture gives back): it leaves the show for the save.
    pub fn capture_asked(&self, asked: &Asked, cap: &dyn ScreenCapture, retake: bool, now: DateTime<FixedOffset>) -> Result<PendingShot, CaptureError> {
        self.capture_inner(None, Some(asked), cap, retake, now)
    }

    /// A save claims `asked`, the screenshot compose asked for, which the show's chip doesn't show yet: true when it did.
    /// Still being taken, its result will be the save's. Already over, the pending shot it left is the save's now (it
    /// leaves the show). False when it failed, or a save claimed it already.
    pub fn claim(&self, asked: &Asked) -> bool {
        let mut g = self.lock();
        let mut a = asked.lock();
        match *a {
            AskedState::Running => {
                *a = AskedState::Claimed;
                true
            }
            AskedState::Finished if g.shot.is_some() => {
                *a = AskedState::Done(g.shot.take());
                true
            }
            _ => false,
        }
    }

    /// The save that claimed `asked` never went: it is the show's again. Still being taken, its result goes where any
    /// capture's goes. Already here, it is returned, for the caller to make it pending again and show it.
    pub fn unclaim(&self, asked: &Asked) -> Option<PendingShot> {
        let _g = self.lock();
        let mut a = asked.lock();
        match std::mem::replace(&mut *a, AskedState::Finished) {
            AskedState::Claimed => {
                *a = AskedState::Running;
                None
            }
            AskedState::Done(s) => s,
            other => {
                *a = other;
                None
            }
        }
    }

    /// A capture for something that is not compose's pending shot (a note being edited): waits for one in flight and
    /// marks itself in flight, so compose's waits for it, and shares the permission-asked flag. It never reads, keeps
    /// or replaces the pending shot, and never changes `gen`.
    pub fn capture_apart(&self, cap: &dyn ScreenCapture, now: DateTime<FixedOffset>) -> Result<PendingShot, CaptureError> {
        let mut g = self.lock();
        while g.inflight {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        g.inflight = true;
        let asked = g.asked;
        drop(g);
        let (r, asked_now) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| do_capture(cap, now, asked)))
            .unwrap_or_else(|_| (Err(CaptureError::Failed("capture panicked".into())), asked));
        let mut g = self.lock();
        g.inflight = false;
        g.asked |= asked_now;
        self.cv.notify_all();
        r
    }

    /// Current generation (bumped by `clear`/`set`).
    pub fn gen(&self) -> u64 {
        self.lock().gen
    }

    /// Like `capture(retake = true)`, but only if the generation is still `gen` when it starts and finishes.
    pub fn capture_for_gen(&self, gen: u64, cap: &dyn ScreenCapture, now: DateTime<FixedOffset>) -> Result<PendingShot, CaptureError> {
        self.capture_inner(Some(gen), None, cap, true, now)
    }

    fn capture_inner(&self, expect: Option<u64>, for_compose: Option<&Asked>, cap: &dyn ScreenCapture, retake: bool, now: DateTime<FixedOffset>) -> Result<PendingShot, CaptureError> {
        let mut g = self.lock();
        while g.inflight {
            g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        if expect.is_some_and(|e| e != g.gen) {
            return Err(CaptureError::Failed("discarded".into()));
        }
        if !retake {
            if let Some(s) = g.shot.clone() {
                // Claimed already: the pending shot it gives back is the save's.
                if for_compose.is_some_and(|a| a.finish(Some(&s))) {
                    g.shot = None;
                }
                return Ok(s);
            }
        }
        g.inflight = true;
        let gen = g.gen;
        let asked = g.asked;
        drop(g);
        // A panic in the platform layer must not leave `inflight` set forever.
        let (r, asked_now) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| do_capture(cap, now, asked)))
            .unwrap_or_else(|_| (Err(CaptureError::Failed("capture panicked".into())), asked));
        let mut g = self.lock();
        g.inflight = false;
        g.asked |= asked_now;
        // A save claimed it meanwhile: it is that save's, never the pending shot.
        if for_compose.is_some_and(|a| a.finish(r.as_ref().ok())) {
            self.cv.notify_all();
            return r;
        }
        let r = match r {
            Ok(s) if g.gen == gen => {
                g.shot = Some(s.clone());
                Ok(s)
            }
            // The panel hid meanwhile: nobody wants this shot.
            Ok(_) => Err(CaptureError::Failed("discarded".into())),
            Err(e) => Err(e),
        };
        self.cv.notify_all();
        r
    }

    /// Consumes the pending shot, waiting up to `wait` for an in-flight capture.
    pub fn take(&self, wait: Duration) -> Option<PendingShot> {
        self.take_gen(wait).map(|(s, _)| s)
    }

    /// Like `take`, plus the generation it was taken under, for `put_back`.
    pub fn take_gen(&self, wait: Duration) -> Option<(PendingShot, u64)> {
        let deadline = Instant::now() + wait;
        let mut g = self.lock();
        while g.inflight {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                // Timed out: hand back whatever exists (e.g. the previous shot kept during a retake).
                let gen = g.gen;
                return g.shot.take().map(|s| (s, gen));
            }
            g = self.cv.wait_timeout(g, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        let gen = g.gen;
        g.shot.take().map(|s| (s, gen))
    }

    /// Returns a taken shot (failed save) to the show it was taken in. When the panel hid since (the generation changed)
    /// that show is over: the shot comes back to the caller instead (`Some`), whose failed save hands it on
    /// (`AppError::take_shot`).
    #[must_use]
    pub fn put_back(&self, shot: PendingShot, gen: u64) -> Option<PendingShot> {
        let mut g = self.lock();
        if g.gen != gen {
            return Some(shot);
        }
        g.shot = Some(shot);
        None
    }

    /// Draft restore / put-back after a failed save.
    /// Bumps the generation so an in-flight capture that finishes later is discarded.
    pub fn set(&self, shot: PendingShot) {
        let mut g = self.lock();
        g.gen += 1;
        g.shot = Some(shot);
    }

    /// Drops the pending shot and abandons any in-flight capture's result.
    pub fn clear(&self) {
        let mut g = self.lock();
        g.shot = None;
        g.gen += 1;
    }
}

/// Returns the result and whether the permission request has been made (now or earlier).
fn do_capture(cap: &dyn ScreenCapture, now: DateTime<FixedOffset>, already_asked: bool) -> (Result<PendingShot, CaptureError>, bool) {
    let mut asked = already_asked;
    let mut requested_granted = false;
    if !asked && matches!(cap.permission(), Permission::Unknown | Permission::Denied) {
        asked = true;
        if cap.request_permission() != Permission::Granted {
            return (Err(CaptureError::NeedsPermission), asked);
        }
        requested_granted = true;
    }
    // After an earlier request this launch, capture() itself says why it fails
    // (the adapter reports NeedsRelaunch once the user has been asked).
    let frame = match cap.capture() {
        Ok(f) => f,
        // Granted a moment ago but still failing: macOS needs a relaunch to honor it.
        Err(CaptureError::Failed(_)) if requested_granted => return (Err(CaptureError::NeedsRelaunch), asked),
        Err(e) => return (Err(e), asked),
    };
    (shot_from_frame(frame, now), asked)
}

/// What the OS declining a capture means: when the user was asked this launch (`asked_this_launch`), a grant that waits
/// for a relaunch (`NeedsRelaunch`); otherwise permission was turned off since (`Revoked`).
pub fn declined(asked_this_launch: bool) -> CaptureError {
    if asked_this_launch {
        CaptureError::NeedsRelaunch
    } else {
        CaptureError::Revoked
    }
}

/// App context of the app that was frontmost when the panel showed, valid only for the live show.
#[derive(Default)]
pub struct ShowContext {
    /// (live show generation, context). Live is None while the panel is hidden.
    m: Mutex<(Option<u64>, Option<notrino_core::note::AppContext>)>,
}

impl ShowContext {
    fn lock(&self) -> std::sync::MutexGuard<'_, (Option<u64>, Option<notrino_core::note::AppContext>)> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new show started (call synchronously in show): forget the previous context.
    pub fn begin(&self, gen: u64) {
        *self.lock() = (Some(gen), None);
    }

    /// The panel hid: nothing is valid until the next `begin`.
    pub fn clear(&self) {
        *self.lock() = (None, None);
    }

    /// Stores a looked-up context unless the show moved on or ended meanwhile.
    pub fn set(&self, gen: u64, ctx: notrino_core::note::AppContext) {
        let mut g = self.lock();
        if g.0 == Some(gen) {
            g.1 = Some(ctx);
        }
    }

    pub fn current(&self) -> Option<notrino_core::note::AppContext> {
        self.lock().1.clone()
    }
}

/// Background pre-capture on show: only when enabled and permission is already granted (preflight, never prompts).
/// `gen` is `Shots::gen()` read synchronously at show time; the shot is stored only if it is still current.
/// Returns true if a shot was stored (false: skipped, failed, or discarded because the panel hid).
pub fn precapture(shots: &Shots, cap: &dyn ScreenCapture, enabled: bool, gen: u64, now: DateTime<FixedOffset>) -> bool {
    if !enabled || cap.permission() != Permission::Granted {
        return false;
    }
    shots.capture_for_gen(gen, cap, now).is_ok()
}

/// Scriptable fakes for tests (here and in the app binary's tests).
pub mod fakes {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    use super::*;
    use crate::platform::TextRecognizer;
    use notrino_core::image::Frame;

    pub struct FakeCapture {
        pub perm: Mutex<Permission>,
        /// Permission after `request_permission`.
        pub after_request: Permission,
        pub fail: bool,
        pub unsupported: bool,
        pub panics: bool,
        pub delay: Duration,
        pub captures: AtomicUsize,
        pub requests: AtomicUsize,
    }

    impl FakeCapture {
        pub fn granted() -> Self {
            FakeCapture {
                perm: Mutex::new(Permission::Granted),
                after_request: Permission::Granted,
                fail: false,
                unsupported: false,
                panics: false,
                delay: Duration::ZERO,
                captures: AtomicUsize::new(0),
                requests: AtomicUsize::new(0),
            }
        }
    }

    impl ScreenCapture for FakeCapture {
        fn permission(&self) -> Permission {
            *self.perm.lock().unwrap()
        }
        fn request_permission(&self) -> Permission {
            self.requests.fetch_add(1, Ordering::SeqCst);
            *self.perm.lock().unwrap() = self.after_request;
            self.after_request
        }
        fn capture(&self) -> Result<Frame, CaptureError> {
            std::thread::sleep(self.delay);
            self.captures.fetch_add(1, Ordering::SeqCst);
            if self.panics {
                panic!("fake capture panic");
            }
            if self.unsupported {
                return Err(CaptureError::Unsupported);
            }
            // Mimics the macOS adapter: once the user was asked, a still-denied capture needs a relaunch.
            if *self.perm.lock().unwrap() != Permission::Granted {
                return Err(if self.requests.load(Ordering::SeqCst) > 0 { CaptureError::NeedsRelaunch } else { CaptureError::NeedsPermission });
            }
            if self.fail {
                return Err(CaptureError::Failed("fake".into()));
            }
            Ok(Frame { width: 2, height: 2, rgba: vec![200; 16].into() })
        }
    }

    pub struct FakeOcr(pub String);

    impl TextRecognizer for FakeOcr {
        fn recognize_png(&self, _png: &[u8]) -> Result<String, CaptureError> {
            Ok(self.0.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::FakeCapture;
    use super::*;
    use std::sync::atomic::Ordering::SeqCst;

    fn now() -> DateTime<FixedOffset> {
        chrono::Local::now().fixed_offset()
    }

    #[test]
    fn thumb_fits_the_chip_box() {
        assert_eq!(fit_thumb(320, 200), (102.0, 64.0));
        assert_eq!(fit_thumb(2, 2), (2.0, 2.0));
        assert_eq!(fit_thumb(400, 50), (160.0, 20.0));
    }

    #[test]
    fn capture_reuses_pending_unless_retake() {
        let (s, c) = (Shots::default(), FakeCapture::granted());
        s.capture(&c, false, now()).unwrap();
        s.capture(&c, false, now()).unwrap();
        assert_eq!(c.captures.load(SeqCst), 1);
        s.capture(&c, true, now()).unwrap();
        assert_eq!(c.captures.load(SeqCst), 2);
    }

    #[test]
    fn capture_apart_leaves_the_pending_shot() {
        let (s, c) = (Shots::default(), FakeCapture::granted());
        let a = s.capture(&c, false, now()).unwrap();
        let gen = s.gen();
        s.capture_apart(&c, now()).unwrap();
        assert_eq!(c.captures.load(SeqCst), 2);
        assert_eq!(s.gen(), gen);
        assert!(Arc::ptr_eq(&s.take(Duration::ZERO).unwrap().png, &a.png));
    }

    #[test]
    fn capture_apart_keeps_nothing() {
        let (s, c) = (Shots::default(), FakeCapture::granted());
        s.capture_apart(&c, now()).unwrap();
        assert!(s.take(Duration::ZERO).is_none());
    }

    #[test]
    fn denied_returns_needs_permission_and_requests_once() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        *c.perm.lock().unwrap() = Permission::Denied;
        c.after_request = Permission::Denied;
        assert_eq!(s.capture(&c, false, now()).unwrap_err(), CaptureError::NeedsPermission);
        assert_eq!(c.requests.load(SeqCst), 1);
        assert_eq!(c.captures.load(SeqCst), 0);
    }

    #[test]
    fn second_press_after_asking_is_needs_relaunch() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        *c.perm.lock().unwrap() = Permission::Denied;
        c.after_request = Permission::Denied;
        assert_eq!(s.capture(&c, false, now()).unwrap_err(), CaptureError::NeedsPermission);
        assert_eq!(s.capture(&c, false, now()).unwrap_err(), CaptureError::NeedsRelaunch);
        assert_eq!(c.requests.load(SeqCst), 1, "prompted once");
    }

    /// The OS declining a capture means a relaunch only when the user was asked this launch (a grant waits for one);
    /// otherwise the permission was turned off since.
    #[test]
    fn a_decline_is_a_relaunch_only_when_asked_this_launch() {
        assert_eq!(declined(true), CaptureError::NeedsRelaunch);
        assert_eq!(declined(false), CaptureError::Revoked);
    }

    #[test]
    fn unsupported_is_passed_through() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.unsupported = true;
        assert_eq!(s.capture(&c, false, now()).unwrap_err(), CaptureError::Unsupported);
        // Even right after a granted request, only Failed becomes NeedsRelaunch.
        *c.perm.lock().unwrap() = Permission::Unknown;
        let s2 = Shots::default();
        assert_eq!(s2.capture(&c, false, now()).unwrap_err(), CaptureError::Unsupported);
    }

    #[test]
    fn panicking_capture_does_not_wedge_later_calls() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.panics = true;
        assert!(matches!(s.capture(&c, false, now()), Err(CaptureError::Failed(_))));
        let (tx, rx) = std::sync::mpsc::channel();
        let ok = FakeCapture::granted();
        std::thread::scope(|sc| {
            sc.spawn(|| tx.send(s.capture(&ok, false, now()).is_ok()).unwrap());
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(true));
        });
        assert!(s.take(Duration::from_millis(10)).is_some());
    }

    #[test]
    fn capture_discarded_by_clear_is_an_error() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.delay = Duration::from_millis(200);
        std::thread::scope(|sc| {
            let h = sc.spawn(|| s.capture(&c, false, now()));
            std::thread::sleep(Duration::from_millis(50));
            s.clear();
            assert_eq!(h.join().unwrap().unwrap_err(), CaptureError::Failed("discarded".into()));
        });
    }

    #[test]
    fn put_back_after_clear_hands_the_shot_back() {
        let (s, c) = (Shots::default(), FakeCapture::granted());
        s.capture(&c, false, now()).unwrap();
        let (shot, gen) = s.take_gen(Duration::ZERO).unwrap();
        assert!(s.put_back(shot.clone(), gen).is_none());
        assert!(s.take(Duration::ZERO).is_some(), "same generation restores");
        s.set(shot.clone());
        let (shot, gen) = s.take_gen(Duration::ZERO).unwrap();
        s.clear();
        let back = s.put_back(shot.clone(), gen);
        assert_eq!(back.map(|b| b.thumb), Some(shot.thumb), "the show is over: the caller gets it");
        assert!(s.take(Duration::ZERO).is_none(), "not pending in the next show");
    }

    #[test]
    fn draft_restore_during_inflight_capture_wins() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.delay = Duration::from_millis(200);
        let draft = PendingShot::from_png(encode_png(&notrino_core::image::Frame { width: 3, height: 3, rgba: vec![9; 36].into() }).unwrap(), now()).unwrap();
        std::thread::scope(|sc| {
            let h = sc.spawn(|| s.capture(&c, false, now()));
            std::thread::sleep(Duration::from_millis(50));
            s.set(draft.clone());
            assert_eq!(h.join().unwrap().unwrap_err(), CaptureError::Failed("discarded".into()));
        });
        assert_eq!(s.take(Duration::ZERO).unwrap().png, draft.png);
    }

    #[test]
    fn take_timeout_returns_existing_shot() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        s.capture(&c, false, now()).unwrap();
        c.delay = Duration::from_millis(800);
        std::thread::scope(|sc| {
            sc.spawn(|| s.capture(&c, true, now()).unwrap());
            std::thread::sleep(Duration::from_millis(50));
            assert!(s.take(Duration::from_millis(100)).is_some(), "previous shot kept during retake");
        });
    }

    #[test]
    fn granted_after_request_but_failing_is_needs_relaunch() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        *c.perm.lock().unwrap() = Permission::Unknown;
        c.fail = true;
        assert_eq!(s.capture(&c, false, now()).unwrap_err(), CaptureError::NeedsRelaunch);
        // Already granted before: a failure is just a failure.
        assert_eq!(s.capture(&c, false, now()).unwrap_err(), CaptureError::Failed("fake".into()));
    }

    #[test]
    fn take_waits_for_inflight() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.delay = Duration::from_millis(300);
        std::thread::scope(|sc| {
            sc.spawn(|| s.capture(&c, false, now()).unwrap());
            std::thread::sleep(Duration::from_millis(50));
            assert!(s.take(Duration::from_millis(1500)).is_some());
        });
        assert!(s.take(Duration::ZERO).is_none(), "take consumes");
    }

    #[test]
    fn take_times_out() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.delay = Duration::from_millis(800);
        std::thread::scope(|sc| {
            sc.spawn(|| s.capture(&c, false, now()).unwrap());
            std::thread::sleep(Duration::from_millis(50));
            assert!(s.take(Duration::from_millis(100)).is_none());
        });
    }

    #[test]
    fn clear_discards_inflight_result() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.delay = Duration::from_millis(200);
        std::thread::scope(|sc| {
            sc.spawn(|| s.capture(&c, false, now()).unwrap_err());
            std::thread::sleep(Duration::from_millis(50));
            s.clear();
        });
        assert!(s.take(Duration::ZERO).is_none());
    }

    #[test]
    fn context_from_other_show_ignored() {
        let c = ShowContext::default();
        let ctx = |a: &str| notrino_core::note::AppContext { app: a.into(), bundle: None, window: None };
        c.begin(1);
        c.set(1, ctx("A"));
        assert_eq!(c.current().unwrap().app, "A");
        c.begin(2);
        assert!(c.current().is_none(), "new show forgets the old context");
        c.set(1, ctx("late"));
        assert!(c.current().is_none(), "a lookup from show 1 finishing during show 2 is dropped");
        c.set(2, ctx("B"));
        assert_eq!(c.current().unwrap().app, "B");
        c.clear();
        assert!(c.current().is_none());
        c.set(2, ctx("late after hide"));
        assert!(c.current().is_none());
    }

    #[test]
    fn precapture_skipped_without_permission() {
        let (s, c) = (Shots::default(), FakeCapture::granted());
        *c.perm.lock().unwrap() = Permission::Denied;
        assert!(!precapture(&s, &c, true, s.gen(), now()));
        *c.perm.lock().unwrap() = Permission::Unknown;
        assert!(!precapture(&s, &c, true, s.gen(), now()));
        assert_eq!(c.captures.load(SeqCst), 0);
        assert_eq!(c.requests.load(SeqCst), 0, "never prompts");
        let g = FakeCapture::granted();
        assert!(!precapture(&s, &g, false, s.gen(), now()), "disabled by setting");
        assert_eq!(g.captures.load(SeqCst), 0);
        assert!(precapture(&s, &g, true, s.gen(), now()));
        assert!(s.take(Duration::ZERO).is_some());
    }

    #[test]
    fn precapture_result_from_old_show_dropped() {
        let (s, mut c) = (Shots::default(), FakeCapture::granted());
        c.delay = Duration::from_millis(200);
        std::thread::scope(|sc| {
            let gen = s.gen();
            let (sr, cr) = (&s, &c);
            let h = sc.spawn(move || precapture(sr, cr, true, gen, now()));
            std::thread::sleep(Duration::from_millis(50));
            s.clear(); // panel hid
            assert!(!h.join().unwrap());
        });
        assert!(s.take(Duration::ZERO).is_none());
    }

    #[test]
    fn precapture_after_hide_does_not_leak_into_next_show() {
        let (s, c) = (Shots::default(), FakeCapture::granted());
        let gen = s.gen(); // read at show time
        s.clear(); // hide ran before the hook thread started
        assert!(!precapture(&s, &c, true, gen, now()));
        assert_eq!(c.captures.load(SeqCst), 0);
        assert!(s.take(Duration::ZERO).is_none(), "next show has nothing pending");
    }

    /// Off-screen repro of the post-capture memory problem. Mode via env MODE = none | old | frame (default frame):
    /// `MODE=old cargo test -p notrino --lib --release footprint_repro -- --ignored --nocapture --test-threads=1`
    /// old = previous pipeline (RGBA frame -> PNG -> decode -> thumb); frame = new pipeline.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn footprint_repro() {
        extern "C" {
            fn mach_task_self() -> u32;
            fn task_info(t: u32, flavor: u32, out: *mut u32, count: *mut u32) -> i32;
        }
        fn mb() -> f64 {
            let mut buf = [0u32; 128];
            let mut n = 128u32;
            // SAFETY: TASK_VM_INFO (22) fills at most `n` u32s; phys_footprint is the u64 at byte 144.
            unsafe { assert_eq!(task_info(mach_task_self(), 22, buf.as_mut_ptr(), &mut n), 0) };
            ((buf[36] as u64) | ((buf[37] as u64) << 32)) as f64 / 1048576.0
        }
        fn frame() -> Frame {
            let (w, h) = (3456u32, 2234u32);
            let mut rgba = notrino_core::pagebuf::PageBuf::zeroed((w * h * 4) as usize);
            let mut r = 0x9E3779B97F4A7C15u64;
            for (i, px) in rgba.chunks_exact_mut(4).enumerate() {
                let (x, y) = (i as u32 % w, i as u32 / w);
                r ^= r << 13;
                r ^= r >> 7;
                r ^= r << 17; // 3 noisy low bits per channel: PNG a few MB, memory compressor can't squash it
                px.copy_from_slice(&[((x / 64) as u8) ^ (r & 7) as u8, ((y / 32) as u8) ^ ((r >> 3) & 7) as u8, ((((x / 40) ^ (y / 40)) & 0xf8) as u8) ^ ((r >> 6) & 7) as u8, 255]);
            }
            Frame { width: w, height: h, rgba }
        }
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00+00:00").unwrap();
        let mode = std::env::var("MODE").unwrap_or_else(|_| "frame".into());
        // Stands in for the system-held screenshot image (31 MB that is not ours to free).
        let src = {
            let mut v = vec![1u8; 3456 * 2234 * 4];
            v.iter_mut().enumerate().for_each(|(i, b)| *b = (i * 7) as u8);
            v
        };
        let base = mb();
        println!("\nmode {mode}: baseline (incl. source image) {base:.0} MB");
        let peak = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        {
            let peak = peak.clone();
            std::thread::spawn(move || loop {
                peak.fetch_max((mb() * 1024.0) as u64, std::sync::atomic::Ordering::Relaxed);
                std::thread::sleep(Duration::from_micros(300));
            });
        }
        let mut held = Vec::new();
        for i in 0..5 {
            let before = mb();
            let shot = match mode.as_str() {
                "none" => PendingShot { png: Arc::new(Vec::new().into()), thumb: String::new(), captured: now },
                "old" => {
                    let f = frame();
                    let png = encode_png(&f).unwrap();
                    drop(f);
                    PendingShot::from_png(png, now).unwrap()
                }
                "real" => {
                    let f = crate::platform::screen_capture().capture().unwrap();
                    println!("  captured {}x{}: {:.0} MB", f.width, f.height, mb());
                    shot_from_frame(f, now).unwrap()
                }
                _ => shot_from_frame(frame(), now).unwrap(),
            };
            let idle = mb();
            println!("iter {i}: png {:.2} MB, before {before:.0}, idle {idle:.0} MB, peak so far {:.0} MB", shot.png.len() as f64 / 1048576.0, peak.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1024.0);
            held.push(shot);
            held.truncate(1);
        }
        drop(held);
        println!("after dropping the shot: {:.0} MB", mb());
        if std::env::var("PAUSE").is_ok() {
            println!("pid {} paused 40 s (run `footprint -p <pid>`)", std::process::id());
            std::thread::sleep(Duration::from_secs(40));
        }
        drop(src);
    }
}
