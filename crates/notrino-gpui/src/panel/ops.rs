//! The panel's two seams: the native window (`PanelOps`) and the GPUI side (`PanelUi`).
use std::cell::Cell;

use notrino_app::placement::Rect;
use notrino_app::platform::Backdrop;
use notrino_app::window::DockPolicy;

/// The panel's native window, as the shell host drives it. Main thread. Every call is made outside a GPUI update.
/// Rects are placement units (`placement::Rect`).
pub trait PanelOps {
    /// Shows the window as `frame`, in front, with the keyboard.
    fn show_at(&self, frame: Rect);
    /// In front and with the keyboard again, where it is.
    fn raise(&self);
    fn hide(&self);
    fn frame(&self) -> Rect;
    /// One frame change while shown; `frame` may be where the window is already. Where `resize_draws`, the content is
    /// drawn and shown with it. Elsewhere (Windows) it is drawn at GPUI's next frame, and until then the old picture
    /// stays in its place above the window's bottom edge.
    fn resize(&self, frame: Rect);
    /// Whether `resize` has GPUI draw what has changed before it returns.
    fn resize_draws(&self) -> bool;
    /// Runs `f`. What it does to the window shows in one frame, where the system can do that.
    fn together(&self, f: &mut dyn FnMut());
    fn is_key(&self) -> bool;
    fn set_behavior(&self, b: notrino_core::WindowBehavior);
    fn set_dock(&self, p: DockPolicy);
    /// Remembers what had the keyboard before a show; `restore_front` gives it back (true if it had to).
    fn record_front(&self);
    fn restore_front(&self) -> bool;
    /// The pid of the app `record_front` remembered. None off the Mac, where no app is looked up for a note.
    fn recorded_pid(&self) -> Option<i32> {
        None
    }
    /// Remembers the app in front as files dragged from it come over the window: a record of the drag's own, so the
    /// show's (`record_front`), which the hide gives back, stands. Nothing off the Mac.
    fn record_drag_front(&self) {}
    /// After a drop, which made this app the active one (GPUI's): the app `record_drag_front` remembered is the active
    /// one again. Nothing when it remembered none (this app was in front), and off the Mac.
    fn restore_drag_front(&self) {}
    fn set_backdrop(&self, b: Backdrop);
    /// The card inside the window: its top, height and width (the blur is cut to it).
    fn set_card_rect(&self, top: f64, h: f64, w: f64);
    /// The window's shadow follows what is drawn in it now.
    fn update_shadow(&self);
    /// The system's input method drops what it composes, so that it starts afresh and has nothing to commit later: at a
    /// hide before the field drops its own composition, and after Esc or ⌘Z canceled the field's.
    fn discard_composition(&self);
    /// The system's input method commits what it composes, as a press outside the field asks. On the Mac GPUI's view
    /// does it at every press, so this does nothing there.
    fn complete_composition(&self);
}

/// No window: every call does nothing, `frame` is the last frame shown or resized to, `is_key` is false. Linux, tests,
/// and a panel whose window didn't open.
#[derive(Default)]
pub struct NullPanel {
    last: Cell<Option<Rect>>,
}

impl PanelOps for NullPanel {
    fn show_at(&self, frame: Rect) {
        self.last.set(Some(frame));
    }
    fn raise(&self) {}
    fn hide(&self) {}
    fn frame(&self) -> Rect {
        self.last.get().unwrap_or(Rect { x: 0, y: 0, w: 0, h: 0 })
    }
    fn resize(&self, frame: Rect) {
        self.last.set(Some(frame));
    }
    fn resize_draws(&self) -> bool {
        false
    }
    fn together(&self, f: &mut dyn FnMut()) {
        f();
    }
    fn is_key(&self) -> bool {
        false
    }
    fn set_behavior(&self, _: notrino_core::WindowBehavior) {}
    fn set_dock(&self, _: DockPolicy) {}
    fn record_front(&self) {}
    fn restore_front(&self) -> bool {
        false
    }
    fn set_backdrop(&self, _: Backdrop) {}
    fn set_card_rect(&self, _: f64, _: f64, _: f64) {}
    fn update_shadow(&self) {}
    fn discard_composition(&self) {}
    fn complete_composition(&self) {}
}

