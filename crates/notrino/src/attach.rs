//! Pictures coming in to be attached (`notrino_app::attach`), with where they come in from: `WaysIn`, the picker as a
//! sheet on a Slint window, and the pasteboard.
#[cfg(test)]
use std::path::PathBuf;
use std::rc::Rc;

pub use notrino_app::attach::*;

/// Asks for pictures in a dialog that is a sheet on the window given (`WaysIn::pick`).
pub type Pick = Rc<dyn Fn(&slint::Window, Picked)>;

/// Where pictures come in from outside the app for "Attach Picture…" and a paste: the system's open dialog
/// (`platform::pick_pictures`) and the pasteboard (`platform::read_paste`). Tests stand in for both (`FakeWaysIn`).
#[derive(Clone)]
pub struct WaysIn {
    /// Asks for pictures in a dialog that is a sheet on the window given.
    pub pick: Pick,
    /// What the pasteboard offers.
    pub paste: Rc<dyn Fn() -> PasteOffer>,
}

impl Default for WaysIn {
    /// The system's. In tests, `FakeWaysIn`'s: a dialog canceled and a pasteboard with nothing on it, so that no test
    /// reaches the system's.
    fn default() -> Self {
        #[cfg(not(test))]
        let ways = WaysIn { pick: Rc::new(crate::platform::pick_pictures), paste: Rc::new(crate::platform::read_paste) };
        #[cfg(test)]
        let ways = Rc::new(FakeWaysIn::default()).ways_in();
        ways
    }
}

/// A dialog and a pasteboard for tests (`WaysIn`): the dialog picks `picks` and counts how often it was asked, at once
/// or, while `hold` is on, when the test `answer`s; the pasteboard offers `offer`. By default, a dialog canceled at once
/// and a pasteboard with nothing on it.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct FakeWaysIn {
    pub(crate) picks: std::cell::RefCell<Vec<PathBuf>>,
    pub(crate) asked: std::cell::Cell<usize>,
    pub(crate) offer: std::cell::RefCell<PasteOffer>,
    pub(crate) hold: std::cell::Cell<bool>,
    held: std::cell::RefCell<Option<Picked>>,
}

#[cfg(test)]
impl FakeWaysIn {
    /// These stand-ins, as the ways in.
    pub(crate) fn ways_in(self: &Rc<Self>) -> WaysIn {
        let (p, o) = (self.clone(), self.clone());
        WaysIn {
            pick: Rc::new(move |_, done| {
                p.asked.set(p.asked.get() + 1);
                if p.hold.get() {
                    *p.held.borrow_mut() = Some(done);
                } else {
                    done(p.picks.borrow().clone());
                }
            }),
            paste: Rc::new(move || o.offer.borrow().clone()),
        }
    }

    /// The dialog held open picks `picks` now.
    pub(crate) fn answer(&self) {
        let done = self.held.borrow_mut().take().expect("a dialog held open");
        done(self.picks.borrow().clone());
    }
}