/// What the shell host asks of the panel's GPUI side. Every call is made outside a GPUI update.
pub trait PanelUi {
    /// A new show, before the window comes up: blank, at rest. `card` is where it will be, `work` its display's work
    /// area.
    fn fresh_show(&self, card: Rect, work: Rect);
    fn focus_field(&self);
    /// The user came back to a shown panel.
    fn returned(&self);
    /// The window is gone.
    fn hidden(&self);
    /// Keeps what the panel holds before a hide (`Host::release`). False: it couldn't, and the panel stays up.
    fn release(&self) -> bool;
    /// Quit's, once the I/O worker is drained: the saves that came back but haven't landed land, with no event loop left
    /// to run their hop.
    fn land_came_back(&self);
    /// A save carrying pictures is still out on the copy thread (`Compose::attaching`): at quit, once the saves that
    /// came back landed, the draft its hide kept is all that holds it.
    fn attaching(&self) -> bool;
    /// Quit's, once the draft writer is done: a due draft autosave is written now, and the drafts waiting in memory get
    /// another try. How many still wait.
    fn flush_drafts(&self) -> usize;
    /// The panel's text is only in memory: the last hide's dismissal could keep it nowhere.
    fn text_kept_nowhere(&self) -> bool;
    /// The screenshot shortcut, once the panel shows: compose captures one unless it holds one already
    /// (`ComposeCtl::request_shot`).
    fn request_shot(&self);
    /// The window is up, the app with the keyboard before it `front`: the show's work off the UI thread starts
    /// (`ComposeCtl::shown`).
    fn shown(&self, front: Option<i32>);
}

/// Both seams, each call logged by name.
#[cfg(test)]
pub struct FakePanel {
    pub calls: std::cell::RefCell<Vec<String>>,
    pub key: Cell<bool>,
    /// The app in front, as a test names it. `record_front` and `record_drag_front` each remember it in a record of
    /// their own, and `restore_front` and `restore_drag_front` each bring their own back, once.
    pub front: Cell<&'static str>,
    shown_front: Cell<Option<&'static str>>,
    drag_front: Cell<Option<&'static str>>,
    pub at: Cell<Rect>,
    /// What `PanelUi::release` answers.
    pub lets_go: Cell<bool>,
    /// What `resize_draws` answers, and what stands in for the drawing: it runs at the end of every `resize`.
    pub draws: Cell<bool>,
    pub on_resize: std::cell::RefCell<Option<Box<dyn Fn()>>>,
    /// What stands in for the input method's answer: it runs at the end of every `discard_composition`.
    pub on_discard: std::cell::RefCell<Option<Box<dyn Fn()>>>,
    /// Inside `together`, and how many calls to the window's frame or the blur's were made outside it.
    together: Cell<bool>,
    pub apart: Cell<usize>,
    /// How many calls had been logged at each `update_shadow`. Not logged itself.
    pub shadows: std::cell::RefCell<Vec<usize>>,
}

#[cfg(test)]
impl FakePanel {
    pub fn new() -> std::rc::Rc<FakePanel> {
        std::rc::Rc::new(FakePanel {
            calls: Default::default(),
            key: Cell::new(false),
            front: Cell::new(""),
            shown_front: Cell::new(None),
            drag_front: Cell::new(None),
            at: Cell::new(Rect { x: 0, y: 0, w: 0, h: 0 }),
            lets_go: Cell::new(true),
            draws: Cell::new(false),
            on_resize: Default::default(),
            on_discard: Default::default(),
            together: Cell::new(false),
            apart: Cell::new(0),
            shadows: Default::default(),
        })
    }
    fn note_apart(&self) {
        if !self.together.get() {
            self.apart.set(self.apart.get() + 1);
        }
    }
    fn log(&self, s: String) {
        self.calls.borrow_mut().push(s);
    }
    pub fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

#[cfg(test)]
fn rect(r: Rect) -> String {
    format!("{},{},{},{}", r.x, r.y, r.w, r.h)
}

#[cfg(test)]
impl PanelOps for FakePanel {
    fn show_at(&self, frame: Rect) {
        self.at.set(frame);
        self.log(format!("show_at {}", rect(frame)));
    }
    fn raise(&self) {
        self.log("raise".into());
    }
    fn hide(&self) {
        self.log("hide".into());
    }
    fn frame(&self) -> Rect {
        self.at.get()
    }
    fn resize(&self, frame: Rect) {
        self.note_apart();
        self.at.set(frame);
        self.log(format!("resize {}", rect(frame)));
        if let Some(f) = &*self.on_resize.borrow() {
            f();
        }
    }
    fn resize_draws(&self) -> bool {
        self.draws.get()
    }
    fn together(&self, f: &mut dyn FnMut()) {
        self.together.set(true);
        f();
        self.together.set(false);
    }
    fn is_key(&self) -> bool {
        self.key.get()
    }
    fn set_behavior(&self, b: notrino_core::WindowBehavior) {
        self.log(format!("set_behavior {b:?}"));
    }
    fn set_dock(&self, p: DockPolicy) {
        self.log(format!("set_dock {p:?}"));
    }
    fn record_front(&self) {
        self.shown_front.set(Some(self.front.get()));
        self.log("record_front".into());
    }
    fn restore_front(&self) -> bool {
        if let Some(app) = self.shown_front.take() {
            self.front.set(app);
        }
        self.log("restore_front".into());
        false
    }
    fn record_drag_front(&self) {
        self.drag_front.set(Some(self.front.get()));
        self.log("record_drag_front".into());
    }
    fn restore_drag_front(&self) {
        if let Some(app) = self.drag_front.take() {
            self.front.set(app);
        }
        self.log("restore_drag_front".into());
    }
    fn set_backdrop(&self, b: Backdrop) {
        self.log(format!("set_backdrop {b:?}"));
    }
    fn set_card_rect(&self, top: f64, h: f64, w: f64) {
        self.note_apart();
        self.log(format!("set_card_rect {top},{h},{w}"));
    }
    fn update_shadow(&self) {
        self.shadows.borrow_mut().push(self.calls.borrow().len());
    }
    fn discard_composition(&self) {
        self.log("discard_composition".into());
        if let Some(f) = &*self.on_discard.borrow() {
            f();
        }
    }
    fn complete_composition(&self) {
        self.log("complete_composition".into());
    }
}

#[cfg(test)]
impl PanelUi for std::rc::Rc<FakePanel> {
    fn fresh_show(&self, card: Rect, work: Rect) {
        self.log(format!("fresh_show {} in {}", rect(card), rect(work)));
    }
    fn focus_field(&self) {
        self.log("focus_field".into());
    }
    fn returned(&self) {
        self.log("returned".into());
    }
    fn hidden(&self) {
        self.log("hidden".into());
    }
    fn release(&self) -> bool {
        self.log("release".into());
        self.lets_go.get()
    }
    fn land_came_back(&self) {
        self.log("land_came_back".into());
    }
    fn attaching(&self) -> bool {
        false
    }
    fn flush_drafts(&self) -> usize {
        self.log("flush_drafts".into());
        0
    }
    fn text_kept_nowhere(&self) -> bool {
        false
    }
    fn request_shot(&self) {
        self.log("request_shot".into());
    }
    fn shown(&self, front: Option<i32>) {
        self.log(format!("shown {front:?}"));
    }
}
